#include <errno.h>
#include <libproc.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/event.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static int same_process(pid_t pid, uint64_t start) {
    struct rusage_info_v0 info;
    return proc_pid_rusage(pid, RUSAGE_INFO_V0, (rusage_info_t *)&info) == 0
        && info.ri_proc_start_abstime == start;
}

static int watch_exit(pid_t pid) {
    int queue = kqueue();
    if (queue < 0) return -1;
    struct kevent event;
    EV_SET(&event, pid, EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT, 0, NULL);
    if (kevent(queue, &event, 1, NULL, 0, NULL) < 0) {
        close(queue);
        return -1;
    }
    return queue;
}

static void terminate_process(pid_t pid, uint64_t start) {
    if (!same_process(pid, start)) return;
    int queue = watch_exit(pid);
    if (same_process(pid, start) && kill(pid, SIGTERM) == 0) {
        // Wait for kernel notification instead of waking up every 25 ms.
        struct pollfd descriptor = {.fd = queue, .events = POLLIN};
        if (queue >= 0 && poll(&descriptor, 1, 1000) > 0 && (descriptor.revents & POLLIN)) {
            close(queue);
            return;
        }
        if (queue < 0) {
            struct timespec grace = {.tv_sec = 1};
            nanosleep(&grace, NULL);
        }
        if (same_process(pid, start)) kill(pid, SIGKILL);
    }
    if (queue >= 0) close(queue);
}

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
        queue = watch_exit(parent);
        if (queue < 0) return 2;
    }
    if (write(STDOUT_FILENO, "R", 1) != 1) return 2;
    close(STDOUT_FILENO);
    char command;
    ssize_t count;
    do { count = read(STDIN_FILENO, &command, 1); } while (count < 0 && errno == EINTR);
    if (argc == 4) {
        struct stat current;
        if (lstat(argv[3], &current) == 0 && current.st_dev == entry.st_dev && current.st_ino == entry.st_ino) {
            (void)unlink(argv[3]);
        }
        if (count != 1 || command != 'S') {
            // EOF can occur in the middle of the parent's fd teardown. NOTE_EXIT
            // is the barrier for already established forwarding streams.
            int result;
            do { result = kevent(queue, NULL, 0, &event, 1, NULL); } while (result < 0 && errno == EINTR);
        }
        close(queue);
    }
    terminate_process(pid, start);
    return 0;
}
