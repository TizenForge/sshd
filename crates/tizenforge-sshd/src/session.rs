use crate::hint::{self, Scanner};
use crate::server::ServerState;
use log::{debug, warn};
use russh::server::Handle;
use russh::{ChannelId, Sig};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const BUFFER_SIZE: usize = 8192;
const DRAIN_TIMEOUT: Duration = Duration::from_millis(300);
const KILL_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct PtySpec {
    pub term: String,
    pub cols: u32,
    pub rows: u32,
    pub px_width: u32,
    pub px_height: u32,
}

pub enum SessionKind {
    Shell,
    Exec(Vec<u8>),
}

pub struct Request {
    pub kind: SessionKind,
    pub pty: Option<PtySpec>,
    pub env: Vec<(String, String)>,
}

pub enum Control {
    Input(Vec<u8>),
    Eof,
    Close,
    WindowChange { cols: u32, rows: u32 },
    Signal(Sig),
}

struct Spawned {
    child: Child,
    master: Option<File>,
    input: Box<dyn AsyncWrite + Unpin + Send>,
    readers: Vec<(Box<dyn AsyncRead + Unpin + Send>, Option<u32>)>,
}

/// Starts the shell or command for a channel. The process runs as the app user with its own session
/// and process group, and with `setsid` called before `exec`.
pub fn start(state: Arc<ServerState>, channel: ChannelId, handle: Handle, request: Request) -> io::Result<UnboundedSender<Control>> {
    let spawned = spawn_process(&state, &request)?;
    let pid = spawned.child.id().ok_or_else(|| io::Error::other("the child has no process ID"))?;
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (dead_tx, dead_rx) = mpsc::unbounded_channel();
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let is_pty = spawned.master.is_some();
    let hints = state.unsigned.is_some();
    tokio::spawn(run_session(
        channel,
        handle,
        pid,
        spawned.child,
        spawned.master,
        spawned.input,
        spawned.readers,
        input_tx,
        input_rx,
        dead_tx,
        dead_rx,
        control_rx,
        is_pty,
        hints,
    ));
    Ok(control_tx)
}

fn spawn_process(state: &ServerState, request: &Request) -> io::Result<Spawned> {
    let mut command = Command::new(&state.user.shell);
    command.env("HOME", &state.user.home);
    command.env("USER", &state.user.name);
    command.env("LOGNAME", &state.user.name);
    command.env("SHELL", &state.user.shell);
    let folders = state.tools.bin_folders();
    let mut path = std::ffi::OsString::new();
    for folder in &folders {
        path.push(folder);
        path.push(":");
    }
    match std::env::var_os("PATH") {
        Some(inherited) => path.push(inherited),
        None => path.push(DEFAULT_PATH),
    }
    command.env("PATH", path);
    if let Some(launcher) = &state.unsigned {
        for (name, function) in crate::tools::shell_functions(launcher, &folders) {
            command.env(name, function);
        }
    }
    if state.user.home.is_dir() {
        command.current_dir(&state.user.home);
    }
    for (name, value) in &request.env {
        command.env(name, value);
    }
    match &request.kind {
        SessionKind::Shell => {
            if let Some(name) = state.user.shell.file_name() {
                let mut arg0 = std::ffi::OsString::from("-");
                arg0.push(name);
                command.arg0(arg0);
            }
        }
        SessionKind::Exec(command_text) => {
            command.arg("-c").arg(OsStr::from_bytes(command_text));
        }
    }
    if let Some(pty) = &request.pty {
        command.env("TERM", &pty.term);
    }

    if let Some(pty) = &request.pty {
        let (master, slave) = open_pty(pty)?;
        let slave_in = slave.try_clone()?;
        let slave_out = slave.try_clone()?;
        let slave_err = slave;
        command.stdin(Stdio::from(slave_in));
        command.stdout(Stdio::from(slave_out));
        command.stderr(Stdio::from(slave_err));
        // SAFETY: the closure runs in the child after stdio setup and calls only async-signal-safe
        // syscalls. fd 0 is the pseudo-terminal slave from the stdio setup above.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let spawned = command.spawn();
        drop(command);
        let child = spawned?;
        let read_file = master.try_clone()?;
        let write_file = master.try_clone()?;
        let input = Box::new(tokio::fs::File::from_std(write_file));
        let reader = Box::new(tokio::fs::File::from_std(read_file));
        Ok(Spawned { child, master: Some(master), input, readers: vec![(reader, None)] })
    } else {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: the closure runs in the child and calls only the async-signal-safe setsid syscall.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let spawned = command.spawn();
        drop(command);
        let mut child = spawned?;
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("the child has no standard input"))?;
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("the child has no standard output"))?;
        let stderr = child.stderr.take().ok_or_else(|| io::Error::other("the child has no standard error"))?;
        let readers = vec![(Box::new(stdout) as Box<dyn AsyncRead + Unpin + Send>, None), (Box::new(stderr), Some(1))];
        Ok(Spawned { child, master: None, input: Box::new(stdin), readers })
    }
}

fn open_pty(spec: &PtySpec) -> io::Result<(File, File)> {
    let master = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open("/dev/ptmx")?;
    let fd = master.as_raw_fd();
    let unlock: libc::c_int = 0;
    // SAFETY: TIOCSPTLCK takes a pointer to an int; master is an open pseudo-terminal descriptor.
    if unsafe { libc::ioctl(fd, libc::TIOCSPTLCK, &unlock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut number: libc::c_uint = 0;
    // SAFETY: TIOCGPTN takes a pointer to an unsigned int; master is an open pseudo-terminal descriptor.
    if unsafe { libc::ioctl(fd, libc::TIOCGPTN, &mut number) } < 0 {
        return Err(io::Error::last_os_error());
    }
    set_winsize(fd, spec.cols, spec.rows, spec.px_width, spec.px_height)?;
    let slave = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(format!("/dev/pts/{number}"))?;
    Ok((master, slave))
}

fn set_winsize(fd: libc::c_int, cols: u32, rows: u32, px_width: u32, px_height: u32) -> io::Result<()> {
    let clamp = |value: u32| value.min(u16::MAX as u32) as u16;
    let size = libc::winsize { ws_row: clamp(rows), ws_col: clamp(cols), ws_xpixel: clamp(px_width), ws_ypixel: clamp(px_height) };
    // SAFETY: TIOCSWINSZ takes a pointer to a winsize struct; fd is an open terminal descriptor.
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    channel: ChannelId,
    handle: Handle,
    pid: u32,
    child: Child,
    master: Option<File>,
    input: Box<dyn AsyncWrite + Unpin + Send>,
    readers: Vec<(Box<dyn AsyncRead + Unpin + Send>, Option<u32>)>,
    input_tx: UnboundedSender<Option<Vec<u8>>>,
    input_rx: UnboundedReceiver<Option<Vec<u8>>>,
    dead_tx: UnboundedSender<()>,
    mut dead_rx: UnboundedReceiver<()>,
    mut control_rx: UnboundedReceiver<Control>,
    is_pty: bool,
    hints: bool,
) {
    let _dead_keep = dead_tx.clone();
    let mut output_tasks: Vec<JoinHandle<()>> = Vec::new();
    for (reader, ext) in readers {
        // The refusals of the TV come on stderr, or on the terminal.
        let scanner = (hints && (is_pty || ext.is_some())).then(|| Scanner::new(hint::session_folder(pid), is_pty));
        output_tasks.push(tokio::spawn(pump_reader(reader, handle.clone(), channel, ext, dead_tx.clone(), scanner)));
    }
    drop(dead_tx);

    let input_task = tokio::spawn(async move {
        let mut writer = input;
        let mut receiver = input_rx;
        while let Some(message) = receiver.recv().await {
            match message {
                Some(data) => {
                    if writer.write_all(&data).await.is_err() || writer.flush().await.is_err() {
                        break;
                    }
                }
                None => {
                    if is_pty {
                        let _ = writer.write_all(&[4u8]).await;
                        let _ = writer.flush().await;
                    }
                    break;
                }
            }
        }
    });

    let (status_tx, mut status_rx) = tokio::sync::oneshot::channel();
    let wait_task = tokio::spawn(async move {
        let mut child = child;
        let status = child.wait().await;
        let _ = status_tx.send(status);
    });

    let mut aborted = false;
    let status: Option<io::Result<std::process::ExitStatus>> = loop {
        tokio::select! {
            result = &mut status_rx => {
                break result.ok();
            }
            control = control_rx.recv() => match control {
                Some(Control::Input(data)) => {
                    let _ = input_tx.send(Some(data));
                }
                Some(Control::Eof) => {
                    let _ = input_tx.send(None);
                }
                Some(Control::WindowChange { cols, rows }) => {
                    if let Some(master) = &master
                        && let Err(error) = set_winsize(master.as_raw_fd(), cols, rows, 0, 0)
                    {
                        debug!("sshd: resize failed: {error}");
                    }
                }
                Some(Control::Signal(signal)) => {
                    if let Some(number) = signal_number(&signal) {
                        kill_group(pid, number);
                    }
                }
                Some(Control::Close) | None => {
                    aborted = true;
                    break None;
                }
            },
            dead = dead_rx.recv() => {
                if dead.is_some() {
                    aborted = true;
                    break None;
                }
            }
        }
    };
    drop(input_tx);
    input_task.abort();

    if aborted {
        kill_session(pid);
        let _ = tokio::time::timeout(KILL_TIMEOUT, &mut status_rx).await;
    } else {
        kill_group(pid, libc::SIGHUP);
    }
    drop(wait_task);

    let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    for task in output_tasks {
        let abort = task.abort_handle();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || tokio::time::timeout(remaining, task).await.is_err() {
            abort.abort();
        }
    }
    drop(master);

    if !aborted {
        let code = match status {
            Some(Ok(exit)) => exit.code().unwrap_or_else(|| 128 + exit.signal().unwrap_or(0)),
            Some(Err(error)) => {
                warn!("sshd: wait failed: {error}");
                255
            }
            None => 255,
        };
        let _ = handle.exit_status_request(channel, code as u32).await;
        let _ = handle.eof(channel).await;
    }
    let _ = handle.close(channel).await;
}

async fn pump_reader(
    mut reader: Box<dyn AsyncRead + Unpin + Send>,
    handle: Handle,
    channel: ChannelId,
    ext: Option<u32>,
    dead: UnboundedSender<()>,
    mut scanner: Option<Scanner>,
) {
    let mut buffer = vec![0u8; BUFFER_SIZE];
    loop {
        let count = match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) => {
                debug!("sshd: session read failed: {error}");
                break;
            }
        };
        let hint = scanner.as_mut().and_then(|scanner| scanner.feed(&buffer[..count]));
        for data in std::iter::once(buffer[..count].to_vec()).chain(hint) {
            let sent = match ext {
                None => handle.data(channel, data).await,
                Some(ext) => handle.extended_data(channel, ext, data).await,
            };
            if sent.is_err() {
                let _ = dead.send(());
                return;
            }
        }
    }
}

fn kill_group(pid: u32, signal: libc::c_int) {
    if pid == 0 || pid > libc::pid_t::MAX as u32 {
        return;
    }
    // SAFETY: the child calls setsid before exec, so its process group ID equals pid. A negative
    // signal target sends the signal to that process group only.
    let _ = unsafe { libc::kill(-(pid as libc::pid_t), signal) };
}

fn kill_session(pid: u32) {
    kill_group(pid, libc::SIGHUP);
    kill_group(pid, libc::SIGKILL);
}

fn signal_number(signal: &Sig) -> Option<libc::c_int> {
    Some(match signal {
        Sig::ABRT => libc::SIGABRT,
        Sig::ALRM => libc::SIGALRM,
        Sig::FPE => libc::SIGFPE,
        Sig::HUP => libc::SIGHUP,
        Sig::ILL => libc::SIGILL,
        Sig::INT => libc::SIGINT,
        Sig::KILL => libc::SIGKILL,
        Sig::PIPE => libc::SIGPIPE,
        Sig::QUIT => libc::SIGQUIT,
        Sig::SEGV => libc::SIGSEGV,
        Sig::TERM => libc::SIGTERM,
        Sig::USR1 => libc::SIGUSR1,
        Sig::Custom(_) => return None,
    })
}
