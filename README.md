<img src="icon.svg" alt="" width="96" height="96">

# TizenForge SSH

Open a shell on your Samsung TV or copy files over SFTP. The TV shows which computers have access. You can disconnect one computer or turn SSH off with the remote.

![The SSH screen shows an example login command and three computers. The laptop is connected. Add a computer appears below the list.](docs/app.jpg)

*The screen shows example data.*

## Install

**Every SSH session of this package has root access.** The [package without root](#install-without-root) is an alternative. The service opens port 22 on your network. Only enable it on a network you trust. Samsung Home stays in place.

Use a Linux PC with the [TizenForge CLI](https://github.com/TizenForge/tizenforge#getting-started). Test root first. If the root check fails, stop before installation.

```sh
tizenforge check --root
tizenforge install ssh
```

On a new install, the CLI asks once. **y** permits root and enables autostart. **n** cancels the installation. Without a terminal, the CLI prints the alternatives and stops. A package installed without autostart does not give you a running SSH service.

The current setup flow does not copy your SSH keys automatically. Use **Add a computer** on the TV. If you also want Python and strace, the [full setup](https://github.com/TizenForge/tizenforge/blob/main/docs/setup.md) offers both.

## Install without root

A second package, `io.github.tizenforge.sshd.user`, needs only Developer Mode. It listens on port 2222, and its shells run as the user `owner`. It has a full terminal, SFTP, `unsigned`, `timeout` and the optional packages `python3` and `strace`. Build it and install it from your PC:

```sh
nix build .#user
tizenforge install result/io.github.tizenforge.sshd.user.tpk
```

1. Open the app `SSH without root` on the TV. It starts the service.
2. Select `Add a computer`. The TV shows a code.
3. Run `ssh -p 2222 owner@<TV address>` on your PC and enter the code.

The package has these limits:

- The TV does not start the service at boot. Open the app again after a restart of the TV.
- A session has the rights of a TV app. It cannot read the private files of other apps or change the system.
- The home folder is `/home/owner/apps_rw/io.github.tizenforge.sshd.user/data/home`. The removal of the package deletes it.
- `strace -p` cannot trace other apps or the services of the TV.
- `tizenforge ssh` connects to port 22, so use `ssh -p 2222`.

You can install both packages. Each one has its own keys and its own list of computers. To remove this package, run `tizenforge uninstall io.github.tizenforge.sshd.user`.

## Remove SSH

Switch SSH off to close port 22 and keep the saved computers. To delete the service and its list of computers, run this command from the PC. Removal needs no root.

```sh
tizenforge uninstall ssh
```

## The app on the TV

The app `SSH` shows the command for your computer and the list of the computers that can connect. Each computer has its name and the day of its last connection.

To pair a computer, follow these steps.

1. Select `Add a computer`. The TV shows a code with six digits.
2. Run `tizenforge ssh` on your PC and enter the code.
3. Type a name for the computer. The TV saves the key of the computer, and the shell opens.

![The TV shows a six-digit code to enter on the computer.](docs/code.jpg)

The next connection needs no code. The computer must have an SSH key, and `ssh-keygen` makes one. `ssh` can offer more than one key, and the TV saves the first one. It shows the fingerprint of this key before it asks for the name.

The code works one time and for five minutes, and only while the app shows it. After three wrong answers, the TV shows a different code. After nine wrong answers, it shows no more codes until you ask for a new one.

Press OK on a computer to end its connections with `Disconnect`, or to delete its key with `Remove`. `Remove` also ends its connections.

The switch at the top closes port 22 and ends all connections. The TV keeps the keys, and SSH stays off after a restart of the TV until you select `Turn on`.

## Tools

### python3

`python3` is CPython 3.14 with its standard library, without `tkinter`, `idlelib`, `turtle` and the tests.

```sh
ssh root@<TV address> python3 - < script.py
ssh root@<TV address> python3 /opt/usr/home/owner/script.py
```

The TV refuses to start an unsigned script through its `#!` line. Give the script to `python3`, or use `unsigned ./script.py`. For the same reason, use `python3 -m pip` or `unsigned pip`, and not `pip`.

An update of the package can remove the modules that `pip` installs into it. A virtual environment in the data folder of sshd keeps them:

```sh
python3 -m venv /home/owner/apps_rw/io.github.tizenforge.sshd/data/venv
unsigned /home/owner/apps_rw/io.github.tizenforge.sshd/data/venv/bin/python -m pip install <module>
```

`pip` can install pure Python wheels, and wheels for 32-bit ARM with the soft-float ABI. The TV has no C compiler to build other modules.

### strace

`strace <command>` traces a program in the loader, with the system calls of the loader. `strace -p <process ID>` traces a running program, also a native one. The loader checks all open descriptors at each start of a program, so a direct trace takes some seconds.

### unsigned

`unsigned <command>` starts the .NET host of sshd with the loader, and the loader runs the command. The start takes about 0.3 seconds. In an `unsigned` process, `unsigned <command>` runs the command directly. The command can be a program in `PATH` or a path. `unsigned` is a bash function, so a program other than bash cannot call it.

A native program cannot start an unsigned program. Thus put `unsigned` before the whole command when a program such as `nohup`, `env`, `nice`, `xargs` or `find -exec` starts your program:

```sh
unsigned nohup python3 server.py &
unsigned find . -name '*.py' -exec python3 {} \;
```

In the loader, a script starts through its `#!` line, so `unsigned ./script.py` works. Bash refuses to run an unsigned script file, but not a sourced file. Thus `unsigned ./script.sh`, `unsigned bash ./script.sh` and a script without a `#!` line run as `bash -c '. "$0" "$@"' ./script.sh`, and the loader gives a `sh` or `bash` script to bash in the same way. A program with static TLS does not load in the loader.

### timeout

`timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARGUMENT ...]` stops the command after the duration, and then gives exit status 124. With `-k`, it sends `SIGKILL` after the second duration and gives 137. `timeout` runs in the loader, but it starts a signed command natively. Like the `timeout` of GNU, it cannot run a bash function, so use `timeout 5 bash -c 'python3 script.py'` for a tool command.

## How it works

[How TizenForge SSH works](docs/design.md) describes the SSH server, the root context of the service and the tool packages. It also describes how to add a tool package.

## Build

Use the CLI installer to start the service at boot. The TV installer alone ignores the startup flags. The two tools are optional.

```sh
nix build
tizenforge install --root --autostart result/io.github.tizenforge.sshd.tpk
nix build .#python3
tizenforge install result/io.github.tizenforge.sshd.tools.python3.tpk
nix build .#strace
tizenforge install result/io.github.tizenforge.sshd.tools.strace.tpk
```

`nix build` makes the package. To build a change with cargo and start it on the TV, run `tizenforge run --root . --dev`. This uses the `loader` and `platform` folders beside this one. A site with its own package IDs uses `sshd.lib.package { prefix = "org.example"; }`, with `root = false` for the package without root, and `sshd.lib.tools { prefix = "org.example"; }` in its flake.

> Most of the code and the documentation in this repository were written with AI tools.

## License

Copyright (C) 2026 TizenForge contributors.

This program is released under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only).

TizenForge is an independent project. Samsung, Google and The Linux Foundation do not make, approve or support it. Samsung is a trademark of Samsung Electronics Co., Ltd. Tizen is a trademark of The Linux Foundation. Android and Google Play are trademarks of Google LLC. Other names are trademarks of their owners.
