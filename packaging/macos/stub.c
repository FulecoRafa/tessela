/* The executable of an app bundle built on tessela (and of Tessela.app
 * itself): finds Tessela.framework, checks its ABI version and hands it the
 * command line. In an app with Contents/Resources/project that is
 * `run <that project> <arguments>`; without one, the arguments as given, so
 * Tessela.app's executable is the `tessela` command.
 *
 * The framework is the first of: $TESSELA_FRAMEWORK, the app's own
 * Contents/Frameworks, /Applications/Tessela.app, ~/Applications/Tessela.app.
 * It is opened with dlopen rather than linked, so a missing one is an error
 * message here instead of a dyld crash report. */

#include <dlfcn.h>
#include <libgen.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define ABI_VERSION 1u
#define FRAMEWORK "Tessela.framework/Tessela"

typedef uint32_t (*abi_version_fn)(void);
typedef int (*main_fn)(int, const char *const *);

static void *open_framework(const char *contents) {
    char path[PATH_MAX];
    const char *env = getenv("TESSELA_FRAMEWORK");
    if (env && *env) {
        void *h = dlopen(env, RTLD_NOW | RTLD_LOCAL);
        if (!h) fprintf(stderr, "tessela: %s\n", dlerror());
        return h;
    }
    const char *home = getenv("HOME");
    const char *dirs[] = {contents, "/Applications/Tessela.app/Contents", NULL};
    for (int i = 0; dirs[i]; i++) {
        snprintf(path, sizeof path, "%s/Frameworks/" FRAMEWORK, dirs[i]);
        if (access(path, F_OK) == 0) {
            void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
            if (!h) fprintf(stderr, "tessela: %s\n", dlerror());
            return h;
        }
    }
    if (home) {
        snprintf(path, sizeof path, "%s/Applications/Tessela.app/Contents/Frameworks/" FRAMEWORK, home);
        if (access(path, F_OK) == 0) {
            void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
            if (!h) fprintf(stderr, "tessela: %s\n", dlerror());
            return h;
        }
    }
    fprintf(stderr, "tessela: Tessela.app not found: install it in /Applications "
                    "(or set TESSELA_FRAMEWORK to " FRAMEWORK ")\n");
    return NULL;
}

int main(int argc, char **argv) {
    char exe[PATH_MAX], real[PATH_MAX], contents[PATH_MAX], project[PATH_MAX];
    uint32_t size = sizeof exe;
    if (_NSGetExecutablePath(exe, &size) != 0 || !realpath(exe, real)) {
        fprintf(stderr, "tessela: cannot find this executable\n");
        return 1;
    }
    /* .../Contents/MacOS/<name> → .../Contents */
    snprintf(contents, sizeof contents, "%s", dirname(dirname(real)));

    void *fw = open_framework(contents);
    if (!fw) return 1;
    abi_version_fn abi_version = (abi_version_fn)dlsym(fw, "tessela_abi_version");
    main_fn tessela_main = (main_fn)dlsym(fw, "tessela_main");
    if (!abi_version || !tessela_main || abi_version() != ABI_VERSION) {
        fprintf(stderr, "tessela: this app needs Tessela.framework ABI %u, the installed one has %u; "
                        "update Tessela.app\n",
                ABI_VERSION, abi_version ? abi_version() : 0);
        return 1;
    }

    snprintf(project, sizeof project, "%s/Resources/project", contents);
    if (access(project, F_OK) != 0) return tessela_main(argc, (const char *const *)argv);

    const char **args = calloc((size_t)argc + 3, sizeof *args);
    if (!args) return 1;
    int n = 0;
    args[n++] = argv[0];
    args[n++] = "run";
    args[n++] = project;
    for (int i = 1; i < argc; i++) args[n++] = argv[i];
    return tessela_main(n, args);
}
