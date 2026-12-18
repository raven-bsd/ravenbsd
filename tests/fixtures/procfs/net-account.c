/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */

#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int counters(unsigned long long rx, unsigned long long tx)
{
    FILE *io = fopen("/proc/self/io", "r");
    if (!io)
        return -1;

    char line[128];
    unsigned long long actual_rx = 0, actual_tx = 0;
    int found_rx = 0, found_tx = 0;
    while (fgets(line, sizeof(line), io)) {
        found_rx |= sscanf(line, "net_rx_bytes: %llu", &actual_rx) == 1;
        found_tx |= sscanf(line, "net_tx_bytes: %llu", &actual_tx) == 1;
    }
    fclose(io);
    if (!found_rx || !found_tx || actual_rx != rx || actual_tx != tx) {
        fprintf(stderr, "procfs-net: pid %d RX/TX %llu/%llu, expected %llu/%llu\n",
                (int)getpid(), actual_rx, actual_tx, rx, tx);
        return -1;
    }
    return 0;
}

int main(void)
{
    const char payload[] = "payload";
    struct sockaddr_in local = {
        .sin_family = AF_INET,
        .sin_port = htons(28735),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
    };
    struct sockaddr_in source = local;
    source.sin_port = htons(28736);
    int receiver = socket(AF_INET, SOCK_DGRAM, 0);
    int sender = socket(AF_INET, SOCK_DGRAM, 0);
    if (receiver < 0 || sender < 0 ||
        bind(receiver, (struct sockaddr *)&local, sizeof(local)) < 0 ||
        bind(sender, (struct sockaddr *)&source, sizeof(source)) < 0) {
        perror("procfs-net: setup");
        return 1;
    }

    /* The parent owns both descriptors before fork; only the child sends. */
    pid_t child = fork();
    if (child < 0) {
        perror("procfs-net: fork");
        return 1;
    }
    if (child == 0) {
        /* An unconnected datagram socket cannot send without a destination. */
        if (send(sender, payload, sizeof(payload), 0) >= 0 ||
            sendto(sender, payload, sizeof(payload), 0, (struct sockaddr *)&local,
                   sizeof(local)) != sizeof(payload)) {
            perror("procfs-net: send");
            _exit(1);
        }
        _exit(counters(0, sizeof(payload)) != 0);
    }

    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status))
        return 1;

    struct pollfd ready = { .fd = receiver, .events = POLLIN };
    char buf[64];
    if (poll(&ready, 1, 2000) != 1 ||
        recvfrom(receiver, buf, sizeof(buf), 0, NULL, NULL) != sizeof(payload) ||
        memcmp(buf, payload, sizeof(payload)) != 0) {
        perror("procfs-net: receive");
        return 1;
    }
    if (counters(sizeof(payload), 0) != 0)
        return 1;
    puts("procfs-net: inherited UDP payload attributed to the actual reader and writer");
    return 0;
}
