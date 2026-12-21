// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// VF01 loader-lazy DSO. The `.data.vf01` array is a non-executable file-backed segment of four
// pages with an unaligned end: the last page carries file bytes and a partial zero tail. The
// `.bss.vf01` array follows as anonymous zero pages.

#define VF01_DATA_BYTES (4 * 4096 - 0x100)

__attribute__((aligned(4096), section(".data.vf01")))
unsigned char vf01_file_data[VF01_DATA_BYTES] = {
    [0 ... VF01_DATA_BYTES - 1] = 0x5a,
};

__attribute__((section(".bss.vf01")))
unsigned char vf01_bss[8192];

int vf01_value = 45;
const char vf01_message[] = "vf01-relro";
const char *const vf01_relro_pointer = vf01_message;

int vf01_value_fn(void) { return vf01_value; }

#ifdef VF01_UFS
/* Leave a large RX extent untouched; bulk copies of it exceed the I/O budget. */
__asm__(".pushsection .text.vf01_cold,\"ax\"\n"
        ".space 524288\n"
        ".popsection\n");

__thread int vf01_tls = 17;

int *vf01_tls_slot(void) { return &vf01_tls; }
unsigned char *vf01_cow_page(void) { return vf01_file_data + 4096; }
#endif
