use log::warn;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The commands of a package. An app without root can read only `shared` of another package.
const BIN: &str = "shared/res/app/bin";

/// The commands of the sshd package and of the optional packages `<prefix>.sshd.tools.<name>`. The packages `sshd.user` and
/// `sshd.root` use the same tools.
pub struct ToolPackages {
    packages: PathBuf,
    package: String,
    prefix: String,
}

impl ToolPackages {
    pub fn new(packages: &Path, package: &str) -> ToolPackages {
        ToolPackages {
            packages: packages.to_path_buf(),
            package: package.to_string(),
            prefix: format!("{}.tools.", package.rsplit_once('.').map_or(package, |(base, _)| base)),
        }
    }

    /// Finds the command folders of sshd and of the installed packages, so a new package works in the next session.
    pub fn bin_folders(&self) -> Vec<PathBuf> {
        let entries = match fs::read_dir(&self.packages) {
            Ok(entries) => entries,
            Err(error) => {
                warn!("sshd: {}: {error}", self.packages.display());
                return Vec::new();
            }
        };
        let mut folders: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(|name| name == self.package || name.starts_with(&self.prefix)))
            .map(|entry| entry.path().join(BIN))
            .filter(|folder| folder.is_dir())
            .collect();
        folders.sort();
        for folder in &folders {
            // An owner app cannot change its package. unsigned also runs a file without the executable bit.
            if let Err(error) = make_executable(folder)
                && error.kind() != io::ErrorKind::PermissionDenied
            {
                warn!("sshd: {}: {error}", folder.display());
            }
        }
        folders
    }
}

/// The .NET host for a service without root. Its own process is the app launcher of the TV, which accepts no other library.
const CORERUN: &str = "/usr/share/dotnet.tizen/netcoreapp/corerun";

/// The shell command that starts a program in a new process of the loader of the package at `root`: the .NET host
/// that runs this process, or `CORERUN` without root, with `TizenForge.Loader.dll` and the app library `libunsigned.so`.
pub fn unsigned_launcher(root: &Path, data_dir: &Path, without_root: bool) -> Option<String> {
    let host = match std::env::current_exe() {
        _ if without_root => PathBuf::from(CORERUN),
        Ok(host) => host,
        Err(error) => {
            warn!("sshd: the .NET host is unknown: {error}; unsigned is not available");
            return None;
        }
    };
    let loader = root.join("bin/TizenForge.Loader.dll");
    let library = root.join("res/app/libunsigned.so");
    for file in [&host, &loader, &library] {
        if !file.is_file() {
            warn!("sshd: {} is missing; unsigned is not available", file.display());
            return None;
        }
    }
    let words = [
        quote(&host),
        quote(&loader),
        "--library".into(),
        quote(&library),
        "--base-dir".into(),
        quote(root),
        "--data-dir".into(),
        quote(data_dir),
        "--".into(),
    ];
    Some(words.join(" "))
}

/// The part of `unsigned` that finds a bash or sh script: `bash [option...] script`, a file with a `#!` line for bash or
/// sh, or a file without `#!` that is not an ELF program, which bash also runs as a script. It runs the script.
const SCRIPT: &str = r#"local o=() s= l i x; case $1 in bash | sh | */bash | */sh) set -- "${@:2}"; while [ $# -gt 0 ]; do case $1 in -c | -s | -i | --) break ;; -o | +o) o+=("$1" "$2"); set -- "${@:3}" ;; [-+]*) o+=("$1"); shift ;; *) [ -f "$1" ] && s=$1 && shift; break ;; esac; done; [ -n "$s" ] || set -- bash "${o[@]}" "$@" ;; *) s=$1; case $s in */*) ;; *) s=$(type -P -- "$s") ;; esac; l=; [ -f "$s" ] && read -r l <"$s"; case $l in '#!'*) read -r i x <<<"${l#??}"; case $i in */env) read -r i x <<<"$x" ;; esac; case ${i##*/} in bash | sh) o=($x); shift ;; *) s= ;; esac ;; '' | $'\x7f'ELF*) s= ;; *) shift ;; esac ;; esac; if [ -n "$s" ]; then command bash "${o[@]}" -c '. "$0" "$@"' "$s" "$@"; return; fi;"#;

/// The bash functions for the environment of a session: `unsigned`, and one function for each command of the tool
/// packages. Bash imports a variable `BASH_FUNC_<name>%%` as a function, also in a child shell.
pub fn shell_functions(launcher: &str, folders: &[PathBuf]) -> Vec<(String, String)> {
    // In a loader process, TIZENFORGE_UNSIGNED is set and the loader already runs every program. The loader sends
    // fd 2 to its log, and corerun of the TV writes debug messages to a terminal. Thus corerun gets /dev/null, and
    // libunsigned.so gets the stdout and the stderr of the shell as fd 8 and fd 9.
    // The bash of the TV refuses a script file that is not signed, also in the loader, but not a sourced file. Thus a
    // bash or sh script runs as `bash -c '. "$0" "$@"' script argument...`, which keeps stdin, $0 and the arguments.
    let unsigned = format!(
        "() {{ if [ $# -eq 0 ]; then echo 'usage: unsigned command [argument ...]' >&2; return 2; fi; {SCRIPT} \
         if [ -n \"$TIZENFORGE_UNSIGNED\" ]; then command \"$@\"; \
         else TIZENFORGE_UNSIGNED_STDIO=1 {launcher} \"$@\" 8>&1 9>&2 >/dev/null 2>&1; fi; }}"
    );
    let mut functions = vec![function_variable("unsigned", unsigned)];
    let mut names = Vec::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else { continue };
        let mut commands: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.is_file()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_function_name(name))
            .collect();
        commands.sort();
        for name in commands {
            // The first folder in PATH wins, as for the commands.
            if name != "unsigned" && !names.contains(&name) {
                functions.push(function_variable(&name, format!("() {{ unsigned {name} \"$@\"; }}")));
                names.push(name);
            }
        }
    }
    functions
}

fn function_variable(name: &str, body: String) -> (String, String) {
    (format!("BASH_FUNC_{name}%%"), body)
}

fn is_function_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

// The package format does not keep the executable bit.
fn make_executable(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        // The metadata of a folder entry does not follow symbolic links, so the mode of a link target does not change.
        let metadata = entry.metadata()?;
        if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0o111 {
            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tool_packages_with_commands_are_found() {
        let root = std::env::temp_dir().join(format!("sshd-test-tools-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for package in ["org.example.sshd.root", "org.example.sshd.tools.b", "org.example.sshd.tools.a", "org.example.other"] {
            let bin = root.join(package).join(BIN);
            fs::create_dir_all(&bin).unwrap();
            fs::write(bin.join("command"), "").unwrap();
            fs::set_permissions(bin.join("command"), fs::Permissions::from_mode(0o644)).unwrap();
        }
        fs::create_dir_all(root.join("org.example.sshd.tools.empty")).unwrap();

        let folders = ToolPackages::new(&root, "org.example.sshd.root").bin_folders();
        let [own, a, b] = [".root", ".tools.a", ".tools.b"].map(|name| root.join(format!("org.example.sshd{name}")).join(BIN));
        assert_eq!(folders, [&own, &a, &b].map(PathBuf::from));
        assert_eq!(ToolPackages::new(&root, "org.example.sshd.user").bin_folders(), [a, b]);
        let mode = |package: &str| fs::metadata(root.join(package).join(BIN).join("command")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("org.example.sshd.tools.a"), 0o755);
        assert_eq!(mode("org.example.other"), 0o644);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn each_tool_command_gets_a_function_that_calls_unsigned() {
        let root = std::env::temp_dir().join(format!("sshd-test-functions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (first, second) = (root.join("a"), root.join("b"));
        for (folder, names) in [(&first, ["python3", "unsigned"]), (&second, ["python3", "strace"])] {
            fs::create_dir_all(folder).unwrap();
            for name in names {
                fs::write(folder.join(name), "").unwrap();
            }
        }
        fs::create_dir_all(first.join("lib")).unwrap();
        fs::write(first.join("bad name"), "").unwrap();

        let functions = shell_functions("'/host' --", &[first, second]);
        let names: Vec<&str> = functions.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["BASH_FUNC_unsigned%%", "BASH_FUNC_python3%%", "BASH_FUNC_strace%%"]);
        assert!(functions[0].1.contains("else TIZENFORGE_UNSIGNED_STDIO=1 '/host' -- \"$@\" 8>&1 9>&2 >/dev/null 2>&1; fi"));
        assert_eq!(functions[1].1, "() { unsigned python3 \"$@\"; }");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn bash_runs_a_tool_through_the_launcher() {
        let root = std::env::temp_dir().join(format!("sshd-test-bash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("python3"), "").unwrap();
        let run = |inside: bool, script: &str| {
            let mut command = std::process::Command::new("bash");
            command.arg("-c").arg(script).env_remove("TIZENFORGE_UNSIGNED");
            command.envs(shell_functions("sh -c 'echo launched \"$@\" >&8' launcher", std::slice::from_ref(&root)));
            if inside {
                command.env("TIZENFORGE_UNSIGNED", "1");
            }
            let output = command.output().unwrap();
            (output.status.code(), String::from_utf8(output.stdout).unwrap())
        };
        assert_eq!(run(false, "python3 -V 'a b'"), (Some(0), "launched python3 -V a b\n".into()));
        assert_eq!(run(false, "bash -c 'unsigned ./x'"), (Some(0), "launched ./x\n".into()));
        assert_eq!(run(true, "unsigned echo direct"), (Some(0), "direct\n".into()));
        assert_eq!(run(false, "unsigned").0, Some(2));
        let script = root.join("s.sh");
        fs::write(&script, "#!/usr/bin/env bash -e\necho \"script $0 $# $1\"; false; echo no\n").unwrap();
        let path = script.display();
        for call in [
            format!("unsigned {path} 'a b' c"),
            format!("unsigned bash -e {path} 'a b' c"),
            format!("unsigned sh -o errexit {path} 'a b' c"),
        ] {
            assert_eq!(run(false, &call), (Some(1), format!("script {path} 2 a b\n")), "{call}");
        }
        let plain = root.join("plain");
        fs::write(&plain, "echo plain $1\n").unwrap();
        assert_eq!(run(false, &format!("unsigned {} a", plain.display())), (Some(0), "plain a\n".into()));
        fs::write(&plain, b"\x7fELF\x01").unwrap();
        assert_eq!(run(false, &format!("unsigned {}", plain.display())).1, format!("launched {}\n", plain.display()));
        assert_eq!(run(false, "unsigned bash -c 'echo $0' x"), (Some(0), "launched bash -c echo $0 x\n".into()));
        assert_eq!(run(false, &format!("unsigned bash {path}x; unsigned bash -s")).1, format!("launched bash {path}x\nlaunched bash -s\n"));
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg("unsigned x")
            .env_remove("TIZENFORGE_UNSIGNED")
            .envs(shell_functions("sh -c 'echo $TIZENFORGE_UNSIGNED_STDIO >&8; echo error >&9; echo hidden' launcher", &[]))
            .output()
            .unwrap();
        assert_eq!((output.stdout.as_slice(), output.stderr.as_slice()), (&b"1\n"[..], &b"error\n"[..]));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_quoted_path_keeps_its_single_quotes() {
        assert_eq!(quote(Path::new("/a'b")), "'/a'\\''b'");
    }
}
