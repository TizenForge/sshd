# How TizenForge SSH works

This page describes the server, the app on the TV, the two packages and the tool packages. The [README](../README.md) describes the installation and the use, and [Tools](tools.md) describes the commands of a session.

## Server

The SSH server runs in the process of the service app, with the crates `russh` and `russh-sftp`. It generates the host key `ssh_host_ed25519_key` in the data folder at the first start. The login name is the user of the process, `root` or `owner` on the TV, and the shell comes from `/etc/passwd`. The environment variable `SSHD_PORT` changes the port.

The server supports pseudo-terminals, window size changes and SFTP, but no port forwarding. Relative SFTP paths start at the home folder. The SFTP extensions are `posix-rename`, `hardlink`, `fsync`, `limits`, `expand-path`, `statvfs` and `fstatvfs`. `scp -O` uses `/usr/bin/scp` of the TV.

## The app and the service

Each package has a service app, `<package>.service`, and an owner app with the screen, `<package>.ui`. Only the service listens, changes the keys and ends connections. The two apps exchange small files in the data folder. A new file always replaces the old one, and only the owner app and root can read it.

| File | Writer | Content |
| --- | --- | --- |
| `authorized_keys` | service, `tizenforge setup`, user | the keys, with the name of the device as the comment |
| `ssh.request` | app | one request with a number: `on`, `off`, `disconnect`, `remove`, `pair`, `stop-pairing` or `check` |
| `ssh.status` | service | the number of the last request, the switch, the address, the devices and the code |
| `ssh.conf` | service | `on` or `off`; without this file, SSH is on |
| `ssh.last` | service | the time of the last connection of each key, exact to one hour |

The service looks for a new request each 250 ms and writes the status only after a change. It ignores a request from before its start. The app writes its request again when a new service reports its start, and after each 5 s without an answer. While the app is in front and no code is on the screen, it sends `check` 5 s after the last answer. After 2 s without an answer, the app shows `Starting SSH` in the place of the devices. After 20 s, it shows `SSH does not start`. The app starts the service again each 5 s until it answers.

## The code for a new device

The server offers only public key login. While the app shows a code, a client with an unknown key can also use `keyboard-interactive` for its two questions, the code and the name. The server remembers the first key that the client offers and adds it to `authorized_keys` after the two answers. The client sends no signature for this key: a device that offers a key of another device gives access to that other device, but only with the code from the TV.

A code is random, works one time and ends after five minutes. The app repeats its request each 2 s while the code is on the screen, and the service deletes the code 7 s after the last request. An attacker in the network has nine attempts for one opening of the screen: three codes with three answers each, for one million possible codes. No password login exists at other times.

`preview/run <out folder> [scene name...]` renders the scenes of `preview/scenes.txt` on the desktop, with a small service in the place of the real one.

## The two packages

`package { root = true; }` in `flake.nix` makes `<prefix>.sshd.root`, and without the argument it makes `<prefix>.sshd.user`. Both have the same two libraries. The ID selects the variant at run time (`without_root` in `tizenforge-ssh-core`), so the code has no build option for it. The packages share no files, so a device in the list of one package has no access to the other one.

`sshd.root` requests the `root` context in its manifest. The .NET host of loader gets root through `libtfroot.so` and starts the app library in a new process. If this fails, the app does not listen on port 22. `sshd.user` does not request root. It keeps the `owner` context and listens on port 2222.

The shell of a session starts with a real `execve`, so it and the programs of the TV run natively, with a new process image. A shell in the loader would share the state of the sshd process: for example, `app_launcher` waited for ever on an `eventfd` of GLib that the session had closed.

## The package without root

A probe app measured the `owner` context on the S90C with Tizen 7.0 on 2026-12-22. The process has uid 5001, no capabilities and the Smack label `User::Pkg::<package>`.

| Operation | Result |
| --- | --- |
| `execve` of `/bin/bash`, `/bin/ls` and `corerun`, which have the Smack label `_` | works |
| `/dev/ptmx` and a shell with job control on `/dev/pts/<n>` | works |
| listen on port 2222, with the privilege `internet` | works |
| listen on port 22 | `Permission denied` |
| read `res/app` of another package | `Permission denied` |
| write into its own `res/app` or into `/home/owner` | `Permission denied` |

Thus the shells are native, as with root.

The TV installer turns off autostart, and only root can turn it on. The screen therefore starts the service with the privilege `appmanager.launch`, and starts it again each 5 s while it does not answer. Startup of TizenForge System also starts it, because the manifest has the `on-boot` key.

The home folder of the sessions is `home` in the data folder of the package, because an app cannot write into `/home/owner`.

The process of an owner app is the app launcher of the TV, which cannot start another library. Thus `unsigned` uses a `tfdotnet` host that the owner context can start. It tries `/run/tizenforge-root-view/tfdotnet` of the root supervisor first, then `bin/tfdotnet` of the package, directly and through `/lib/ld-linux.so.3` or `/lib/ld-linux-armhf.so.3`, and `/usr/share/dotnet.tizen/netcoreapp/corerun` last. The package file can lose its executable bit at install, so the probe also accepts it through the dynamic loader when the file is readable. A `tfdotnet` host must print its usage and exit with 2 without arguments to pass the probe, so a host that UEP refuses is skipped.

## Privileges

`sshd.user` requests all 75 public privileges for native apps (`nix/public-privileges.nix`). The server itself needs only `internet`, `network.get` and `appmanager.launch`. The others are for development. The programs of a session have the uid, the groups and the Smack label of the package, and the TV checks these for each protected API. Thus a developer can try a public API from the shell and does not have to build and install a package with the correct privilege first.

The list is the `core` privileges with the level `public` in `/usr/share/privilege-manager/.privilege.db` of the TV. The TV refuses to install a package with a public certificate that requests a partner or platform privilege, for example `systemsettings.admin`.

A probe package with this list and a public certificate installed on the S90C with Tizen 7.0 on 2026-12-23. `cynara_check` in its process allowed 71 of the 75 privileges. It denied these four:

- `http://tizen.org/privilege/systemsettings` has no entry in the table `PRIVILEGE_MAPPING` of the database.
- `contentanalysis`, `microphone` and `voicecontrol` of `http://developer.samsung.com/privilege/` have entries only from API version 5 or 5.5, and the manifest has API version 4.

They stay in the list, because they do not stop the installation and another firmware can grant them.

`sshd.root` requests only `appmanager.launch`. Its service and its sessions run as root with the label `User` and the groups that loader sets, so the privileges of the manifest have no effect on them. The screen is an owner app and starts the service. Without `appmanager.launch`, a launch of another app in the same package gives -13 (measured with a second probe).

## The unsigned command

`unsigned` is a bash function in the environment of each session (`BASH_FUNC_unsigned%%`). It starts the .NET host of the sshd process with `TizenForge.Loader.dll` of the package and the app library `libunsigned.so` (`csrc/unsigned.c`). That library calls `tizenforge_set_load_all`, so the loader runs every ELF program of its process tree in-process. Then it starts the command in a child process, waits for it and gives its exit status. See `docs/uep.md` in the `loader` repository for the reason why the kernel accepts the unsigned code.

The child process gets a copy of the environment, because `corerun` puts constant strings into it, and bash 3.2 writes into each environment string. It also gets the variable `TIZENFORGE_UNSIGNED`, so that `unsigned` in the loader runs the command directly.

The loader sends fd 2 to its log file `host.log` in `data/unsigned`, and `corerun` of the TV writes debug messages to a terminal on fd 1. Thus the function gives the host `/dev/null` for both, and gives the stdout and the stderr of the shell as fd 8 and fd 9. `libunsigned.so` puts them back as fd 1 and fd 2 before it starts the command.

With load-all, the exec functions of the loader also search `PATH` and start the interpreter of a script, because the kernel would start both natively. That lets a signed program such as `nohup` or `/usr/bin/env` start an unsigned program in the tree.

`timeout` (`csrc/timeout.c`) is a command of the sshd package, so it runs through `unsigned`. It starts its command with the real `execve` system call, without `TIZENFORGE_UNSIGNED`, so a signed command runs natively. If the kernel refuses an unsigned file, it runs the file in the loader.

## The hint for a refused program

The kernel refuses an unsigned program with exit status 126, and bash writes `/bin/bash: ./x: Operation not permitted` or `bash: ./x: Permission denied`. The bash of the TV refuses an unsigned script with exit status 1 and the message `[uep][bash] the file is NOT signed!! : ./x.sh`. A copied program, a script and a `pip` of a virtual environment thus fail, and the error does not tell why.

sshd reads the stderr of a command, or the output of a terminal, line by line (`crates/tizenforge-sshd/src/hint.rs`). After one of these two messages it writes one line, for example `tizenforge: the TV runs only signed programs. Try: unsigned bash ./x.sh`. The exit status does not change. The message of the TV comes for each refusal, so the hint also comes for a program in a pipeline, in an `&&` list or in a script. A shell trap cannot do this, because bash runs no `ERR` trap for a command before `|`, `&&` or `||`.

- The UEP message gives the path of the script, and the hint is `unsigned bash <path>`.
- These messages also come for a file without the executable bit. Thus sshd gives the hint only if the path is a regular file with an executable bit. A relative path is relative to `/proc/<pid>/cwd` of the shell of the session. After a `cd` in a subshell, sshd does not find the file and gives no hint.
- A direct repeat of the same refusal, for example in a loop, gives no second hint. After a different line, the next refusal gives the hint again. sshd reads at most 4096 bytes of a line.

A program that sends its stderr to a file or to `/dev/null` gives no hint, because sshd does not see the message.

## Tool packages

A tool package has the ID `<prefix>.sshd.tools.<name>`, and its commands are in `shared/res/app/bin`, because an app without root can read only `shared` of another package. At the start of each session, sshd finds these packages next to its own package and adds their `bin` folders and its own to `PATH`, before the folders of the TV. Each command of these folders also gets a bash function that calls `unsigned`, so the command works without the prefix. A new package works in the next session. Install only tool packages that you trust, because the sessions of `sshd.root` run as root.

To add a tool, add an entry to `tools` in `flake.nix`. The program must be a position-independent executable without static TLS. Each package also has a hidden service app that does nothing (`csrc/tool.c`), because `tizenforge` and the TV installer need an app in a package.

Python comes from [python-build-standalone](https://github.com/astral-sh/python-build-standalone). Its `python3` program uses static TLS, so `csrc/python.c` replaces it and loads `libpython3.14.so.1.0`. The strace build has a patch for the loader, because the loader sends no kernel exec event.

A package does not keep the executable bit of its files. With root, sshd sets it again at the start of a session. Without root nothing can set it, so `python.c`, `timeout.c` and the strace patch find a command in `PATH` without this bit. A new tool that searches `PATH` itself needs the same change.
