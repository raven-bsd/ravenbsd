/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * One-shot loopback HTTP source for the K600 wget guest probe.
 *
 * The UFS image's fail-closed `pf.conf` admits loopback and DNS only, so a
 * remote HTTP fetch cannot be the package probe.  This fixture listens on
 * 127.0.0.1, returns one file as the body of one HTTP/1.1 response and exits.
 * The listening socket is created before `fork`, so the shell can start the
 * client immediately: the connection is queued in the listening socket's
 * backlog before the child reaches `accept`.
 *
 * Usage: k600-httpd <port> <body-file>
 */

#include <arpa/inet.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>

static int serve_one(int listener, const char *body_path)
{
    char request[512];
    struct sockaddr_in peer;
    socklen_t peer_len = sizeof(peer);
    int client = accept(listener, (struct sockaddr *)&peer, &peer_len);
    if (client < 0)
        return 1;
    /* The request is not interpreted; read it once so the client is not reset. */
    (void)recv(client, request, sizeof(request), 0);

    FILE *body = fopen(body_path, "rb");
    if (body == NULL)
        return 1;
    if (fseek(body, 0, SEEK_END) != 0)
        return 1;
    long length = ftell(body);
    if (length < 0 || fseek(body, 0, SEEK_SET) != 0)
        return 1;
    char *payload = malloc((size_t)length);
    if (payload == NULL)
        return 1;
    if (length > 0 && fread(payload, 1, (size_t)length, body) != (size_t)length)
        return 1;
    fclose(body);

    char header[256];
    int header_len = snprintf(
        header,
        sizeof(header),
        "HTTP/1.1 200 OK\r\nContent-Length: %ld\r\n"
        "Content-Type: text/plain\r\nConnection: close\r\n\r\n",
        length);
    if (header_len < 0 || (size_t)header_len >= sizeof(header))
        return 1;
    if (send(client, header, (size_t)header_len, 0) != header_len)
        return 1;
    if (length > 0 && send(client, payload, (size_t)length, 0) != length)
        return 1;
    free(payload);
    close(client);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc != 3)
        return 2;
    char *end = NULL;
    long port = strtol(argv[1], &end, 10);
    if (end == argv[1] || *end != '\0' || port < 1 || port > 65535)
        return 2;

    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0)
        return 1;
    int reuse = 1;
    if (setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse)) != 0)
        return 1;
    struct sockaddr_in address;
    memset(&address, 0, sizeof(address));
    address.sin_family = AF_INET;
    address.sin_port = htons((unsigned short)port);
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) != 0)
        return 1;
    if (listen(listener, 1) != 0)
        return 1;
    pid_t child = fork();
    if (child < 0)
        return 1;
    if (child > 0)
        return 0;
    return serve_one(listener, argv[2]);
}
