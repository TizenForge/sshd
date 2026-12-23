<img src="icon.svg" alt="" width="96" height="96">

# TizenForge SSH

Open a shell on your Samsung TV or copy files over SFTP. The TV shows which devices have access. You can disconnect one device or turn SSH off with the remote.

![The screen of SSH (User) has the button Pair a device above the login command. On the right is a list of three paired devices. The laptop is connected.](docs/app.jpg)

*The screen shows example data.*

## Two packages

Most people need only one of the two packages.

| | `SSH (User)` | `SSH (Root)` |
| --- | --- | --- |
| Command on your PC | `ssh -p 2222 owner@<TV address>` | `ssh root@<TV address>` |
| Rights of a session | a TV app, no root | full control of the TV |
| Needs root on the TV | no | yes |
| Package | `io.github.tizenforge.sshd.user` | `io.github.tizenforge.sshd.root` |

You can install both. Each one has its own keys and its own list of devices. Both have a full terminal, SFTP, `unsigned` and `timeout`, and they share the optional packages `python3` and `strace`.

The service opens its port on your network. Only turn it on in a network that you trust. Samsung Home stays in place.

## Install

Use a Linux PC with the [TizenForge CLI](https://github.com/TizenForge/tizenforge#getting-started) and Developer Mode on the TV.

`SSH (User)` needs no root:

```sh
nix build .#user
tizenforge install --no-autostart result/io.github.tizenforge.sshd.user.tpk
```

`SSH (Root)` needs root. Test it first. If the root check fails, stop before the installation.

```sh
tizenforge check --root
nix build .#root
tizenforge install --root --autostart result/io.github.tizenforge.sshd.root.tpk
```

Then open the app on the TV and [pair your PC](#the-app-on-the-tv). The app also starts the service when it does not run.

The TV starts the service at boot in one of these cases:

- The installation used `--root --autostart`. Only root can turn on the autostart of the TV.
- [Startup](https://github.com/TizenForge/system/blob/main/docs/startup.md) of TizenForge System is the Home app of the TV.

In all other cases, open the app after a restart of the TV.

`SSH (User)` requests all public privileges of Tizen because this is useful for development. A session has the privileges of the package, so you can try the public APIs of the TV from the shell without a new package for each test. This also gives each paired device access to personal data and to the microphone through these APIs. [Privileges](docs/design.md#privileges) describes the exact list.

A session of `SSH (User)` has these limits:

- It cannot read the private files of other apps or change the system.
- Its home folder is `/home/owner/apps_rw/io.github.tizenforge.sshd.user/data/home`. The removal of the package deletes it.
- `strace -p` cannot trace other apps or the services of the TV.

`SSH (User)` is not a protection against a device in its list. A program on the TV can get root in the same way as `SSH (Root)`, so only pair devices that you trust.

### Update from version 0.1.0

Version 0.1.0 is the package `io.github.tizenforge.sshd`, with root on port 22. It is not updated, and it uses the same port as `SSH (Root)`. Remove it with `tizenforge uninstall io.github.tizenforge.sshd`, install one of the new packages, and pair your devices again. Also install `python3` and `strace` again.

## Remove SSH

Turn SSH off in the app to close its port and keep the paired devices. To delete the service and its list of devices, run one of these commands from the PC. The removal needs no root.

```sh
tizenforge uninstall io.github.tizenforge.sshd.user
tizenforge uninstall io.github.tizenforge.sshd.root
```

## The app on the TV

The app shows the command for your PC and the list of the paired devices. Each device has its name and the day of its last connection.

To pair a device, follow these steps.

1. Select `Pair a device`. The TV shows a code with six digits.
2. Run the command from the screen on your PC and enter the code.
3. Type a name for the device. The TV saves the key of the device, and the shell opens.

![The TV shows a six-digit code to enter on the device.](docs/code.jpg)

A new device cannot connect before you select `Pair a device`. `ssh` then prints what to do on the TV.

The next connection needs no code. The device must have an SSH key, and `ssh-keygen` makes one. `ssh` can offer more than one key, and the TV saves the first one. It shows the fingerprint of this key before it asks for the name.

The code works one time and for five minutes, and only while the app shows it. After three wrong answers, the TV shows a different code. After nine wrong answers, it shows no more codes until you ask for a new one.

Press OK on a device to end its connections with `Disconnect`, or to delete its key with `Remove`. `Remove` also ends its connections.

The switch at the top closes the port and ends all connections. The TV keeps the keys, and SSH stays off after a restart of the TV until you select `Turn on`.

## Tools

### python3

`python3` is CPython 3.14 with its standard library, without `tkinter`, `idlelib`, `turtle` and the tests.

```sh
ssh -p 2222 owner@<TV address> python3 - < script.py
scp -P 2222 script.py owner@<TV address>:
ssh -p 2222 owner@<TV address> python3 script.py
```

The TV refuses to start an unsigned script through its `#!` line. Give the script to `python3`, or use `unsigned ./script.py`. For the same reason, use `python3 -m pip` or `unsigned pip`, and not `pip`.

An update of the package can remove the modules that `pip` installs into it. A virtual environment in the home folder keeps them:

```sh
python3 -m venv ~/venv
unsigned ~/venv/bin/python -m pip install <module>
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

[How TizenForge SSH works](docs/design.md) describes the SSH server, the two packages and the tool packages. It also describes how to add a tool package.

## Build

Install the two tools only if you need them.

```sh
nix build .#python3
tizenforge install result/io.github.tizenforge.sshd.tools.python3.tpk
nix build .#strace
tizenforge install result/io.github.tizenforge.sshd.tools.strace.tpk
```

`nix build` makes `SSH (User)`, and `nix build .#root` makes `SSH (Root)`. To build a change with cargo and start it on the TV, run `tizenforge run --root . --dev`. This uses the `loader` and `platform` folders beside this one. A site with its own package IDs uses `sshd.lib.package { prefix = "org.example"; }`, with `root = true` for `SSH (Root)`, and `sshd.lib.tools { prefix = "org.example"; }` in its flake.

> Most of the code and the documentation in this repository were written with AI tools.

## License

Copyright (C) 2026 TizenForge contributors.

This program is released under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only).

TizenForge is an independent project. Samsung, Google and The Linux Foundation do not make, approve or support it. Samsung is a trademark of Samsung Electronics Co., Ltd. Tizen is a trademark of The Linux Foundation. Android and Google Play are trademarks of Google LLC. Other names are trademarks of their owners.
