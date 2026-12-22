use bytes::Bytes;
use log::debug;
use russh::Channel;
use russh::server::{self, Msg};
use russh_sftp::de;
use russh_sftp::extensions::{
    self, ExpandPathExtension, FsyncExtension, HardlinkExtension, LimitsExtension, PosixRenameExtension, Statvfs, StatvfsExtension,
};
use russh_sftp::protocol::{
    Attrs, Data, ExtendedReply, File as Entry, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString, Status, StatusCode,
    Version,
};
use russh_sftp::server::{Handler, StatusReply};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, OsStr};
use std::fs::{self, DirBuilder, File, FileTimes, OpenOptions, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, FileExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

/// The largest packet that the client can send. The `russh-sftp` server refuses larger packets.
const MAX_PACKET: u32 = 256 * 1024;
/// Leaves space for the packet header in a read reply and in a write request.
const MAX_DATA: u32 = MAX_PACKET - 1024;
const MAX_HANDLES: usize = 512;
/// The number of names in one `SSH_FXP_NAME` reply to `SSH_FXP_READDIR`, the same as OpenSSH.
const NAMES_PER_READDIR: usize = 100;
/// `russh-sftp` has no name for this OpenSSH extension.
const FSTATVFS: &str = "fstatvfs@openssh.com";
/// The `SSH2_FXE_STATVFS_ST_RDONLY` and `SSH2_FXE_STATVFS_ST_NOSUID` flags of OpenSSH. Linux uses
/// the same values for `ST_RDONLY` and `ST_NOSUID`.
const STATVFS_FLAGS: u64 = 0x1 | 0x2;

/// Serves the SFTP protocol on a session channel. Relative paths start at `home`. When the client
/// closes its side, the server sends an exit status before the channel closes, because OpenSSH
/// `scp` fails without one.
pub fn run(channel: Channel<Msg>, handle: server::Handle, home: PathBuf) {
    let id = channel.id();
    let (mut local, remote) = tokio::io::duplex(2 * MAX_PACKET as usize);
    let config = russh_sftp::server::Config { max_client_packet_len: MAX_PACKET };
    let server = Sftp { home, handles: HashMap::new(), next_handle: 0 };
    tokio::spawn(async move {
        russh_sftp::server::run_with_config(remote, server, config).await;
        let mut stream = channel.into_stream();
        let status = match tokio::io::copy_bidirectional(&mut stream, &mut local).await {
            Ok(_) => 0,
            Err(error) => {
                debug!("sshd: sftp stream: {error}");
                1
            }
        };
        let _ = handle.exit_status_request(id, status).await;
    });
}

enum Open {
    File(Arc<File>),
    Dir { path: PathBuf, entries: VecDeque<Entry> },
}

struct Sftp {
    home: PathBuf,
    handles: HashMap<Vec<u8>, Open>,
    next_handle: u64,
}

fn failure(error: io::Error) -> StatusReply {
    let code = match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    };
    code.with_message(error.to_string())
}

fn success(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Success".to_string(), language_tag: "en-US".to_string() }
}

async fn blocking<T, F>(work: F) -> Result<T, StatusReply>
where
    T: Send + 'static,
    F: FnOnce() -> io::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(failure),
        Err(error) => Err(StatusCode::Failure.with_message(error.to_string())),
    }
}

/// Removes `.` and `..` from an absolute path without access to the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::Normal(name) => normal.push(name),
            Component::ParentDir => {
                normal.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    normal
}

/// Gives the canonical path. A path that does not exist yet, for example an upload target, gets
/// only the lexical normalization.
fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize(path))
}

/// Gives the entry with an `ls -l` line. The line of `russh-sftp` marks only folders, so the
/// first character is set here from the file type.
fn directory_entry(name: Vec<u8>, metadata: &fs::Metadata) -> Entry {
    let mut entry = Entry::new(name, FileAttributes::from(metadata));
    let kind = metadata.file_type();
    let mark = if kind.is_symlink() {
        "l"
    } else if kind.is_dir() {
        "d"
    } else if kind.is_char_device() {
        "c"
    } else if kind.is_block_device() {
        "b"
    } else if kind.is_fifo() {
        "p"
    } else if kind.is_socket() {
        "s"
    } else {
        "-"
    };
    entry.longname.replace_range(..1, mark);
    entry
}

fn read_directory(path: &Path) -> io::Result<VecDeque<Entry>> {
    let mut entries = VecDeque::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let Ok(metadata) = entry.path().symlink_metadata() else {
            continue;
        };
        entries.push_back(directory_entry(entry.file_name().into_vec(), &metadata));
    }
    Ok(entries)
}

/// Converts the result of `statvfs64` to the reply of `statvfs@openssh.com`. The 64-bit call
/// prevents `EOVERFLOW` for large file systems on the 32-bit TV.
fn statvfs_reply(stat: &libc::statvfs64) -> Statvfs {
    Statvfs {
        block_size: stat.f_bsize as u64,
        fragment_size: stat.f_frsize as u64,
        blocks: stat.f_blocks,
        blocks_free: stat.f_bfree,
        blocks_avail: stat.f_bavail,
        inodes: stat.f_files,
        inodes_free: stat.f_ffree,
        inodes_avail: stat.f_favail,
        fs_id: stat.f_fsid as u64,
        flags: stat.f_flag as u64 & STATVFS_FLAGS,
        name_max: stat.f_namemax as u64,
    }
}

fn path_statvfs(path: &Path) -> io::Result<Statvfs> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: an all-zero statvfs64 is a valid value of this plain C struct.
    let mut stat: libc::statvfs64 = unsafe { std::mem::zeroed() };
    // SAFETY: path is a NUL-terminated string and stat is a valid statvfs64 for the call to write.
    if unsafe { libc::statvfs64(path.as_ptr(), &mut stat) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(statvfs_reply(&stat))
}

fn file_statvfs(file: &File) -> io::Result<Statvfs> {
    // SAFETY: an all-zero statvfs64 is a valid value of this plain C struct.
    let mut stat: libc::statvfs64 = unsafe { std::mem::zeroed() };
    // SAFETY: file owns an open descriptor and stat is a valid statvfs64 for the call to write.
    if unsafe { libc::fstatvfs64(file.as_raw_fd(), &mut stat) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(statvfs_reply(&stat))
}

fn statvfs_packet(id: u32, stat: &Statvfs) -> Result<Packet, StatusReply> {
    let data = russh_sftp::ser::to_bytes(stat).map_err(|_| StatusReply::from(StatusCode::Failure))?;
    Ok(ExtendedReply { id, data: data.to_vec() }.into())
}

fn file_times(attrs: &FileAttributes) -> Option<FileTimes> {
    if attrs.atime.is_none() && attrs.mtime.is_none() {
        return None;
    }
    let mut times = FileTimes::new();
    if let Some(atime) = attrs.atime {
        times = times.set_accessed(UNIX_EPOCH + Duration::from_secs(atime.into()));
    }
    if let Some(mtime) = attrs.mtime {
        times = times.set_modified(UNIX_EPOCH + Duration::from_secs(mtime.into()));
    }
    Some(times)
}

fn set_path_times(path: &Path, attrs: &FileAttributes) -> io::Result<()> {
    if attrs.atime.is_none() && attrs.mtime.is_none() {
        return Ok(());
    }
    let time = |value: Option<u32>| match value {
        Some(seconds) => libc::timespec { tv_sec: libc::time_t::try_from(seconds).unwrap_or(libc::time_t::MAX), tv_nsec: 0 },
        None => libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
    };
    let times = [time(attrs.atime), time(attrs.mtime)];
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: path is a NUL-terminated string and times points to two timespec values, as
    // utimensat requires. Both live until the call returns.
    if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Applies the attributes of `SSH_FXP_SETSTAT` or `SSH_FXP_FSETSTAT` in the order of OpenSSH.
fn set_attributes(path: &Path, file: Option<&File>, attrs: &FileAttributes) -> io::Result<()> {
    if let Some(size) = attrs.size {
        match file {
            Some(file) => file.set_len(size)?,
            None => OpenOptions::new().write(true).open(path)?.set_len(size)?,
        }
    }
    if let Some(mode) = attrs.permissions {
        let permissions = Permissions::from_mode(mode & 0o7777);
        match file {
            Some(file) => file.set_permissions(permissions)?,
            None => fs::set_permissions(path, permissions)?,
        }
    }
    match (file, file_times(attrs)) {
        (Some(file), Some(times)) => file.set_times(times)?,
        (None, Some(_)) => set_path_times(path, attrs)?,
        (_, None) => {}
    }
    if attrs.uid.is_some() || attrs.gid.is_some() {
        match file {
            Some(file) => std::os::unix::fs::fchown(file, attrs.uid, attrs.gid)?,
            None => std::os::unix::fs::chown(path, attrs.uid, attrs.gid)?,
        }
    }
    Ok(())
}

impl Sftp {
    fn local(&self, path: &[u8]) -> PathBuf {
        if path.is_empty() { self.home.clone() } else { self.home.join(OsStr::from_bytes(path)) }
    }

    fn insert(&mut self, id: u32, open: Open) -> Result<Handle, StatusReply> {
        if self.handles.len() >= MAX_HANDLES {
            return Err(StatusCode::Failure.with_message("too many open handles"));
        }
        self.next_handle += 1;
        let handle = self.next_handle.to_string().into_bytes();
        self.handles.insert(handle.clone(), open);
        Ok(Handle { id, handle: handle.into() })
    }

    fn file(&self, handle: &SftpHandle) -> Result<Arc<File>, StatusReply> {
        match self.handles.get(handle.as_bytes()) {
            Some(Open::File(file)) => Ok(file.clone()),
            _ => Err(StatusCode::Failure.with_message("invalid handle")),
        }
    }

    fn name(id: u32, path: PathBuf) -> Name {
        Name { id, files: vec![Entry::dummy(path)] }
    }

    /// Implements `expand-path@openssh.com`: `~` and `~/` start at the home folder, and other
    /// relative paths start there too.
    fn expand_path(&self, path: &[u8]) -> Result<PathBuf, StatusReply> {
        let relative = match path {
            b"~" => &[][..],
            [b'~', b'/', rest @ ..] => rest,
            [b'~', ..] => return Err(StatusCode::OpUnsupported.with_message("only the home folder of the login user is known")),
            _ => path,
        };
        Ok(real_path(&self.local(relative)))
    }

    async fn extension(&mut self, id: u32, request: &str, data: Vec<u8>) -> Result<Packet, StatusReply> {
        let mut data = Bytes::from(data);
        let bad = |_| StatusReply::from(StatusCode::BadMessage);
        match request {
            extensions::LIMITS => {
                let limits = LimitsExtension {
                    max_packet_len: MAX_PACKET.into(),
                    max_read_len: MAX_DATA.into(),
                    max_write_len: MAX_DATA.into(),
                    max_open_handles: MAX_HANDLES as u64,
                };
                let data = russh_sftp::ser::to_bytes(&limits).map_err(|_| StatusReply::from(StatusCode::Failure))?;
                Ok(ExtendedReply { id, data: data.to_vec() }.into())
            }
            extensions::POSIX_RENAME => {
                let request: PosixRenameExtension = de::from_bytes(&mut data).map_err(bad)?;
                let (from, to) = (self.local(&request.oldpath), self.local(&request.newpath));
                blocking(move || fs::rename(from, to)).await?;
                Ok(success(id).into())
            }
            extensions::HARDLINK => {
                let request: HardlinkExtension = de::from_bytes(&mut data).map_err(bad)?;
                let (from, to) = (self.local(&request.oldpath), self.local(&request.newpath));
                blocking(move || fs::hard_link(from, to)).await?;
                Ok(success(id).into())
            }
            extensions::FSYNC => {
                let request: FsyncExtension = de::from_bytes(&mut data).map_err(bad)?;
                let file = self.file(&request.handle)?;
                blocking(move || file.sync_all()).await?;
                Ok(success(id).into())
            }
            extensions::STATVFS => {
                let request: StatvfsExtension = de::from_bytes(&mut data).map_err(bad)?;
                let path = self.local(&request.path);
                let stat = blocking(move || path_statvfs(&path)).await?;
                statvfs_packet(id, &stat)
            }
            FSTATVFS => {
                let handle: SftpHandle = de::from_bytes(&mut data).map_err(bad)?;
                let stat = match self.handles.get(handle.as_bytes()) {
                    Some(Open::File(file)) => {
                        let file = file.clone();
                        blocking(move || file_statvfs(&file)).await?
                    }
                    Some(Open::Dir { path, .. }) => {
                        let path = path.clone();
                        blocking(move || path_statvfs(&path)).await?
                    }
                    None => return Err(StatusCode::Failure.with_message("invalid handle")),
                };
                statvfs_packet(id, &stat)
            }
            extensions::EXPAND_PATH => {
                let request: ExpandPathExtension = de::from_bytes(&mut data).map_err(bad)?;
                Ok(Sftp::name(id, self.expand_path(&request.path)?).into())
            }
            _ => Err(StatusCode::OpUnsupported.into()),
        }
    }
}

impl Handler for Sftp {
    type Error = StatusReply;

    fn unimplemented(&self) -> StatusReply {
        StatusCode::OpUnsupported.into()
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, StatusReply> {
        let mut version = Version::new();
        for name in [extensions::POSIX_RENAME, extensions::HARDLINK, extensions::FSYNC, extensions::LIMITS, extensions::EXPAND_PATH] {
            version.extensions.insert(name.to_string(), "1".to_string());
        }
        for name in [extensions::STATVFS, FSTATVFS] {
            version.extensions.insert(name.to_string(), "2".to_string());
        }
        Ok(version)
    }

    async fn open(&mut self, id: u32, filename: SftpString, pflags: OpenFlags, attrs: FileAttributes) -> Result<Handle, StatusReply> {
        let path = self.local(&filename);
        let mut options = OpenOptions::from(pflags);
        options.mode(attrs.permissions.map_or(0o666, |mode| mode & 0o7777));
        let file = blocking(move || options.open(path)).await?;
        self.insert(id, Open::File(Arc::new(file)))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, StatusReply> {
        match self.handles.remove(handle.as_bytes()) {
            Some(_) => Ok(success(id)),
            None => Err(StatusCode::Failure.with_message("invalid handle")),
        }
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, StatusReply> {
        let file = self.file(&handle)?;
        let len = len.min(MAX_DATA) as usize;
        let data = blocking(move || {
            let mut buffer = vec![0u8; len];
            loop {
                match file.read_at(&mut buffer, offset) {
                    Ok(count) => {
                        buffer.truncate(count);
                        return Ok(buffer);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
        })
        .await?;
        if data.is_empty() && len > 0 {
            return Err(StatusCode::Eof.into());
        }
        Ok(Data { id, data })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, StatusReply> {
        let file = self.file(&handle)?;
        blocking(move || file.write_all_at(&data, offset)).await?;
        Ok(success(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusReply> {
        let path = self.local(&path);
        let metadata = blocking(move || fs::symlink_metadata(path)).await?;
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusReply> {
        let path = self.local(&path);
        let metadata = blocking(move || fs::metadata(path)).await?;
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, StatusReply> {
        let metadata = match self.handles.get(handle.as_bytes()) {
            Some(Open::File(file)) => {
                let file = file.clone();
                blocking(move || file.metadata()).await?
            }
            Some(Open::Dir { path, .. }) => {
                let path = path.clone();
                blocking(move || fs::metadata(path)).await?
            }
            None => return Err(StatusCode::Failure.with_message("invalid handle")),
        };
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Result<Status, StatusReply> {
        let path = self.local(&path);
        blocking(move || set_attributes(&path, None, &attrs)).await?;
        Ok(success(id))
    }

    async fn fsetstat(&mut self, id: u32, handle: SftpHandle, attrs: FileAttributes) -> Result<Status, StatusReply> {
        match self.handles.get(handle.as_bytes()) {
            Some(Open::File(file)) => {
                let file = file.clone();
                blocking(move || set_attributes(Path::new(""), Some(&file), &attrs)).await?;
            }
            Some(Open::Dir { path, .. }) => {
                let path = path.clone();
                blocking(move || set_attributes(&path, None, &attrs)).await?;
            }
            None => return Err(StatusCode::Failure.with_message("invalid handle")),
        }
        Ok(success(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, StatusReply> {
        let path = self.local(&path);
        let (path, entries) = blocking(move || read_directory(&path).map(|entries| (path, entries))).await?;
        self.insert(id, Open::Dir { path, entries })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusReply> {
        match self.handles.get_mut(handle.as_bytes()) {
            Some(Open::Dir { entries, .. }) => {
                if entries.is_empty() {
                    return Err(StatusCode::Eof.into());
                }
                let count = entries.len().min(NAMES_PER_READDIR);
                Ok(Name { id, files: entries.drain(..count).collect() })
            }
            _ => Err(StatusCode::Failure.with_message("invalid handle")),
        }
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, StatusReply> {
        let path = self.local(&filename);
        blocking(move || fs::remove_file(path)).await?;
        Ok(success(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Result<Status, StatusReply> {
        let path = self.local(&path);
        let mode = attrs.permissions.map_or(0o777, |mode| mode & 0o7777);
        blocking(move || DirBuilder::new().mode(mode).create(path)).await?;
        Ok(success(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, StatusReply> {
        let path = self.local(&path);
        blocking(move || fs::remove_dir(path)).await?;
        Ok(success(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, StatusReply> {
        let path = self.local(&path);
        let real = blocking(move || Ok(real_path(&path))).await?;
        Ok(Sftp::name(id, real))
    }

    async fn rename(&mut self, id: u32, oldpath: SftpString, newpath: SftpString) -> Result<Status, StatusReply> {
        let (from, to) = (self.local(&oldpath), self.local(&newpath));
        blocking(move || {
            // SFTP version 3 requires that a rename does not replace an existing file.
            if fs::symlink_metadata(&to).is_ok() {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            fs::rename(from, to)
        })
        .await?;
        Ok(success(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, StatusReply> {
        let path = self.local(&path);
        let target = blocking(move || fs::read_link(path)).await?;
        Ok(Sftp::name(id, target))
    }

    /// OpenSSH sends the link target first and the path of the new link second, in the reverse
    /// order of the draft. `russh-sftp` names the fields in the order of the draft.
    async fn symlink(&mut self, id: u32, linkpath: SftpString, targetpath: SftpString) -> Result<Status, StatusReply> {
        let target = PathBuf::from(OsStr::from_bytes(&linkpath));
        let link = self.local(&targetpath);
        blocking(move || std::os::unix::fs::symlink(target, link)).await?;
        Ok(success(id))
    }

    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Result<Packet, StatusReply> {
        self.extension(id, &request, data).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_removes_dot_components() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(normalize(Path::new("/../..")), PathBuf::from("/"));
    }

    #[test]
    fn directory_entries_mark_the_file_type() {
        let dir = std::env::temp_dir().join(format!("sshd-test-sftp-entry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("folder")).unwrap();
        fs::write(dir.join("file"), b"x").unwrap();
        std::os::unix::fs::symlink("file", dir.join("link")).unwrap();
        let mut lines: Vec<String> = read_directory(&dir).unwrap().into_iter().map(|entry| entry.longname).collect();
        lines.sort_by_key(|line| line.rsplit(' ').next().unwrap().to_string());
        let marks: Vec<char> = lines.iter().map(|line| line.chars().next().unwrap()).collect();
        assert_eq!(marks, ['-', 'd', 'l'], "lines were {lines:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn expand_path_starts_at_the_home_folder() {
        let server = Sftp { home: PathBuf::from("/nonexistent-home"), handles: HashMap::new(), next_handle: 0 };
        assert_eq!(server.expand_path(b"~").unwrap(), PathBuf::from("/nonexistent-home"));
        assert_eq!(server.expand_path(b"~/a/../b").unwrap(), PathBuf::from("/nonexistent-home/b"));
        assert_eq!(server.expand_path(b"c").unwrap(), PathBuf::from("/nonexistent-home/c"));
        assert_eq!(server.expand_path(b"/tmp/../d").unwrap(), PathBuf::from("/d"));
        assert!(server.expand_path(b"~other").is_err());
    }
}
