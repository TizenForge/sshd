//! The hint for a refused program. sshd reads the stderr of a session, or the terminal output, line by line. After a
//! refusal of the TV it writes one hint, so the hint also comes for a program in a pipeline or in an `&&` list.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The bash of the TV refuses an unsigned script with this message and the path of the script.
const SCRIPT: &str = "[uep][bash] the file is NOT signed!! : ";
/// The kernel refuses an unsigned program with EPERM or EACCES. A file without the executable bit also gives EACCES.
const DENIED: [&str; 2] = [": Operation not permitted", ": Permission denied"];
const MAX_LINE: usize = 4096;

pub struct Scanner {
    line: Vec<u8>,
    /// The command of the last hint, until a different line comes. A loop of refusals gives only one hint.
    last: Option<String>,
    /// A relative path of a message is relative to this folder: `/proc/<pid>/cwd` of the shell.
    base: PathBuf,
    newline: &'static str,
}

impl Scanner {
    pub fn new(base: PathBuf, terminal: bool) -> Scanner {
        Scanner { line: Vec::new(), last: None, base, newline: if terminal { "\r\n" } else { "\n" } }
    }

    /// Reads a part of the output. Gives the hints for the complete lines in it.
    pub fn feed(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let mut hints = String::new();
        for &byte in data {
            if byte == b'\n' {
                let line = String::from_utf8_lossy(&self.line).into_owned();
                self.line.clear();
                let command = self.command(&plain(&line));
                if command.is_some() && command != self.last {
                    hints.push_str(&format!(
                        "tizenforge: the TV runs only signed programs. Try: unsigned {}{}",
                        command.as_deref().unwrap_or_default(),
                        self.newline
                    ));
                }
                if command.is_some() || !line.trim().is_empty() {
                    self.last = command;
                }
            } else if self.line.len() < MAX_LINE {
                self.line.push(byte);
            }
        }
        (!hints.is_empty()).then(|| hints.into_bytes())
    }

    fn command(&self, line: &str) -> Option<String> {
        if let Some(start) = line.find(SCRIPT) {
            Some(format!("bash {}", quote(line[start + SCRIPT.len()..].trim())))
        } else {
            let body = DENIED.iter().find_map(|end| line.strip_suffix(end))?;
            // bash writes "/bin/bash: ./x: Operation not permitted", and for a command string "bash: line 1: ./x: ...".
            let (shell, rest) = body.split_once(": ")?;
            if !matches!(shell.rsplit('/').next(), Some("bash" | "sh" | "-bash" | "-sh")) {
                return None;
            }
            let path = rest.rsplit(": ").next()?;
            let metadata = std::fs::metadata(self.base.join(path)).ok()?;
            // A file without the executable bit gives the same message, and unsigned does not help there.
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
            Some(quote(path))
        }
    }
}

/// The line without the colour sequences of the terminal and without a carriage return.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.next() == Some('[') {
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn quote(path: &str) -> String {
    if !path.is_empty() && path.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+,:=@%".contains(c)) {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// The folder for the relative paths of the session with the process `pid`.
pub fn session_folder(pid: u32) -> PathBuf {
    Path::new("/proc").join(pid.to_string()).join("cwd")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder() -> PathBuf {
        let root = std::env::temp_dir().join(format!("sshd-test-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("my dir")).unwrap();
        for (name, mode) in [("t", 0o755), ("my dir/t", 0o755), ("text", 0o644)] {
            fs::write(root.join(name), "").unwrap();
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        root
    }

    fn hints(scanner: &mut Scanner, output: &str) -> String {
        String::from_utf8(scanner.feed(output.as_bytes()).unwrap_or_default()).unwrap()
    }

    #[test]
    fn a_refused_script_gives_a_hint_with_bash() {
        let mut scanner = Scanner::new(PathBuf::from("/nonexistent"), false);
        let output = "\x1b[1;31m[uep][bash] the file is NOT signed!! : /tmp/hi.sh\x1b[0m\n";
        assert_eq!(
            hints(&mut scanner, &format!("hi\n{output}")),
            "tizenforge: the TV runs only signed programs. Try: unsigned bash /tmp/hi.sh\n"
        );
        // A direct repeat of the refusal, for example in a loop, gives no second hint.
        assert_eq!(hints(&mut scanner, output), "");
        // After a different line, for example a new prompt, the same refusal gives the hint again.
        assert!(hints(&mut scanner, &format!("$ \n{output}")).ends_with("unsigned bash /tmp/hi.sh\n"));
        let output = "[uep][bash] the file is NOT signed!! : ./it's.sh\n";
        assert!(hints(&mut scanner, output).ends_with("unsigned bash './it'\\''s.sh'\n"));
    }

    #[test]
    fn a_refused_program_gives_a_hint_only_for_an_executable_file() {
        let root = folder();
        let mut scanner = Scanner::new(root.clone(), true);
        assert_eq!(
            hints(&mut scanner, "/bin/bash: ./t: Operation not permitted\r\n"),
            "tizenforge: the TV runs only signed programs. Try: unsigned ./t\r\n"
        );
        assert!(hints(&mut scanner, "bash: line 1: t: Permission denied\n").ends_with("unsigned t\r\n"));
        assert!(hints(&mut scanner, "bash: ./my dir/t: Permission denied\n").ends_with("unsigned './my dir/t'\r\n"));
        let absolute = root.join("t");
        assert!(hints(&mut scanner, &format!("sh: {}: Permission denied\n", absolute.display())).contains("unsigned /"));
        for line in [
            "bash: ./text: Permission denied\n",
            "bash: ./missing: Permission denied\n",
            "bash: .: Permission denied\n",
            "cat: ./t: Permission denied\n",
            "/bin/ls: ./t: Operation not permitted\n",
            "bash: ./t: No such file or directory\n",
        ] {
            assert_eq!(hints(&mut scanner, line), "", "{line}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_line_can_come_in_parts() {
        let mut scanner = Scanner::new(PathBuf::from("/nonexistent"), false);
        assert_eq!(hints(&mut scanner, "[uep][bash] the file is NOT"), "");
        assert_eq!(hints(&mut scanner, " signed!! : /a.sh"), "");
        assert!(hints(&mut scanner, "\nmore").ends_with("unsigned bash /a.sh\n"));
        // A very long line keeps only its start and cannot use much memory.
        assert_eq!(hints(&mut scanner, &"x".repeat(100_000)), "");
        assert!(scanner.line.len() <= MAX_LINE);
    }
}
