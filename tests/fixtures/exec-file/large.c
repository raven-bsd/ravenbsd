/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * E06 large dynamic PIE child. The >8 MiB read-only payload forces the image
 * past both the old 1 MiB kernel copy and the old 8 MiB loader cap; the file
 * request must map it through the managed plan instead.
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const volatile unsigned char payload[9 * 1024 * 1024] __attribute__((used)) = {1};

int main(int argc, char **argv)
{
    const char *token = getenv("EXEC_FILE_TOKEN");
    size_t size = sizeof(payload);
    unsigned char first = payload[0];
    unsigned char last = payload[size - 1];
    int ok = argc == 2 && argv[1] != NULL && strcmp(argv[1], "arg") == 0 &&
             token != NULL && strcmp(token, "pie") == 0 && size == 9437184 &&
             first == 1 && last == 0;
    printf("exec-file: large-pie ok=%d size=%zu token=%s\n",
           ok, size, token != NULL ? token : "-");
    fflush(stdout);
    return ok ? 0 : 1;
}
