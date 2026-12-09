// Observe successful system calls in the same guard implementation used by the app.
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/event.h>
#include <unistd.h>

static pid_t target;

static void record(const char *event) {
    const char *path = getenv("HARBOR_GUARD_TRACE");
    if (!path) return;
    int saved_errno = errno;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW, 0600);
    if (fd >= 0) {
        dprintf(fd, "%d %s\n", target, event);
        close(fd);
    }
    errno = saved_errno;
}

static int observed_unlink(const char *path) {
    int result = unlink(path);
    if (result == 0) record("entry-unlinked");
    return result;
}

static int observed_kevent(int q, const struct kevent *changes, int nchanges,
                           struct kevent *events, int nevents, const struct timespec *timeout) {
    int result = kevent(q, changes, nchanges, events, nevents, timeout);
    if (result == 1 && events && events[0].filter == EVFILT_PROC && (events[0].fflags & NOTE_EXIT))
        record("manager-exited");
    return result;
}

static int observed_kill(pid_t pid, int signal) {
    int result = kill(pid, signal);
    if (result == 0 && pid == target && signal == SIGTERM) record("sent-term");
    return result;
}

#define unlink(path) observed_unlink(path)
#define kevent(...) observed_kevent(__VA_ARGS__)
#define kill(pid, sig) observed_kill(pid, sig)
#define main harbor_guard_main
#include "../native/core-guard.c"
#undef main

int main(int argc, char **argv) {
    if (argc > 1) target = (pid_t)strtol(argv[1], NULL, 10);
    return harbor_guard_main(argc, argv);
}
