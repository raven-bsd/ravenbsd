// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Compare two PPM payloads byte for byte.  The libjpeg-turbo row decodes the
// original JPEG and its lossless jpegtran transcode; unchanged DCT
// coefficients must produce identical decoded pixels.

#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    unsigned char left_buf[4096];
    unsigned char right_buf[4096];
    unsigned long compared = 0;
    FILE *left;
    FILE *right;
    int status = 0;

    if (argc != 3) {
        fprintf(stderr, "usage: k600-ppmcmp <file1> <file2>\n");
        return 2;
    }
    left = fopen(argv[1], "rb");
    if (left == NULL) {
        fprintf(stderr, "k600-ppmcmp: cannot open %s\n", argv[1]);
        return 1;
    }
    right = fopen(argv[2], "rb");
    if (right == NULL) {
        fprintf(stderr, "k600-ppmcmp: cannot open %s\n", argv[2]);
        fclose(left);
        return 1;
    }
    for (;;) {
        size_t left_read = fread(left_buf, 1, sizeof(left_buf), left);
        size_t right_read = fread(right_buf, 1, sizeof(right_buf), right);
        if (left_read != right_read ||
            memcmp(left_buf, right_buf, left_read) != 0) {
            fprintf(stderr,
                    "k600-ppmcmp: differ at byte %lu (%lu vs %lu bytes)\n",
                    compared, compared + (unsigned long)left_read,
                    compared + (unsigned long)right_read);
            status = 1;
            break;
        }
        if (left_read == 0) {
            break;
        }
        compared += (unsigned long)left_read;
    }
    if (status == 0 && (ferror(left) || ferror(right))) {
        fprintf(stderr, "k600-ppmcmp: read error\n");
        status = 1;
    }
    fclose(right);
    fclose(left);
    if (status == 0) {
        printf("k600-ppmcmp: identical %lu bytes\n", compared);
    }
    return status;
}
