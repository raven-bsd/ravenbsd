// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The target panic handler: one line on the debug console, then `EXIT(127)`.

use crate::raw::sys;

fn write_u32(mut value: u32) {
    let mut buffer = [0u8; 10];
    let mut index = buffer.len();
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    sys::debug_write(&buffer[index..]);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    sys::debug_write(b"ld-elf.so.1: panic at ");
    if let Some(location) = info.location() {
        sys::debug_write(location.file().as_bytes());
        sys::debug_write(b":");
        write_u32(location.line());
    } else {
        sys::debug_write(b"unknown");
    }
    sys::debug_write(b"\n");
    sys::exit(127)
}
