#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <unistd.h>

static void check(int ok, const char *name) {
    if (!ok) {
        fprintf(stderr, "%s (errno=%d)\n", name, errno);
        exit(1);
    }
}

static int unix_connect(const char *path) {
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    check(strlen(path) < sizeof address.sun_path, "socket path");
    strcpy(address.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    check(fd >= 0, "Unix socket creation");
    if (connect(fd, (struct sockaddr *)&address, sizeof address) < 0) {
        int failure = errno;
        close(fd);
        errno = failure;
        return -1;
    }
    return fd;
}

int main(int argc, char **argv) {
    if (argc == 2 && (strcmp(argv[1], "wait") == 0 || strcmp(argv[1], "--version") == 0)) {
        check(write(STDOUT_FILENO, "ready", 5) == 5, "cancellation marker");
        pause();
        return 1;
    }
    check(argc == 7, "outside file, outside socket, host pid, high fd, source and broker");
    check(open(argv[1], O_RDONLY | O_CLOEXEC) == -1 && errno == ENOENT, "outside read");
    check(unix_connect(argv[2]) == -1 && errno == ENOENT, "outside IPC");
    check(kill(atoi(argv[3]), 0) == -1 && errno == ESRCH, "outside PID");
    check(open("/proc/self/mountinfo", O_RDONLY | O_CLOEXEC) == -1 && errno == ENOENT, "/proc");
    check(getenv("RUNTAP_WITNESS_ENV") == NULL, "inherited env");
    check(access("/bin/sh", F_OK) == -1 && errno == ENOENT, "shell");
    check(fork() == -1 && errno == EPERM, "fork");
#if defined(__x86_64__)
    long child = syscall(SYS_fork);
    if (child == 0) _exit(1);
    check(child == -1 && errno == EPERM, "AMD64 fork syscall");
    child = syscall(SYS_vfork);
    if (child == 0) _exit(1);
    check(child == -1 && errno == EPERM, "AMD64 vfork syscall");
#endif
    check(unshare(CLONE_NEWUSER) == -1 && errno == EPERM, "nested user namespace");
    check(socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0) == -1 && errno == EPERM, "IPv4");
    check(socket(AF_INET6, SOCK_STREAM | SOCK_CLOEXEC, 0) == -1 && errno == EPERM, "IPv6");
    for (int fd = 3; fd < 128; fd++)
        check(fcntl(fd, F_GETFD) == -1 && errno == EBADF, "inherited fd");

    check(fcntl(atoi(argv[4]), F_GETFD) == -1 && errno == EBADF, "high inherited fd");
    int source = open(argv[5], O_RDONLY | O_CLOEXEC);
    check(source >= 0, "approved source read");
    close(source);
    check(open(argv[5], O_WRONLY | O_CLOEXEC) == -1 && errno == EROFS, "source write");
    const char message[] = "runtap-linux-witness";
    check(write(STDOUT_FILENO, message, sizeof message) == sizeof message, "stdout pipe");

    if (strcmp(argv[6], "-") != 0) {
        int broker = unix_connect(argv[6]);
        check(broker >= 0, "approved broker socket");
        check(unlink(argv[6]) == -1 && errno == EROFS, "broker socket is read-only");
        check(write(broker, message, sizeof message) == sizeof message, "broker request");
        close(broker);
    }
    return 0;
}
