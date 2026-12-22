/* SPDX-License-Identifier: BSD-3-Clause */
/* Runs only in the isolated Linux peer guest. */
#include <arpa/inet.h>
#include <linux/mptcp.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef SOL_MPTCP
#define SOL_MPTCP 284
#endif
#ifndef MPTCP_INFO
#define MPTCP_INFO 1
#endif

static void check(int result, const char *what) {
    if (result < 0) {
        perror(what);
        exit(1);
    }
}

static int listener(int protocol, int port) {
    int fd = socket(AF_INET, SOCK_STREAM, protocol);
    check(fd, "socket");
    struct sockaddr_in local = {.sin_family = AF_INET, .sin_port = htons(port)};
    check(bind(fd, (struct sockaddr *)&local, sizeof(local)), "bind");
    check(listen(fd, 4), "listen");
    return fd;
}

int main(void) {
    int listeners[] = {listener(IPPROTO_TCP, 80), listener(IPPROTO_MPTCP, 443)};
    setbuf(stdout, NULL);
    puts("linux-peer: ready");
    for (int i = 0; i < 2; i++) {
        int fd = accept(listeners[i], NULL, NULL);
        check(fd, "accept");
        char data[4096];
        for (;;) {
            int n = read(fd, data, sizeof(data));
            check(n, "read");
            if (!n) break;
            if (i) {
                struct mptcp_info info = {0};
                socklen_t len = sizeof(info);
                check(getsockopt(fd, SOL_MPTCP, MPTCP_INFO, &info, &len), "MPTCP_INFO");
                if (info.mptcpi_flags & MPTCP_INFO_FLAG_FALLBACK) return 2;
                printf("linux-peer: extra=%u flags=%u ", info.mptcpi_subflows, info.mptcpi_flags);
            }
            if (n <= 16) printf("echo %.*s\n", n, data);
            else printf("echo bytes=%d\n", n);
            for (int off = 0; off < n;) {
                int sent = write(fd, data + off, n - off);
                check(sent, "write");
                off += sent;
            }
        }
        close(fd);
    }
    return 0;
}
