//! The `authorized_keys` file. The comment of a key is the name of the computer.
use russh::keys::ssh_key::HashAlg;
use russh::keys::{PublicKey, PublicKeyBase64};
use std::io;
use std::path::Path;
use tizenforge_ssh_core::files;

pub const FILE: &str = "authorized_keys";
const NAME_LIMIT: usize = 32;

pub struct Entry {
    pub key: PublicKey,
    pub name: String,
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Gives the public key of an `authorized_keys` line. The line can have options before the key type
/// and a comment after the key data.
pub fn parse(line: &str) -> Option<Entry> {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let rest = &line[pos..];
        if (rest.starts_with("ssh-") || rest.starts_with("ecdsa-") || rest.starts_with("sk-"))
            && let Ok(key) = PublicKey::from_openssh(rest)
        {
            let comment = rest.split_whitespace().skip(2).collect::<Vec<_>>().join(" ");
            let name = if comment.is_empty() { format!("Key {}", tail(&fingerprint(&key))) } else { comment };
            return Some(Entry { key, name });
        }
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }
    None
}

fn tail(fingerprint: &str) -> &str {
    &fingerprint[fingerprint.len().saturating_sub(6)..]
}

fn read(folder: &Path) -> io::Result<String> {
    match files::read(&folder.join(FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

/// The keys of the file in their order. A key with two lines comes once.
pub fn list(folder: &Path) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = Vec::new();
    for entry in read(folder)?.lines().map(str::trim).filter(|line| !line.starts_with('#')).filter_map(parse) {
        if !entries.iter().any(|known| known.key.key_data() == entry.key.key_data()) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Reads the file for each login, so a new key works immediately.
pub fn allows(folder: &Path, offered: &PublicKey) -> bool {
    match list(folder) {
        Ok(entries) => entries.iter().any(|entry| entry.key.key_data() == offered.key_data()),
        Err(error) => {
            log::warn!("sshd: {FILE}: {error}");
            false
        }
    }
}

pub fn add(folder: &Path, key: &PublicKey, name: &str) -> io::Result<()> {
    let mut text = read(folder)?;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text += &format!("{} {} {}\n", key.algorithm(), key.public_key_base64(), clean(name));
    files::replace(folder, FILE, &text, true)
}

/// Deletes each line with the key. All other lines stay as they are.
pub fn remove(folder: &Path, unwanted: &str) -> io::Result<()> {
    let is_unwanted =
        |line: &&str| !line.trim_start().starts_with('#') && parse(line).is_some_and(|entry| fingerprint(&entry.key) == unwanted);
    let text: String = read(folder)?.split_inclusive('\n').filter(|line| !is_unwanted(line)).collect();
    files::replace(folder, FILE, &text, true)
}

/// A name becomes a part of a line, so it has no control characters.
fn clean(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c.is_whitespace() || c.is_control()).filter(|word| !word.is_empty()).collect();
    let name: String = words.join(" ").chars().take(NAME_LIMIT).collect();
    if name.is_empty() { "Computer".into() } else { name.trim_end().into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tests::{new_key, temp_dir};
    use std::fs;

    #[test]
    fn a_line_can_have_options_and_a_name() {
        let key = new_key();
        let encoded = format!("{} {}", key.public_key().algorithm(), key.public_key().public_key_base64());
        let entry = parse(&format!("from=\"192.0.2.1\",no-agent-forwarding {encoded} me@my laptop")).unwrap();
        assert_eq!(entry.key.key_data(), key.public_key().key_data());
        assert_eq!(entry.name, "me@my laptop");
        assert!(parse(&encoded).unwrap().name.starts_with("Key "));
        assert!(parse("# comment").is_none() && parse("").is_none());
    }

    #[test]
    fn only_listed_keys_match() {
        let dir = temp_dir("keys-match");
        let (listed, other) = (new_key(), new_key());
        assert!(!allows(&dir, listed.public_key()), "no file");
        let encoded = listed.public_key().to_openssh().unwrap();
        fs::write(dir.join(FILE), format!("# key\n{encoded} user@host\n#{}\n", other.public_key().to_openssh().unwrap())).unwrap();
        assert!(allows(&dir, listed.public_key()));
        assert!(!allows(&dir, other.public_key()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_keeps_the_other_lines() {
        let dir = temp_dir("keys-change");
        let (first, second) = (new_key(), new_key());
        let start = format!("# mine\nno-pty {}", first.public_key().to_openssh().unwrap());
        fs::write(dir.join(FILE), &start).unwrap();
        add(&dir, second.public_key(), " my\n laptop\u{7} ").unwrap();
        let names: Vec<String> = list(&dir).unwrap().into_iter().map(|entry| entry.name).collect();
        assert_eq!(names[1], "my laptop");
        assert!(allows(&dir, first.public_key()) && allows(&dir, second.public_key()));
        remove(&dir, &fingerprint(second.public_key())).unwrap();
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{start}\n"));
        assert_eq!([clean("\n"), clean(&"x".repeat(99))], ["Computer".to_string(), "x".repeat(NAME_LIMIT)]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
