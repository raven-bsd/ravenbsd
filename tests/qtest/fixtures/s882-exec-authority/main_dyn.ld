/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/*
 * Minimal PT_INTERP layout for the S882 `ET_DYN` main image. The image is authenticated and
 * mapped by the authority fixture but never executed: the kernel starts at the interpreter
 * entry. The script exists because the static userland scripts declare their own PHDRS and do
 * not emit a PT_INTERP segment; this one does and keeps the fixture's load layout simple.
 */

ENTRY(_start)

PHDRS {
    interp PT_INTERP FLAGS(4);
    text PT_LOAD FILEHDR PHDRS FLAGS(5);
    data PT_LOAD FLAGS(6);
    bss PT_LOAD FLAGS(6);
}

SECTIONS {
    . = 0x00400000 + SIZEOF_HEADERS;

    .interp : {
        *(.interp)
    } :interp

    .text ALIGN(4096) : {
        *(.text .text.*)
        . = ALIGN(4096);
    } :text

    .rodata ALIGN(4096) : {
        *(.rodata .rodata.*)
        . = ALIGN(4096);
    } :data

    .rela.dyn : { *(.rela.dyn) *(.rela.plt) } :data
    .dynsym : { *(.dynsym) } :data
    .dynstr : { *(.dynstr) } :data
    .hash : { *(.hash) } :data
    .gnu.hash : { *(.gnu.hash) } :data
    .dynamic : { *(.dynamic) } :data

    .data ALIGN(4096) : {
        *(.data .data.*)
        *(.got .got.*)
        . = ALIGN(4096);
    } :data

    .bss ALIGN(4096) (NOLOAD) : {
        *(.bss .bss.*)
        *(COMMON)
    } :bss

    /DISCARD/ : {
        *(.eh_frame*)
        *(.comment)
        *(.note*)
    }
}
