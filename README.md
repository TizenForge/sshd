<img src="icon.svg" alt="" width="96" height="96">

# TizenForge SSH

> Most of the code and the documentation in this repository were written with AI tools.

An autostart SSH service for Samsung Tizen TVs with root. After the installation, `ssh root@<TV address>` opens a root shell on the TV.

You get:

- a shell and commands with public key login on port 22
- an app on the TV that adds and removes computers and switches SSH on and off
- SFTP for `sftp` and `scp`, with `df` in `sftp` for the free space
- `python3`, with `pip` and `venv` (optional package)
- `strace` (optional package)
- `unsigned`, which runs your own unsigned programs in the loader
- `timeout`, as in GNU coreutils, which the TV does not have

The shell and the programs of the TV run natively. The TV refuses an unsigned program with "Operation not permitted". `unsigned <command>` runs such a program in a new loader process, and all the programs that it starts also run in the loader. `python3` and `strace` use `unsigned` automatically.

When the TV refuses a program in an SSH session, sshd adds one hint after the message of the TV, for example `tizenforge: the TV runs only signed programs. Try: unsigned bash ./script.sh`. This also works in a pipeline and in an `&&` list. The hint does not change the exit status.

## Install

`tizenforge setup --with sshd,python3,strace` installs the packages and copies your public keys from `~/.ssh`. Then `tizenforge ssh` opens a shell on the TV. The [setup guide](https://tizenforge.github.io/setup.html) shows the steps.

To build and install the packages yourself, use these commands. The two other packages are optional:

```sh
nix build
tizenforge install --root --autostart result/io.github.tizenforge.sshd.tpk
nix build .#python3
tizenforge install result/io.github.tizenforge.sshd.tools.python3.tpk
nix build .#strace
tizenforge install result/io.github.tizenforge.sshd.tools.strace.tpk
```

Do not use another installer. The TV installer `vd_appinstall` ignores the `on-boot` and `auto-restart` flags, so the service does not start at boot or after its process ends. `tizenforge install --root --autostart` sets the flags, creates the data folder and starts the service.

Then [add your computer](#the-app-on-the-tv) with the app on the TV. You can also write your public keys to `authorized_keys` in the data folder, and connect:

```sh
cp ~/.ssh/id_ed25519.pub authorized_keys
tizenforge push --root authorized_keys /home/owner/apps_rw/io.github.tizenforge.sshd/data
tizenforge exec --root 'chown owner:users /home/owner/apps_rw/io.github.tizenforge.sshd/data/authorized_keys && chmod 600 /home/owner/apps_rw/io.github.tizenforge.sshd/data/authorized_keys'
ssh root@<TV address>
```

The service reads `authorized_keys` for each login attempt. Without this file, it accepts no key.

## The app on the TV

![The app SSH. On the left is the command that you type on your computer. On the right are three example computers and the button to add a computer](docs/app.jpg)

The app `SSH` shows the command for your computer and the list of the computers that can connect. Each computer has its name and the day of its last connection.

To add a computer:

1. Select `Add a computer`. The TV shows a code with six digits.
2. Run `ssh root@<TV address>` on the computer, and type the code.
3. Type a name for the computer. The TV saves the key of the computer, and the shell opens.

![A code with six large digits on the TV, and the command that asks for this code](docs/code.jpg)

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

`nix build` makes the package. To build a change with cargo and start it on the TV, run `tizenforge run --root . --dev`. This uses the `loader` and `platform` folders beside this one. A site with its own package IDs uses `sshd.lib.package { prefix = "org.example"; }` and `sshd.lib.tools { prefix = "org.example"; }` in its flake.

## License

Copyright (C) 2026 TizenForge contributors.

This program is released under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only).

TizenForge is an independent project. Samsung, Google and The Linux Foundation do not make, approve or support it. Samsung is a trademark of Samsung Electronics Co., Ltd. Tizen is a trademark of The Linux Foundation. Android and Google Play are trademarks of Google LLC. Other names are trademarks of their owners.
