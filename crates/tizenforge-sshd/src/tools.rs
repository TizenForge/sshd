use log::warn;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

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
/// The package host in the read-only view of the root supervisor.
const VIEW_HOST: &str = "/run/tizenforge-root-view/tfdotnet";
/// The package host in the app package.
const PACKAGE_HOST: &str = "bin/tfdotnet";
const DYNAMIC_LOADERS: [&str; 2] = ["/lib/ld-linux.so.3", "/lib/ld-linux-armhf.so.3"];

/// The executable and the files that run before the loader arguments.
struct HostCommand {
    executable: PathBuf,
    prefix: Vec<PathBuf>,
}

/// The shell command that starts a program in a new process of the loader of the package at `root`.
///
/// A root service uses the .NET host of its own process. Without root, the package host in the read-only view or in the
/// package starts the loader when the kernel accepts it; `CORERUN` is the fallback. The command uses
/// `TizenForge.Loader.dll` and the app library `libunsigned.so`.
pub fn unsigned_launcher(root: &Path, data_dir: &Path, without_root: bool) -> Option<String> {
    let loader = root.join("bin/TizenForge.Loader.dll");
    let library = root.join("res/app/libunsigned.so");
    for file in [&loader, &library] {
        if !file.is_file() {
            warn!("sshd: {} is missing; unsigned is not available", file.display());
            return None;
        }
    }
    let host = if without_root {
        match select_unsigned_host(root) {
            Some(host) => host,
            None => {
                warn!("sshd: no .NET host for unsigned; unsigned is not available");
                return None;
            }
        }
    } else {
        match std::env::current_exe() {
            Ok(host) => HostCommand { executable: host, prefix: Vec::new() },
            Err(error) => {
                warn!("sshd: the .NET host is unknown: {error}; unsigned is not available");
                return None;
            }
        }
    };
    if !host.executable.is_file() {
        warn!("sshd: {} is missing; unsigned is not available", host.executable.display());
        return None;
    }
    let mut words = vec![quote(&host.executable)];
    words.extend(host.prefix.iter().map(|path| quote(path)));
    words.extend([
        quote(&loader),
        "--library".into(),
        quote(&library),
        "--base-dir".into(),
        quote(root),
        "--data-dir".into(),
        quote(data_dir),
        "--".into(),
    ]);
    Some(words.join(" "))
}

/// Finds a host that the owner context can start. The view host and the package host must pass the no-argument probe.
/// A host that the kernel refuses directly gets one more probe through the dynamic loader.
fn select_unsigned_host(root: &Path) -> Option<HostCommand> {
    let dynamic_loader = DYNAMIC_LOADERS.iter().map(PathBuf::from).find(|path| is_executable(path));
    for candidate in [PathBuf::from(VIEW_HOST), root.join(PACKAGE_HOST)] {
        if starts_without_arguments(&candidate) {
            return Some(HostCommand { executable: candidate, prefix: Vec::new() });
        }
        if let Some(loader) = &dynamic_loader
            && candidate.is_file()
            && starts_with_arguments(loader, &[&candidate])
        {
            return Some(HostCommand { executable: loader.clone(), prefix: vec![candidate] });
        }
    }
    let corerun = PathBuf::from(CORERUN);
    corerun.is_file().then_some(HostCommand { executable: corerun, prefix: Vec::new() })
}

/// Tells whether the kernel accepts `host`. The host prints its usage and exits with 2 when it starts without arguments.
fn starts_without_arguments(host: &Path) -> bool {
    starts_with_arguments(host, &[])
}

fn starts_with_arguments(executable: &Path, arguments: &[&Path]) -> bool {
    is_executable(executable)
        && std::process::Command::new(executable)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.code() == Some(2))
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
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

    #[test]
    fn the_host_probe_accepts_only_the_usage_exit_code() {
        let root = std::env::temp_dir().join(format!("sshd-test-probe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let script = |name: &str, body: &str| {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        assert!(starts_without_arguments(&script("usage", "exit 2")));
        assert!(!starts_without_arguments(&script("ok", "exit 0")));
        let missing = script("plain", "exit 2");
        fs::set_permissions(&missing, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!starts_without_arguments(&missing));
        assert!(!starts_without_arguments(&root.join("absent")));
        let check = script("check", "[ \"$1\" = \"/x\" ] && exit 2; exit 0");
        assert!(starts_with_arguments(&check, &[Path::new("/x")]));
        assert!(!starts_with_arguments(&check, &[Path::new("/y")]));
        assert!(!starts_with_arguments(&missing, &[]));
        let target = script("target", "exit 2");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let loader = script("loader", "[ -f \"$1\" ] && exit 2; exit 0");
        assert!(!starts_without_arguments(&target));
        assert!(starts_with_arguments(&loader, &[&target]));
        fs::remove_dir_all(&root).unwrap();
    }
}
