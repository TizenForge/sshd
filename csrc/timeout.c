// Runs a command with a time limit, like the timeout program of GNU coreutils. The TV firmware has no timeout.
// Usage: timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARGUMENT ...]
// It runs through unsigned, but it starts a signed command natively, so the command behaves as in the shell.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile pid_t child = 0;

static const struct {
    const char *name;
    int number;
} signals[] = {
    {"HUP", SIGHUP}, {"INT", SIGINT}, {"QUIT", SIGQUIT}, {"KILL", SIGKILL}, {"USR1", SIGUSR1},
    {"USR2", SIGUSR2}, {"ALRM", SIGALRM}, {"TERM", SIGTERM}, {"CONT", SIGCONT}, {"STOP", SIGSTOP},
};

static void usage(void) {
    fprintf(stderr, "usage: timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARGUMENT ...]\n");
    exit(125);
}

static int parse_signal(const char *text) {
    char *end;
    long number = strtol(text, &end, 10);
    if (*text != '\0' && *end == '\0' && number > 0 && number < NSIG) {
        return (int)number;
    }
    if (strncmp(text, "SIG", 3) == 0) {
        text += 3;
    }
    for (size_t i = 0; i < sizeof signals / sizeof signals[0]; i++) {
        if (strcasecmp(text, signals[i].name) == 0) {
            return signals[i].number;
        }
    }
    fprintf(stderr, "timeout: %s: unknown signal\n", text);
    exit(125);
}

// Returns the duration in nanoseconds. A duration has an optional suffix s, m, h or d.
static long long parse_duration(const char *text) {
    char *end;
    errno = 0;
    double value = strtod(text, &end);
    double unit = 1;
    if (*end == 'm') {
        unit = 60;
    } else if (*end == 'h') {
        unit = 3600;
    } else if (*end == 'd') {
        unit = 86400;
    } else if (*end != 's' && *end != '\0') {
        end = NULL;
    }
    if (end == NULL || end == text || (*end != '\0' && end[1] != '\0') || errno != 0 || value < 0 || value * unit > 9e9) {
        fprintf(stderr, "timeout: %s: invalid duration\n", text);
        exit(125);
    }
    return (long long)(value * unit * 1e9);
}

static long long now(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (long long)time.tv_sec * 1000000000LL + time.tv_nsec;
}

static void forward(int number) {
    if (child > 0) {
        kill(child, number);
    }
}

// Waits for the child until the deadline. A deadline of 0 waits without a limit.
// Returns 1 and sets the status when the child ended.
static int wait_until(long long deadline, int *status) {
    for (;;) {
        pid_t ended = waitpid(child, status, WNOHANG);
        if (ended == child) {
            return 1;
        }
        if (ended < 0 && errno != EINTR) {
            perror("timeout: waitpid");
            exit(125);
        }
        if (deadline != 0 && now() >= deadline) {
            return 0;
        }
        struct timespec pause = {0, 10000000};
        nanosleep(&pause, NULL);
    }
}

// The real execve system call, which the loader does not replace. The kernel refuses an unsigned file with EPERM
// or EACCES, and then the exec function of the loader runs the file in-process. A native command is not in the
// loader, so it must not get the variable that tells the unsigned function that it is in the loader.
static void run(const char *path, char *const argv[]) {
    char *inside = getenv("TIZENFORGE_UNSIGNED");
    unsetenv("TIZENFORGE_UNSIGNED");
    syscall(SYS_execve, path, argv, environ);
    int error = errno;
    if (inside != NULL) {
        setenv("TIZENFORGE_UNSIGNED", "1", 1);
    }
    errno = error;
    if (errno == EPERM || errno == EACCES) {
        execv(path, argv);
    }
}

static void run_command(char *const command[]) {
    if (strchr(command[0], '/') != NULL) {
        run(command[0], command);
        return;
    }
    const char *path = getenv("PATH");
    if (path == NULL) {
        path = "/usr/local/bin:/usr/bin:/bin";
    }
    for (;;) {
        const char *colon = strchrnul(path, ':');
        int length = (int)(colon - path);
        char *candidate;
        if (asprintf(&candidate, "%.*s%s%s", length, path, length == 0 ? "" : "/", command[0]) < 0) {
            return;
        }
        // A package does not keep the executable bit of its commands, and only root can set it again.
        if (access(candidate, F_OK) == 0) {
            run(candidate, command);
            return;
        }
        free(candidate);
        if (*colon == '\0') {
            errno = ENOENT;
            return;
        }
        path = colon + 1;
    }
}

static int exit_status(int status) {
    if (WIFEXITED(status)) {
        return WEXITSTATUS(status);
    }
    return 128 + WTERMSIG(status);
}

int main(int argc, char *argv[]) {
    int number = SIGTERM;
    long long kill_after = -1;
    int option;
    while ((option = getopt(argc, argv, "+s:k:")) != -1) {
        if (option == 's') {
            number = parse_signal(optarg);
        } else if (option == 'k') {
            kill_after = parse_duration(optarg);
        } else {
            usage();
        }
    }
    if (argc - optind < 2) {
        usage();
    }
    long long duration = parse_duration(argv[optind]);
    char **command = &argv[optind + 1];

    child = fork();
    if (child < 0) {
        perror("timeout: fork");
        return 125;
    }
    if (child == 0) {
        run_command(command);
        int error = errno;
        fprintf(stderr, "timeout: %s: %s\n", command[0], strerror(error));
        _exit(error == ENOENT || error == ENOTDIR ? 127 : 126);
    }
    struct sigaction action = {0};
    action.sa_handler = forward;
    sigaction(SIGINT, &action, NULL);
    sigaction(SIGTERM, &action, NULL);
    sigaction(SIGHUP, &action, NULL);
    sigaction(SIGQUIT, &action, NULL);

    int status;
    if (wait_until(duration == 0 ? 0 : now() + duration, &status)) {
        return exit_status(status);
    }
    kill(child, number);
    if (number != SIGCONT) {
        kill(child, SIGCONT);
    }
    if (kill_after >= 0 && !wait_until(now() + kill_after, &status)) {
        kill(child, SIGKILL);
        wait_until(0, &status);
        return 137;
    }
    wait_until(0, &status);
    return 124;
}
