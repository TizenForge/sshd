# Tools

These commands work in each SSH session. `unsigned` and `timeout` are part of both SSH packages. `python3` and `strace` are optional packages. The [README](../README.md#tools) shows how to install them.

## python3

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

## strace

`strace <command>` traces a program in the loader, with the system calls of the loader. `strace -p <process ID>` traces a running program, also a native one. The loader checks all open descriptors at each start of a program, so a direct trace takes some seconds.

## unsigned

`unsigned <command>` starts the .NET host of sshd with the loader, and the loader runs the command. The start takes about 0.3 seconds. In an `unsigned` process, `unsigned <command>` runs the command directly. The command can be a program in `PATH` or a path. `unsigned` is a bash function, so a program other than bash cannot call it.

A native program cannot start an unsigned program. Thus put `unsigned` before the whole command when a program such as `nohup`, `env`, `nice`, `xargs` or `find -exec` starts your program:

```sh
unsigned nohup python3 server.py &
unsigned find . -name '*.py' -exec python3 {} \;
```

In the loader, a script starts through its `#!` line, so `unsigned ./script.py` works. Bash refuses to run an unsigned script file, but not a sourced file. Thus `unsigned ./script.sh`, `unsigned bash ./script.sh` and a script without a `#!` line run as `bash -c '. "$0" "$@"' ./script.sh`, and the loader gives a `sh` or `bash` script to bash in the same way. A program with static TLS does not load in the loader.

## timeout

`timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARGUMENT ...]` stops the command after the duration, and then gives exit status 124. With `-k`, it sends `SIGKILL` after the second duration and gives 137. `timeout` runs in the loader, but it starts a signed command natively. Like the `timeout` of GNU, it cannot run a bash function, so use `timeout 5 bash -c 'python3 script.py'` for a tool command.
