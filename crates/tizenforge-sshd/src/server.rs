use log::{debug, info, warn};
use russh::keys::key::safe_rng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey, load_secret_key};
use russh::server::{Auth, ChannelOpenHandle, Config, Handler, Msg, PublicKeyOffer, Response, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet, Preferred};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;

use crate::keys;
use crate::pairing::Pairing;
use crate::session::{self, Control, PtySpec, Request, SessionKind};
use crate::sftp;
use crate::tools::ToolPackages;

pub const HOST_KEY_FILE: &str = "ssh_host_ed25519_key";

/// The local user that owns the app process and the shell sessions.
#[derive(Debug, Clone)]
pub struct User {
    pub name: String,
    pub home: PathBuf,
    pub shell: PathBuf,
}

/// The data that each connection shares: the user, the keys and the bookkeeping paths.
pub struct ServerState {
    pub user: User,
    /// The folder with the keys.
    pub folder: PathBuf,
    pub tools: ToolPackages,
    /// The command that starts a program in a new loader process, or nothing if the package has no launcher.
    pub unsigned: Option<String>,
    connections: Mutex<Vec<Open>>,
    pairing: Mutex<Option<Pairing>>,
    /// The keys with a login since the last look.
    logins: Mutex<BTreeSet<String>>,
}

/// An open connection. It has no key before the login.
struct Open {
    id: u64,
    key: Option<String>,
    end: Arc<Notify>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ServerState {
    pub fn new(data_dir: &Path, user: User, tools: ToolPackages, unsigned: Option<String>) -> ServerState {
        ServerState {
            user,
            folder: data_dir.into(),
            tools,
            unsigned,
            connections: Mutex::default(),
            pairing: Mutex::default(),
            logins: Mutex::default(),
        }
    }

    pub fn pairing(&self) -> MutexGuard<'_, Option<Pairing>> {
        lock(&self.pairing)
    }

    pub fn take_logins(&self) -> BTreeSet<String> {
        std::mem::take(&mut lock(&self.logins))
    }

    /// The fingerprints of the keys with an open connection.
    pub fn connected(&self) -> BTreeSet<String> {
        lock(&self.connections).iter().filter_map(|open| open.key.clone()).collect()
    }

    /// Ends the connections of a key, or all connections.
    pub fn disconnect(&self, key: Option<&str>) {
        for open in lock(&self.connections).iter().filter(|open| key.is_none() || open.key.as_deref() == key) {
            open.end.notify_one();
        }
    }

    fn login(&self, connection: u64, key: &PublicKey) {
        let key = keys::fingerprint(key);
        for open in lock(&self.connections).iter_mut().filter(|open| open.id == connection) {
            open.key = Some(key.clone());
        }
        lock(&self.logins).insert(key);
    }
}

/// Reads `/etc/passwd` for the user of this process. Falls back to the environment when the file
/// has no entry for the user ID.
pub fn current_user() -> User {
    // SAFETY: getuid has no arguments, no side effects and always succeeds.
    let uid = unsafe { libc::getuid() };
    if let Ok(text) = fs::read_to_string("/etc/passwd") {
        for line in text.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() < 7 {
                continue;
            }
            if fields[2].parse::<u32>().ok() == Some(uid) {
                // A user without a usable login shell, such as /noshell of a build user, gets /bin/sh.
                let usable = fields[6].starts_with('/') && Path::new(fields[6]).exists();
                let shell = if usable { fields[6] } else { "/bin/sh" };
                let home = if fields[5].is_empty() { "/" } else { fields[5] };
                return User { name: fields[0].to_string(), home: PathBuf::from(home), shell: PathBuf::from(shell) };
            }
        }
    }
    let name = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_else(|_| uid.to_string());
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    User { name, home: PathBuf::from(home), shell: PathBuf::from(shell) }
}

/// Loads the Ed25519 host key, or creates it with mode 0600 on the first start.
pub fn host_key(data_dir: &Path) -> Result<PrivateKey, String> {
    let path = data_dir.join(HOST_KEY_FILE);
    if path.exists() {
        return load_secret_key(&path, None).map_err(|error| format!("{}: {error}", path.display()));
    }
    let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).map_err(|error| format!("host key: {error}"))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    match options.open(&path) {
        Ok(mut file) => {
            key.write_openssh(&mut file, LineEnding::LF).map_err(|error| format!("{}: {error}", path.display()))?;
            file.sync_all().map_err(|error| format!("{}: {error}", path.display()))?;
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            load_secret_key(&path, None).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Returns false for `ssh-rsa`, because its signatures use SHA-1.
pub fn signature_allowed(algorithm: &Algorithm) -> bool {
    *algorithm != (Algorithm::Rsa { hash: None })
}

/// Builds the server configuration. Only public key authentication is allowed.
pub fn config(key: PrivateKey) -> Config {
    let defaults = Preferred::default();
    let keys: Vec<Algorithm> = defaults.key.iter().filter(|algorithm| signature_allowed(algorithm)).cloned().collect();
    Config {
        keys: vec![key],
        preferred: Preferred { key: keys.into(), ..defaults },
        methods: MethodSet::from(&[MethodKind::PublicKey][..]),
        auth_rejection_time: Duration::from_millis(750),
        auth_rejection_time_initial: Some(Duration::ZERO),
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    }
}

/// Accepts SSH connections until the runtime stops.
pub async fn serve(listener: TcpListener, config: Arc<Config>, state: Arc<ServerState>) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                let handler = Connection::new(state.clone());
                let end = handler.end.clone();
                let config = config.clone();
                tokio::spawn(async move {
                    let run = async {
                        let (_handle, session) = russh::server::start_stream(config, stream, handler).await?;
                        session.await
                    };
                    // The end of the future drops the handler, and this ends the shells.
                    tokio::select! {
                        result = run => if let Err(error) = result {
                            debug!("sshd: {peer}: {error}");
                        },
                        () = end.notified() => debug!("sshd: {peer}: ended by the user"),
                    }
                });
            }
            Err(error) => {
                warn!("sshd: accept failed: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn allowed_env(name: &str) -> bool {
    name == "LANG" || name == "LANGUAGE" || name == "TZ" || name == "TERM" || name.starts_with("LC_")
}

/// The requests of a session channel before its shell, command or subsystem starts. The channel
/// object is kept only for the SFTP stream, because russh waits for a reader of each kept channel.
#[derive(Default)]
struct ChannelSettings {
    channel: Option<Channel<Msg>>,
    pty: Option<PtySpec>,
    env: Vec<(String, String)>,
}

/// The question for a new computer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    None,
    Code,
    Name,
}

struct Connection {
    id: u64,
    end: Arc<Notify>,
    state: Arc<ServerState>,
    /// The first key that the computer offered and that has no access.
    offered: Option<PublicKey>,
    question: Question,
    pending: HashMap<ChannelId, ChannelSettings>,
    sessions: HashMap<ChannelId, UnboundedSender<Control>>,
}

impl Connection {
    fn new(state: Arc<ServerState>) -> Connection {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed) as u64;
        let end = Arc::new(Notify::new());
        lock(&state.connections).push(Open { id, key: None, end: end.clone() });
        Connection { id, end, state, offered: None, question: Question::None, pending: HashMap::new(), sessions: HashMap::new() }
    }

    /// While the TV shows a code, a new computer can also answer a question.
    fn reject(&self, user: &str) -> Auth {
        let mut methods = vec![MethodKind::PublicKey];
        // Without a code on the TV, this method only tells the user what to do.
        if user == self.state.user.name {
            methods.push(MethodKind::KeyboardInteractive);
        }
        Auth::Reject { proceed_with_methods: Some(MethodSet::from(&methods[..])), partial_success: false }
    }

    fn can_pair(&self, user: &str) -> bool {
        user == self.state.user.name && self.state.pairing().as_ref().is_some_and(Pairing::open)
    }

    fn key_allowed(&self, user: &str, key: &PublicKey) -> bool {
        user == self.state.user.name && keys::allows(&self.state.folder, key)
    }

    fn ask(&mut self, question: Question, text: impl Into<Cow<'static, str>>) -> Auth {
        self.question = question;
        let prompts: Vec<(Cow<'static, str>, bool)> = match question {
            Question::None => vec![],
            Question::Code => vec![("Code on the TV: ".into(), true)],
            Question::Name => vec![("Name of this computer: ".into(), true)],
        };
        Auth::Partial { name: "".into(), instructions: text.into(), prompts: prompts.into() }
    }

    /// Checks the code of a new computer.
    fn check_code(&mut self, user: &str, answer: &str) -> std::io::Result<Auth> {
        let correct = match self.state.pairing().as_mut() {
            Some(pairing) => pairing.answer(self.id, answer)?,
            None => false,
        };
        Ok(match &self.offered {
            Some(key) if correct => {
                let text = format!("The code is correct. The TV saves the key {}.", keys::fingerprint(key));
                self.ask(Question::Name, text)
            }
            _ if self.can_pair(user) => self.ask(Question::Code, "The code is wrong."),
            _ => self.reject(user),
        })
    }

    /// Saves the key of the new computer and accepts the login.
    fn save(&mut self, user: &str, name: &str) -> std::io::Result<Auth> {
        let mut pairing = self.state.pairing();
        let (Some(pairing), Some(key)) = (pairing.as_mut().filter(|pairing| pairing.owned_by(self.id)), &self.offered) else {
            drop(pairing);
            return Ok(self.reject(user));
        };
        keys::add(&self.state.folder, key, name)?;
        pairing.finish(keys::fingerprint(key));
        self.state.login(self.id, key);
        info!("sshd: added a new computer");
        Ok(Auth::Accept)
    }

    fn start_session(&mut self, channel: ChannelId, session: &mut Session, kind: SessionKind) -> Result<(), russh::Error> {
        let Some(settings) = self.pending.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let request = Request { kind, pty: settings.pty, env: settings.env };
        match session::start(self.state.clone(), channel, session.handle(), request) {
            Ok(control) => {
                self.sessions.insert(channel, control);
                session.channel_success(channel)?;
            }
            Err(error) => {
                warn!("sshd: cannot start session: {error}");
                session.channel_failure(channel)?;
            }
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        lock(&self.state.connections).retain(|open| open.id != self.id);
        if let Some(pairing) = self.state.pairing().as_mut() {
            pairing.leave(self.id);
        }
        for sender in self.sessions.values() {
            let _ = sender.send(Control::Close);
        }
    }
}

const LOGIN_BANNER: &str =
    "TizenForge SSH: the TV runs only signed programs. Use unsigned <command> to run your own program in the loader.\n";

const ADD_A_COMPUTER: &str =
    "The TV does not know this computer. Open the SSH app on the TV and select \"Add a computer\". Then connect again.";

impl Handler for Connection {
    type Error = russh::Error;

    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(Some(LOGIN_BANNER.to_string()))
    }

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        Ok(self.reject(user))
    }

    async fn auth_password(&mut self, user: &str, _password: &str) -> Result<Auth, Self::Error> {
        Ok(self.reject(user))
    }

    async fn auth_publickey_offered(&mut self, user: &str, offer: PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        if !signature_allowed(offer.algorithm) {
            return Ok(self.reject(user));
        }
        if self.key_allowed(user, offer.public_key) {
            return Ok(Auth::Accept);
        }
        self.offered.get_or_insert_with(|| offer.public_key.clone());
        Ok(self.reject(user))
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        if signature_allowed(key.algorithm) && self.key_allowed(user, key.public_key) {
            info!("sshd: login accepted for user {user}");
            self.state.login(self.id, key.public_key);
            Ok(Auth::Accept)
        } else {
            Ok(self.reject(user))
        }
    }

    async fn auth_keyboard_interactive(
        &mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'_>>,
    ) -> Result<Auth, Self::Error> {
        let answer = response.map(|mut answers| String::from_utf8_lossy(&answers.next().unwrap_or_default()).into_owned());
        if user != self.state.user.name {
            return Ok(self.reject(user));
        }
        let result = match (self.question, answer) {
            (_, None) if self.offered.is_none() => {
                let text = "This computer has no SSH key. Run ssh-keygen, and then connect again.";
                Ok(self.ask(Question::None, text))
            }
            (_, None) if !self.can_pair(user) => Ok(self.ask(Question::None, ADD_A_COMPUTER)),
            (_, None) => Ok(self.ask(Question::Code, "The TV does not know this computer yet.")),
            (Question::Code, Some(answer)) => self.check_code(user, &answer),
            (Question::Name, Some(answer)) => self.save(user, &answer),
            (Question::None, Some(_)) => {
                // Without this change, the client asks the same question again.
                let methods = MethodSet::from(&[MethodKind::PublicKey][..]);
                return Ok(Auth::Reject { proceed_with_methods: Some(methods), partial_success: false });
            }
        };
        Ok(result.unwrap_or_else(|error| {
            warn!("sshd: cannot add a computer: {error}");
            self.reject(user)
        }))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.pending.insert(channel.id(), ChannelSettings { channel: Some(channel), ..Default::default() });
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        pix_width: u32,
        pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(settings) = self.pending.get_mut(&channel) {
            settings.pty =
                Some(PtySpec { term: term.to_string(), cols: col_width, rows: row_height, px_width: pix_width, px_height: pix_height });
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        variable_name: &str,
        variable_value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(settings) = self.pending.get_mut(&channel)
            && allowed_env(variable_name)
        {
            settings.env.retain(|(name, _)| name != variable_name);
            settings.env.push((variable_name.to_string(), variable_value.to_string()));
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.start_session(channel, session, SessionKind::Shell)
    }

    async fn exec_request(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        self.start_session(channel, session, SessionKind::Exec(data.to_vec()))
    }

    async fn subsystem_request(&mut self, channel: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        if name == "sftp"
            && let Some(stream) = self.pending.remove(&channel).and_then(|settings| settings.channel)
        {
            session.channel_success(channel)?;
            sftp::run(stream, session.handle(), self.state.user.home.clone());
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(sender) = self.sessions.get(&channel) {
            let _ = sender.send(Control::WindowChange { cols: col_width, rows: row_height });
            session.channel_success(channel)?;
        } else if let Some(settings) = self.pending.get_mut(&channel)
            && let Some(pty) = settings.pty.as_mut()
        {
            pty.cols = col_width;
            pty.rows = row_height;
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn signal(&mut self, channel: ChannelId, signal: russh::Sig, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(sender) = self.sessions.get(&channel) {
            let _ = sender.send(Control::Signal(signal));
        }
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(sender) = self.sessions.get(&channel) {
            let _ = sender.send(Control::Input(data.to_vec()));
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(sender) = self.sessions.get(&channel) {
            let _ = sender.send(Control::Eof);
        }
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        self.pending.remove(&channel);
        if let Some(sender) = self.sessions.remove(&channel) {
            let _ = sender.send(Control::Close);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sshd-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn new_key() -> PrivateKey {
        PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap()
    }

    #[test]
    fn host_key_is_created_once_with_private_permissions() {
        let dir = temp_dir("host-key");
        let first = host_key(&dir).unwrap();
        let path = dir.join(HOST_KEY_FILE);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "host key mode is {mode:o}");
        let second = host_key(&dir).unwrap();
        assert_eq!(first.public_key().key_data(), second.public_key().key_data());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_config_offers_only_public_key_authentication() {
        let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
        let config = config(key);
        assert_eq!(config.methods.as_ref(), [MethodKind::PublicKey]);
        assert_eq!(config.keys.len(), 1);
    }

    #[test]
    fn the_config_prefers_post_quantum_kex_and_refuses_sha1_signatures() {
        let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
        let config = config(key);
        assert_eq!(config.preferred.kex.first(), Some(&russh::kex::MLKEM768X25519_SHA256));
        assert!(!config.preferred.key.contains(&Algorithm::Rsa { hash: None }));
        assert!(config.preferred.key.contains(&Algorithm::Rsa { hash: Some(russh::keys::HashAlg::Sha256) }));
        assert!(!signature_allowed(&Algorithm::Rsa { hash: None }));
        assert!(signature_allowed(&Algorithm::Ed25519));
    }

    struct TestClient;

    impl russh::client::Handler for TestClient {
        type Error = russh::Error;

        async fn check_server_key(&mut self, _key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    async fn connect_test(addr: std::net::SocketAddr, user: &str, key: &PrivateKey) -> russh::client::Handle<TestClient> {
        let config = Arc::new(russh::client::Config::default());
        let mut session = russh::client::connect(config, addr, TestClient).await.unwrap();
        let auth =
            session.authenticate_publickey(user, russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None)).await.unwrap();
        assert!(auth.success());
        session
    }

    async fn start_test_server(name: &str, key: &PrivateKey) -> (std::net::SocketAddr, Arc<ServerState>, PathBuf) {
        let dir = temp_dir(name);
        let encoded = key.public_key().to_openssh().unwrap();
        fs::write(dir.join(keys::FILE), format!("{encoded}\n")).unwrap();
        let state = Arc::new(ServerState::new(&dir, current_user(), ToolPackages::new(&dir, "test"), None));
        let host = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
        let server_config = Arc::new(config(host));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, server_config, state.clone()));
        (addr, state, dir)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exec_streams_stdout_stderr_and_the_exit_status() {
        let key = new_key();
        let (addr, state, dir) = start_test_server("exec", &key).await;
        let session = connect_test(addr, &state.user.name, &key).await;
        let mut channel = session.channel_open_session().await.unwrap();
        channel.exec(true, "printf out; printf err >&2; exit 7").await.unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut status = None;
        while let Some(message) = tokio::time::timeout(Duration::from_secs(60), channel.wait()).await.unwrap() {
            match message {
                russh::ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                russh::ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
                russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                russh::ChannelMsg::Close => break,
                _ => {}
            }
        }
        assert_eq!(stdout, b"out");
        assert_eq!(stderr, b"err");
        assert_eq!(status, Some(7));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Starts a server for the OpenSSH clients and gives the key file and the client options.
    async fn start_system_server(dir: &Path) -> (Arc<ServerState>, std::net::SocketAddr, Vec<String>) {
        let key_path = dir.join("id_ed25519");
        let status =
            std::process::Command::new("ssh-keygen").args(["-t", "ed25519", "-N", "", "-q", "-f"]).arg(&key_path).status().unwrap();
        assert!(status.success());
        let public = fs::read_to_string(key_path.with_extension("pub")).unwrap();
        fs::write(dir.join(keys::FILE), public).unwrap();
        let state = Arc::new(ServerState::new(dir, current_user(), ToolPackages::new(dir, "test"), None));
        let host = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
        let server_config = Arc::new(config(host));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, server_config, state.clone()));
        let options = [
            "-F",
            "/dev/null",
            "-i",
            key_path.to_str().unwrap(),
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "BatchMode=yes",
            "-o",
            "LogLevel=ERROR",
        ];
        (state, addr, options.iter().map(|option| option.to_string()).collect())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn system_ssh_sees_the_exit_status() {
        let dir = temp_dir("system-ssh");
        let (state, addr, options) = start_system_server(&dir).await;
        for run in 0..10 {
            let output = tokio::process::Command::new("ssh")
                .args(&options)
                .args(["-p", &addr.port().to_string(), &format!("{}@{}", state.user.name, addr.ip()), "exit 7"])
                .output()
                .await
                .unwrap();
            assert_eq!(output.status.code(), Some(7), "run {run}: stderr {}", String::from_utf8_lossy(&output.stderr));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn system_scp_and_sftp_transfer_files() {
        let dir = temp_dir("system-sftp");
        let (state, addr, options) = start_system_server(&dir).await;
        let remote = format!("{}@{}", state.user.name, addr.ip());
        let local = dir.join("local.bin");
        let content: Vec<u8> = (0..700_000u32).map(|value| (value * 7 % 251) as u8).collect();
        fs::write(&local, &content).unwrap();
        fs::set_permissions(&local, fs::Permissions::from_mode(0o640)).unwrap();

        let upload = dir.join("uploaded.bin");
        let output = tokio::process::Command::new("scp")
            .args(&options)
            .args(["-p", "-P", &addr.port().to_string()])
            .arg(&local)
            .arg(format!("{remote}:{}", upload.display()))
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "scp upload: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(&upload).unwrap(), content);
        let metadata = fs::metadata(&upload).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        assert_eq!(metadata.mtime(), fs::metadata(&local).unwrap().mtime());

        let download = dir.join("downloaded.bin");
        let output = tokio::process::Command::new("scp")
            .args(&options)
            .args(["-P", &addr.port().to_string()])
            .arg(format!("{remote}:{}", upload.display()))
            .arg(&download)
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "scp download: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(&download).unwrap(), content);

        let batch = dir.join("batch");
        let base = dir.display();
        fs::write(
            &batch,
            format!(
                "mkdir {base}/folder\nrename {base}/uploaded.bin {base}/folder/moved.bin\nsymlink {base}/folder/moved.bin {base}/link\nls -l {base}/folder\nrm {base}/folder/moved.bin\nrmdir {base}/folder\n"
            ),
        )
        .unwrap();
        let output = tokio::process::Command::new("sftp")
            .args(&options)
            .args(["-P", &addr.port().to_string(), "-b"])
            .arg(&batch)
            .arg(&remote)
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "sftp: {stdout} {}", String::from_utf8_lossy(&output.stderr));
        assert!(stdout.contains("moved.bin"), "sftp output was {stdout:?}");
        assert_eq!(fs::read_link(dir.join("link")).unwrap(), dir.join("folder/moved.bin"));
        assert!(!dir.join("folder").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn system_sftp_df_reports_the_file_system() {
        let dir = temp_dir("system-sftp-df");
        let (state, addr, options) = start_system_server(&dir).await;
        let batch = dir.join("batch");
        fs::write(&batch, format!("df {}\ndf -i {}\n", dir.display(), dir.display())).unwrap();
        let output = tokio::process::Command::new("sftp")
            .args(&options)
            .args(["-P", &addr.port().to_string(), "-b"])
            .arg(&batch)
            .arg(format!("{}@{}", state.user.name, addr.ip()))
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "sftp: {stdout} {}", String::from_utf8_lossy(&output.stderr));
        let lines: Vec<&str> = stdout.lines().filter(|line| !line.starts_with("sftp>")).collect();
        assert!(lines.iter().any(|line| line.contains("Size") && line.contains("Avail")), "sftp output was {stdout:?}");
        assert!(lines.iter().any(|line| line.contains("Inodes") && line.contains("Avail")), "sftp output was {stdout:?}");
        let sizes: Vec<u64> = lines
            .iter()
            .filter(|line| !line.contains("Size") && !line.contains("Inodes"))
            .filter_map(|line| line.split_whitespace().next()?.parse().ok())
            .collect();
        // Some file systems, for example btrfs, report zero inodes, so only the size must be set.
        assert!(sizes.len() == 2 && sizes[0] > 0, "sftp output was {stdout:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interactive_pty_shell_echoes_and_exits_with_its_status() {
        let key = new_key();
        let (addr, state, dir) = start_test_server("pty", &key).await;
        let session = connect_test(addr, &state.user.name, &key).await;
        let mut channel = session.channel_open_session().await.unwrap();
        channel.request_pty(true, "xterm", 80, 24, 0, 0, &[]).await.unwrap();
        channel.request_shell(true).await.unwrap();
        channel.data_bytes(b"echo pty-hello; exit 7\n".to_vec()).await.unwrap();
        let mut output = Vec::new();
        let mut status = None;
        while let Some(message) = tokio::time::timeout(Duration::from_secs(60), channel.wait()).await.unwrap() {
            match message {
                russh::ChannelMsg::Data { data } => output.extend_from_slice(&data),
                russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                russh::ChannelMsg::Close => break,
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("pty-hello"), "output was {text:?}");
        assert_eq!(status, Some(7));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs `ssh` with a program that answers the questions, and gives the output and the questions.
    async fn answer(
        dir: &Path,
        addr: std::net::SocketAddr,
        options: &[String],
        code: &str,
        command: &str,
    ) -> (std::process::Output, String) {
        let (script, log) = (dir.join("askpass"), dir.join("questions"));
        let _ = fs::remove_file(&log);
        let text =
            format!("#!/bin/sh\necho \"$1\" >>{0}\ncase \"$1\" in *Code*) echo {code};; *Name*) echo 'my laptop';; esac\n", log.display());
        fs::write(&script, text).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let options: Vec<&str> = options
            .iter()
            .map(|option| match option.as_str() {
                "BatchMode=yes" => "BatchMode=no",
                "LogLevel=ERROR" => "LogLevel=INFO",
                option => option,
            })
            .collect();
        let run = tokio::process::Command::new("ssh")
            .args(options)
            .args(["-p", &addr.port().to_string(), &format!("{}@{}", current_user().name, addr.ip()), command])
            .env("SSH_ASKPASS", &script)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .output();
        let output = tokio::time::timeout(Duration::from_secs(60), run).await.unwrap().unwrap();
        (output, fs::read_to_string(&log).unwrap_or_default())
    }

    fn shown_code(state: &ServerState) -> String {
        match state.pairing().as_ref().unwrap().state() {
            tizenforge_ssh_core::status::State::Code(code) => code,
            state => panic!("no code: {state:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_computer_gets_access_with_the_code() {
        let dir = temp_dir("pairing");
        let (state, addr, options) = start_system_server(&dir).await;
        fs::remove_file(dir.join(keys::FILE)).unwrap();

        let (output, questions) = answer(&dir, addr, &options, "000000", "exit 7").await;
        assert_eq!((output.status.code(), questions.as_str()), (Some(255), ""), "without a code on the TV there is no question");
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(text.matches("Add a computer").count(), 1, "{text}");

        *state.pairing() = Some(Pairing::new(1, std::time::Instant::now()).unwrap());
        let wrong = if shown_code(&state) == "111111" { "222222" } else { "111111" };
        let (output, questions) = answer(&dir, addr, &options, wrong, "exit 7").await;
        assert_eq!(output.status.code(), Some(255));
        assert!(questions.contains("Code") && !questions.contains("Name"), "{questions}");
        assert!(!dir.join(keys::FILE).exists());

        *state.pairing() = Some(Pairing::new(2, std::time::Instant::now()).unwrap());
        let code = shown_code(&state);
        let (output, questions) = answer(&dir, addr, &options, &code, "exit 7").await;
        assert_eq!(output.status.code(), Some(7), "{questions} {}", String::from_utf8_lossy(&output.stderr));
        let list = keys::list(&dir).unwrap();
        assert_eq!(list[0].name, "my laptop");
        let fingerprint = keys::fingerprint(&list[0].key);
        assert_eq!(state.pairing().as_ref().unwrap().state(), tizenforge_ssh_core::status::State::Added(fingerprint.clone()));
        assert_eq!(state.take_logins(), BTreeSet::from([fingerprint]));

        let (output, questions) = answer(&dir, addr, &options, "000000", "exit 7").await;
        assert_eq!((output.status.code(), questions.as_str()), (Some(7), ""), "the TV knows the computer now");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_computer_without_a_key_gets_no_question() {
        let dir = temp_dir("pairing-no-key");
        let (state, addr, mut options) = start_system_server(&dir).await;
        options[3] = "/dev/null".into();
        *state.pairing() = Some(Pairing::new(1, std::time::Instant::now()).unwrap());
        let (output, questions) = answer(&dir, addr, &options, &shown_code(&state), "exit 7").await;
        assert_eq!((output.status.code(), questions.as_str()), (Some(255), ""));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Run ssh-keygen"), "{}", String::from_utf8_lossy(&output.stderr));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_user_can_end_the_connections_of_a_key() {
        let (key, dir) = (new_key(), temp_dir("disconnect-pid"));
        let (addr, state, server_dir) = start_test_server("disconnect", &key).await;
        let session = connect_test(addr, &state.user.name, &key).await;
        let mut channel = session.channel_open_session().await.unwrap();
        let file = dir.join("pid");
        channel.exec(true, format!("echo $$ >{}; exec sleep 60", file.display())).await.unwrap();
        let wait = async {
            while fs::read_to_string(&file).unwrap_or_default().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait).await.unwrap();
        let pid = fs::read_to_string(&file).unwrap().trim().to_string();
        let fingerprint = keys::fingerprint(key.public_key());
        assert_eq!(state.connected(), BTreeSet::from([fingerprint.clone()]));
        state.disconnect(Some("another key"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!state.connected().is_empty());
        state.disconnect(Some(&fingerprint));
        let end = async {
            while channel.wait().await.is_some() {}
            while Path::new("/proc").join(&pid).exists() || !state.connected().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), end).await.expect("the shell ends with the connection");
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&server_dir).unwrap();
    }
}
