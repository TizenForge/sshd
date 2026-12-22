// Starts CPython from the shared libpython. The stock python3 program uses static TLS, which the loader rejects.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int (*python_main)(int argc, char **argv);

// The loader binds this symbol. It is weak because no library provides it at link time.
__attribute__((weak)) void tizenforge_add_search_dir(const char *dir);

int main(int argc, char **argv) {
    Dl_info info;
    char path[PATH_MAX];
    if (!dladdr((void *)main, &info) || !realpath(info.dli_fname, path)) {
        fprintf(stderr, "python3: cannot find the folder of the program\n");
        return 127;
    }
    // CPython finds a bare name only if the file has the executable bit, which a package does not keep.
    char program[PATH_MAX];
    if (argc > 0 && !strchr(argv[0], '/')) {
        strcpy(program, path);
        argv[0] = program;
    }
    // The path is <prefix>/bin/<program>.
    for (int i = 0; i < 2; i++) {
        char *slash = strrchr(path, '/');
        if (slash) {
            *slash = 0;
        }
    }
    if (strlen(path) + sizeof("/lib") > sizeof(path)) {
        fprintf(stderr, "python3: the path of the program is too long\n");
        return 127;
    }
    strcat(path, "/lib");
    // The loader does not read DT_RUNPATH. The curses modules also need a library from this folder.
    if (!tizenforge_add_search_dir) {
        fprintf(stderr, "python3: this program runs only in the TizenForge loader\n");
        return 127;
    }
    tizenforge_add_search_dir(path);
    // The extension modules do not list libpython in DT_NEEDED, so its symbols must be global.
    void *library = dlopen(PYTHON_LIBRARY, RTLD_NOW | RTLD_GLOBAL);
    python_main run = library ? (python_main)dlsym(library, "Py_BytesMain") : NULL;
    if (!run) {
        fprintf(stderr, "python3: %s\n", dlerror());
        return 127;
    }
    return run(argc, argv);
}
