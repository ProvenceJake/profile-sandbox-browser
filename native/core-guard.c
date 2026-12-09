#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/event.h>
#include <sys/stat.h>
#include <unistd.h>

static int same_process(pid_t pid, uint64_t start) {
    struct rusage_info_v0 info;
    return proc_pid_rusage(pid, RUSAGE_INFO_V0, (rusage_info_t *)&info) == 0
        && info.ri_proc_start_abstime == start;
}

#ifdef HARBOR_TEST_AUDIT
static void trace(pid_t pid, const char *event) {
    const char *path = getenv("HARBOR_GUARD_TRACE");
    if (!path) return;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW, 0600);
    if (fd >= 0) {
        dprintf(fd, "%d %s\n", pid, event);
        close(fd);
    }
}
#else
#define trace(pid, event) ((void)0)
#endif

int main(int argc, char **argv) {
    if (argc != 3 && argc != 4) return 2;
    pid_t pid = (pid_t)strtol(argv[1], NULL, 10);
    uint64_t start = strtoull(argv[2], NULL, 10);
    if (pid <= 1 || !start || !same_process(pid, start)) return 2;
    int queue = -1;
    struct stat entry;
    struct kevent event;
    if (argc == 4) {
        pid_t parent = getppid();
        if (parent <= 1 || lstat(argv[3], &entry) || !S_ISSOCK(entry.st_mode)) return 2;
        queue = kqueue();
        EV_SET(&event, parent, EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT, 0, NULL);
        if (queue < 0 || kevent(queue, &event, 1, NULL, 0, NULL) < 0) return 2;
    }
    if (write(STDOUT_FILENO, "R", 1) != 1) return 2;
    close(STDOUT_FILENO);
    char command;
    ssize_t count;
    do { count = read(STDIN_FILENO, &command, 1); } while (count < 0 && errno == EINTR);
    if (argc == 4) {
        struct stat current;
        if (lstat(argv[3], &current) == 0 && current.st_dev == entry.st_dev && current.st_ino == entry.st_ino) {
            if (unlink(argv[3]) == 0) trace(pid, "entry-unlinked");
        }
        if (count != 1 || command != 'S') {
            // EOF can occur in the middle of the parent's fd teardown. NOTE_EXIT
            // is the barrier for already established forwarding streams.
            int result;
            do { result = kevent(queue, NULL, 0, &event, 1, NULL); } while (result < 0 && errno == EINTR);
            if (result == 1 && (event.fflags & NOTE_EXIT)) trace(pid, "manager-exited");
        }
        close(queue);
    }
    if (!same_process(pid, start)) return 0;
    if (kill(pid, SIGTERM) == 0) trace(pid, "sent-term");
    for (int i = 0; i < 40; ++i) {
        usleep(25000);
        if (!same_process(pid, start)) return 0;
    }
    if (same_process(pid, start)) kill(pid, SIGKILL);
    return 0;
}
