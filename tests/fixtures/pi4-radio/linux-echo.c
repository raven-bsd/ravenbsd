/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Runs only in the isolated Linux peer guest. */
#include <arpa/inet.h>
#include <errno.h>
#include <linux/genetlink.h>
#include <linux/mptcp.h>
#include <linux/rtnetlink.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

/* Linux 5.19 userspace path manager UAPI, also on older build hosts. */
#ifndef MPTCP_SUBFLOW_ADDRS
#define MPTCP_PM_ATTR_TOKEN 4
#define MPTCP_PM_ATTR_ADDR_REMOTE 6
#define MPTCP_PM_CMD_SUBFLOW_CREATE 10
#define MPTCP_SUBFLOW_ADDRS 3
struct mptcp_subflow_data {
    uint32_t size_subflow_data, num_subflows, size_kernel, size_user;
} __attribute__((aligned(8)));
struct mptcp_subflow_addrs {
    union { struct sockaddr_in sin_local; struct sockaddr_storage ss_local; };
    union { struct sockaddr_in sin_remote; struct sockaddr_storage ss_remote; };
};
#endif

struct request {
    struct nlmsghdr nl;
    struct genlmsghdr gen;
    unsigned char body[256];
};

static struct rtattr *attr(struct request *req, int type, const void *value, size_t n) {
    size_t off = NLMSG_ALIGN(req->nl.nlmsg_len);
    if (off + RTA_SPACE(n) > sizeof(*req)) exit(2);
    struct rtattr *a = (void *)((char *)req + off);
    a->rta_type = type;
    a->rta_len = RTA_LENGTH(n);
    if (n) memcpy(RTA_DATA(a), value, n);
    req->nl.nlmsg_len = off + RTA_SPACE(n);
    return a;
}

static void endpoint(struct request *req, int type, const char *ip, unsigned short port) {
    struct rtattr *nest = attr(req, type | NLA_F_NESTED, NULL, 0);
    unsigned short family = AF_INET;
    unsigned char id = 1;
    in_addr_t addr = inet_addr(ip);
    attr(req, MPTCP_PM_ADDR_ATTR_FAMILY, &family, sizeof(family));
    attr(req, MPTCP_PM_ADDR_ATTR_ID, &id, sizeof(id));
    attr(req, MPTCP_PM_ADDR_ATTR_ADDR4, &addr, sizeof(addr));
    if (port) attr(req, MPTCP_PM_ADDR_ATTR_PORT, &port, sizeof(port));
    nest->rta_len = (char *)req + req->nl.nlmsg_len - (char *)nest;
}

/* Ask Linux to initiate the additional subflow on this existing socket.
 * The two addresses are known to the fixture; no ADD_ADDR is assumed. */
static void join_path(unsigned token) {
    int nl = socket(AF_NETLINK, SOCK_RAW, NETLINK_GENERIC);
    check(nl, "generic netlink");
    struct request query = {
        .nl = {.nlmsg_type = GENL_ID_CTRL, .nlmsg_len = NLMSG_LENGTH(GENL_HDRLEN),
               .nlmsg_flags = NLM_F_REQUEST},
        .gen = {.cmd = CTRL_CMD_GETFAMILY, .version = 1}
    };
    attr(&query, CTRL_ATTR_FAMILY_NAME, MPTCP_PM_NAME, sizeof(MPTCP_PM_NAME));
    check(send(nl, &query, query.nl.nlmsg_len, 0), "resolve PM");
    unsigned char reply[8192] __attribute__((aligned(8)));
    int n = recv(nl, reply, sizeof(reply), 0);
    check(n, "PM family");
    struct nlmsghdr *msg = (void *)reply;
    if (!NLMSG_OK(msg, n) || msg->nlmsg_type != GENL_ID_CTRL) exit(3);
    int left = NLMSG_PAYLOAD(msg, GENL_HDRLEN);
    unsigned short family = 0;
    for (struct rtattr *a = (void *)(reply + NLMSG_LENGTH(GENL_HDRLEN));
         RTA_OK(a, left); a = RTA_NEXT(a, left))
        if (a->rta_type == CTRL_ATTR_FAMILY_ID && RTA_PAYLOAD(a) == sizeof(family))
            memcpy(&family, RTA_DATA(a), sizeof(family));
    if (!family) exit(4);
    struct request req = {
        .nl = {.nlmsg_type = family, .nlmsg_len = NLMSG_LENGTH(GENL_HDRLEN),
               .nlmsg_flags = NLM_F_REQUEST | NLM_F_ACK},
        .gen = {.cmd = MPTCP_PM_CMD_SUBFLOW_CREATE, .version = MPTCP_PM_VER}
    };
    attr(&req, MPTCP_PM_ATTR_TOKEN, &token, sizeof(token));
    endpoint(&req, MPTCP_PM_ATTR_ADDR, "10.0.3.2", 0);
    endpoint(&req, MPTCP_PM_ATTR_ADDR_REMOTE, "10.0.3.15", 8443);
    check(send(nl, &req, req.nl.nlmsg_len, 0), "create subflow");
    n = recv(nl, reply, sizeof(reply), 0);
    check(n, "subflow ACK");
    if (!NLMSG_OK(msg, n) || msg->nlmsg_type != NLMSG_ERROR ||
        msg->nlmsg_len < NLMSG_LENGTH(sizeof(struct nlmsgerr))) exit(5);
    errno = -((struct nlmsgerr *)NLMSG_DATA(msg))->error;
    if (errno) check(-1, "subflow creation");
    close(nl);
}

static void transfer(int fd, void *data, size_t n, int send_data) {
    for (size_t off = 0; off < n;) {
        char *p = (char *)data + off;
        int count = send_data ? write(fd, p, n-off) : read(fd, p, n-off);
        check(count, send_data ? "passive write" : "passive read");
        if (!count) exit(6);
        off += count;
    }
}

static unsigned negotiated(int fd, unsigned count) {
    struct mptcp_info info = {0};
    socklen_t len = sizeof(info);
    check(getsockopt(fd, SOL_MPTCP, MPTCP_INFO, &info, &len), "passive MPTCP_INFO");
    if ((info.mptcpi_flags & MPTCP_INFO_FLAG_FALLBACK) ||
        !(info.mptcpi_flags & MPTCP_INFO_FLAG_REMOTE_KEY_RECEIVED)) exit(7);
    /* Linux 5.19's userspace PM leaves mptcpi_subflows at zero.
     * Enumerate the live sockets and match both ends of each path. */
    struct {
        struct mptcp_subflow_data header;
        struct mptcp_subflow_addrs flows[2];
    } paths = {.header = {.size_subflow_data = sizeof(paths.header),
                          .size_user = sizeof(paths.flows[0])}};
    len = sizeof(paths);
    check(getsockopt(fd, SOL_MPTCP, MPTCP_SUBFLOW_ADDRS, &paths, &len), "MPTCP_SUBFLOW_ADDRS");
    if (paths.header.num_subflows != count || len < sizeof(paths.header) + count * sizeof(paths.flows[0]))
        exit(12);
    unsigned seen = 0;
    for (unsigned i = 0; i < count; i++) {
        struct sockaddr_in local = paths.flows[i].sin_local;
        struct sockaddr_in remote = paths.flows[i].sin_remote;
        if (local.sin_family != AF_INET || remote.sin_family != AF_INET ||
            !local.sin_port || remote.sin_port != htons(8443)) exit(13);
        if (local.sin_addr.s_addr == inet_addr("10.0.2.2") &&
            remote.sin_addr.s_addr == inet_addr("10.0.2.15")) seen |= 1;
        if (local.sin_addr.s_addr == inet_addr("10.0.3.2") &&
            remote.sin_addr.s_addr == inet_addr("10.0.3.15")) seen |= 2;
    }
    if (seen != (1u << count) - 1) exit(14);
    return info.mptcpi_token;
}

static int initiate(void) {
    struct sockaddr_in dst = {.sin_family = AF_INET, .sin_port = htons(8443),
                              .sin_addr.s_addr = inet_addr("10.0.2.15")};
    puts("linux-peer: ready");
    alarm(95);
    int fd;
    for (;;) {
        fd = socket(AF_INET, SOCK_STREAM, IPPROTO_MPTCP);
        check(fd, "MPTCP socket");
        if (!connect(fd, (struct sockaddr *)&dst, sizeof(dst))) break;
        if (errno != EHOSTUNREACH && errno != ECONNREFUSED && errno != ETIMEDOUT)
            check(-1, "passive connect");
        close(fd);
        usleep(100000);
    }
    /* Wait for RavenBSD to adopt the connection before requesting MP_JOIN. */
    char start;
    transfer(fd, &start, 1, 0);
    if (start != 'J') return 8;
    unsigned token = negotiated(fd, 1);
    join_path(token);
    puts("linux-peer: requested MP_JOIN over wlan");
    unsigned char data[4096];
    for (int block = 0; block < 48; block++) {
        transfer(fd, data, sizeof(data), 0);
        for (int j = 0; j < sizeof(data); j++)
            if (data[j] != (unsigned char)(block * 37 + j * 7 + j / 127)) return 9;
        if (negotiated(fd, 2) != token) return 10;
        transfer(fd, data, sizeof(data), 1);
        if (block % 4 == 3) printf("linux-peer: paths=2 verified stage %d\n", block / 4);
    }
    puts("linux-peer: passive 3 cycles 196608 bytes verified");
    transfer(fd, "done", 4, 1);
    if (read(fd, &start, 1) > 0) return 11;
    close(fd);
    return 0;
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    if (argc == 2 && !strcmp(argv[1], "passive")) return initiate();
    int listeners[] = {listener(IPPROTO_TCP, 80), listener(IPPROTO_MPTCP, 443)};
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
            transfer(fd, data, n, 1);
        }
        close(fd);
    }
    return 0;
}
