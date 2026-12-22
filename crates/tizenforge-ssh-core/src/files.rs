//! Files in the data folder that the root service and the owner app exchange.
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const LABEL: &CStr = c"security.SMACK64";
const LIMIT: u64 = 256 * 1024;

/// Reads a regular file. An owner app can write the folder, so the root service must not follow a link or wait on a pipe.
pub fn read(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let data = file.metadata()?;
    if !data.is_file() || data.len() > LIMIT {
        return Err(io::Error::other("not a small regular file"));
    }
    let mut text = String::new();
    file.take(LIMIT).read_to_string(&mut text)?;
    Ok(text)
}

/// A value that changes when another file takes the place of `path`.
pub fn stamp(path: &Path) -> Option<(u64, i64, i64)> {
    let data = fs::symlink_metadata(path).ok()?;
    Some((data.ino(), data.mtime(), data.mtime_nsec()))
}

/// Writes a file that only the owner of the folder and root can read. `durable` waits for the flash memory.
pub fn replace(folder: &Path, name: &str, text: &str, durable: bool) -> io::Result<()> {
    let pending = folder.join(format!(".{name}.pending"));
    let _ = fs::remove_file(&pending);
    // create_new does not follow a symbolic link.
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&pending)?;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        give(&file, folder, &pending)?;
    }
    file.write_all(text.as_bytes())?;
    if durable {
        file.sync_all()?;
    }
    fs::rename(pending, folder.join(name))
}

/// Gives a file of the root service the owner and the Smack label of the folder. The owner app cannot read it otherwise.
fn give(file: &fs::File, folder: &Path, path: &Path) -> io::Result<()> {
    let owner = fs::metadata(folder)?;
    // SAFETY: the descriptor is open.
    if unsafe { libc::fchown(file.as_raw_fd(), owner.uid(), owner.gid()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let text = |path: &Path| CString::new(path.as_os_str().as_encoded_bytes());
    let (from, to) = (text(folder)?, text(path)?);
    let mut label = [0u8; 256];
    // SAFETY: the strings end with a null byte, and the length is the length of the buffer.
    let size = unsafe { libc::lgetxattr(from.as_ptr(), LABEL.as_ptr(), label.as_mut_ptr().cast(), label.len()) };
    let Ok(size) = usize::try_from(size) else {
        let e = io::Error::last_os_error();
        // A computer without Smack has no labels.
        return if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) { Ok(()) } else { Err(e) };
    };
    // SAFETY: as above, and the kernel wrote `size` bytes to the buffer.
    if unsafe { libc::lsetxattr(to.as_ptr(), LABEL.as_ptr(), label.as_ptr().cast(), size, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_is_private_and_read_refuses_links() {
        let folder = std::env::temp_dir().join(format!("ssh-core-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        replace(&folder, "a", "one", true).unwrap();
        let first = stamp(&folder.join("a"));
        replace(&folder, "a", "two", false).unwrap();
        assert_eq!(read(&folder.join("a")).unwrap(), "two");
        assert_ne!(first, stamp(&folder.join("a")));
        assert_eq!(fs::metadata(folder.join("a")).unwrap().mode() & 0o777, 0o600);
        std::os::unix::fs::symlink("a", folder.join("link")).unwrap();
        assert!(read(&folder.join("link")).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
