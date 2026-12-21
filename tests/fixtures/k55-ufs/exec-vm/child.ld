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
    .dynsym : { *(.dynsym) } :text
    .dynstr : { *(.dynstr) } :text
    .gnu.hash : { *(.gnu.hash) } :text
    .hash : { *(.hash) } :text
    . = ALIGN(4096);
    .dynamic : { *(.dynamic) } :data
    .data : { *(.data .data.*) } :data
    .bss ALIGN(64) (NOLOAD) : { *(.bss .bss.*) } :data
    /* Non-loadable file bytes at the first BSS address must stay private. */
    .sentinel 0 (INFO) : { FILL(0xabababab) . += 64; } :NONE
    /DISCARD/ : { *(.comment .note* .eh_frame*) }
}
