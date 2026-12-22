// The app library of the unsigned command. TizenForge.Loader.dll starts it in a new process with the loader, and it
// runs the command in a child process. The loader runs every ELF program of that process tree in-process, so the
// command and the programs it starts can be unsigned.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

struct host {
    uint32_t abi;
    int argc;
    char *const *argv;
    const char *data_dir;
    const char *app_dir;
    const char *package;
};

void tizenforge_set_load_all(int enable);

static volatile pid_t child;

static void forward(int signal_number) {
    if (child > 0) {
        kill(child, signal_number);
    }
}

static void set_handler(int signal_number, void (*handler)(int)) {
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = handler;
    sigemptyset(&action.sa_mask);
    sigaction(signal_number, &action, NULL);
}

// The loader removes the signal handlers of .NET at the exec, but not its ignored signals and its signal mask.
static void reset_signals(void) {
    set_handler(SIGPIPE, SIG_DFL);
    sigset_t none;
    sigemptyset(&none);
    sigprocmask(SIG_SETMASK, &none, NULL);
}

// corerun puts constant strings into environ, and bash 3.2 writes into each environment string at its start.
static char **writable_environment(void) {
    size_t count = 0;
    while (environ[count] != NULL) {
        count++;
    }
    char **copy = calloc(count + 1, sizeof *copy);
    if (copy == NULL) {
        return NULL;
    }
    for (size_t index = 0; index < count; index++) {
        copy[index] = strdup(environ[index]);
        if (copy[index] == NULL) {
            return NULL;
        }
    }
    return copy;
}

// The loader sends fd 2 to its log file, and corerun of the TV writes debug messages to a terminal on fd 1. Thus the
// unsigned function gives corerun /dev/null, sets TIZENFORGE_UNSIGNED_STDIO and gives the stdout and the stderr of
// the shell as fd 8 and fd 9. The command gets them back as fd 1 and fd 2.
static void restore_stdio(void) {
    if (getenv("TIZENFORGE_UNSIGNED_STDIO") == NULL) {
        return;
    }
    unsetenv("TIZENFORGE_UNSIGNED_STDIO");
    for (int target = 1; target <= 2; target++) {
        int source = target + 7;
        if (dup2(source, target) == target) {
            close(source);
        }
    }
}

int tizenforge_app_main(const struct host *host) {
    restore_stdio();
    if (host->argc < 2) {
        fprintf(stderr, "usage: unsigned command [argument ...]\n");
        return 2;
    }
    char *const *args = &host->argv[1];
    tizenforge_set_load_all(1);
    pid_t pid = fork();
    if (pid < 0) {
        perror("unsigned: fork");
        return 126;
    }
    if (pid == 0) {
        reset_signals();
        setenv("TIZENFORGE_UNSIGNED", "1", 1);
        char **environment = writable_environment();
        if (environment != NULL) {
            execvpe(args[0], args, environment);
        }
        int error = errno;
        fprintf(stderr, "unsigned: %s: %s\n", args[0], strerror(error));
        _exit(error == ENOENT || error == ENOTDIR ? 127 : 126);
    }
    child = pid;
    // The terminal sends these signals to the command too, so this process waits for the command, as a shell does.
    set_handler(SIGINT, SIG_IGN);
    set_handler(SIGQUIT, SIG_IGN);
    set_handler(SIGTERM, forward);
    set_handler(SIGHUP, forward);
    int status;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) {
            perror("unsigned: waitpid");
            return 126;
        }
    }
    if (WIFSIGNALED(status)) {
        return 128 + WTERMSIG(status);
    }
    return WEXITSTATUS(status);
}
