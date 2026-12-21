/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
ENTRY(_start)
PHDRS {
    text PT_LOAD FILEHDR PHDRS FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0x400000 + SIZEOF_HEADERS;
    .text : {
        *(.text .text.*)
        *(.rodata .rodata.*)
        . = ALIGN(4096);
        /* Executable bytes that the client never touches. */
        . += 0x80000;
        BYTE(0x55)
        . = ALIGN(4096);
    } :text
    .data : { *(.data .data.*) } :data
    .bss (NOLOAD) : { *(.bss .bss.*) } :data
    /DISCARD/ : { *(.comment .note* .eh_frame*) }
}
