// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{cell::Cell, ffi::c_void, slice};
use raven_abi::errno::Errno;
use raven_pi4::sdio::{Card, CommandHost, Error, NetbsdCard};
use raven_rt::{console_println, entry};

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Function {
    manufacturer: u16,
    product: u16,
    interface: u8,
}

type Execute = unsafe extern "C" fn(*mut c_void, u16, u32, u16, *mut u8, usize, *mut u32) -> i32;

unsafe extern "C" {
    fn raven_bwfm_binding_check(
        functions: *const Function,
        count: usize,
        rca: u16,
        max_block_size: u16,
        execute: Execute,
        owner: *mut c_void,
        expect_match: bool,
        expected_error: i32,
    ) -> i32;
}

unsafe extern "C" fn execute<H: CommandHost>(
    owner: *mut c_void,
    opcode: u16,
    argument: u32,
    block_size: u16,
    data: *mut u8,
    len: usize,
    response: *mut u32,
) -> i32 {
    // SAFETY: the C caller holds the borrowed owner for this synchronous
    // call; the command buffer and response belong to its live command.
    let owner = unsafe { &mut *owner.cast::<NetbsdCard<'_, H>>() };
    let data = if len == 0 {
        &mut []
    } else {
        // SAFETY: the C caller supplies exactly c_datalen writable bytes.
        unsafe { slice::from_raw_parts_mut(data, len) }
    };
    match owner.execute(opcode, argument, block_size, data) {
        Ok(value) => {
            // SAFETY: the C caller passes its own response word.
            unsafe { response.write(value) };
            0
        }
        Err(error) => i32::from(
            match error {
                Error::Timeout => Errno::ETIMEDOUT,
                Error::Range => Errno::EINVAL,
                Error::Unsupported => Errno::EOPNOTSUPP,
                _ => Errno::EIO,
            }
            .0,
        ),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn raven_bwfm_binding_log(bytes: *const u8, len: usize) {
    // SAFETY: the C logger lends exactly the initialized part of its buffer
    // for the duration of this call.
    let message = unsafe { slice::from_raw_parts(bytes, len) };
    let _ = raven_rt::debug_write(message);
}

fn check<H: CommandHost>(
    card: &mut NetbsdCard<'_, H>,
    function_two: bool,
    expect_match: bool,
    expected_error: i32,
) {
    // NetBSD's sdmmc_read_cis starts with zero manufacturer/product values.
    let mut list = [Function::default(); 8];
    let inventory = card.inventory().functions();
    let count = if function_two { inventory.len() } else { 2 };
    for (dst, src) in list.iter_mut().zip(inventory) {
        let (manufacturer, product) = src.cis.manfid.unwrap_or_default();
        *dst = Function {
            manufacturer,
            product,
            interface: src.interface,
        };
    }
    // SAFETY: the list and exclusive owner live for the complete C call.
    // The test uses them synchronously and neither retains a pointer.
    let line = unsafe {
        raven_bwfm_binding_check(
            list.as_ptr(),
            count,
            card.relative_address(),
            card.max_block_size(),
            execute::<H>,
            (card as *mut NetbsdCard<'_, H>).cast(),
            expect_match,
            expected_error,
        )
    };
    assert_eq!(line, 0, "C binding check failed at bwfm_sdio.c:{line}");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    DirectTimeout,
    DataRejected,
}

fn exercise(function_one_matches: bool, function_two: bool, fault: Fault) {
    let direct = Cell::new(0);
    let transfers = Cell::new(0);
    let mut host = |cmd: raven_pi4::EncodedCommand, data: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 1 << 16,
            7 => 0,
            52 if cmd.argument == 0x1200_1c00 => {
                direct.set(direct.get() + 1);
                if fault == Fault::DirectTimeout {
                    return Err(Error::Timeout);
                }
                0x1040 // R5 state and CHIPCLKCSR ALP_AVAIL.
            }
            52 => {
                assert_eq!(cmd.argument >> 26, 0, "only common CIS reads expected");
                let reg = cmd.argument >> 9;
                let byte: u8 = match reg {
                    10 => 0x10,
                    0x100 => 7,
                    0x10a => 0x11,
                    0x20a => 0x12,
                    0x1000..=0x1006 => {
                        [0x20, 4, 0xd0, 2, 0x45, 0x43, 0xff][(reg - 0x1000) as usize]
                    }
                    0x1100..=0x1106 => [
                        0x20,
                        4,
                        0xd0,
                        2,
                        if function_one_matches { 0xa6 } else { 0xa7 },
                        0xa9,
                        0xff,
                    ][(reg - 0x1100) as usize],
                    0x1200..=0x1206 => {
                        [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][(reg - 0x1200) as usize]
                    }
                    _ => 0,
                };
                u32::from(byte)
            }
            53 => {
                transfers.set(transfers.get() + 1);
                assert_eq!(cmd.argument, 0x1404_0004);
                assert_eq!((cmd.block_size, cmd.block_count, data.len()), (4, 1, 4));
                if fault == Fault::DataRejected {
                    1 << 9 // R5 FUNCTION_NUMBER, with no data transferred.
                } else {
                    data.fill(0x5a);
                    0x1000
                }
            }
            _ => panic!("unexpected command from the NetBSD slot"),
        })
    };
    let mut card = Card::probe(&mut host, 1).unwrap().into_netbsd().unwrap();
    let expect_match = function_one_matches && function_two;
    let expected_error = match fault {
        Fault::None => 0,
        Fault::DirectTimeout => i32::from(Errno::ETIMEDOUT.0),
        Fault::DataRejected => i32::from(Errno::EIO.0),
    };
    check(&mut card, function_two, expect_match, expected_error);
    assert_eq!(direct.get(), u32::from(expect_match));
    assert_eq!(
        transfers.get(),
        u32::from(expect_match && fault != Fault::DirectTimeout)
    );
}

entry!(main);

fn main(_: raven_rt::Args) -> i32 {
    exercise(true, true, Fault::None);
    exercise(false, true, Fault::None);
    exercise(true, false, Fault::None);
    console_println!("bwfm-binding: F1 CIS match with F2 present");
    exercise(true, true, Fault::DirectTimeout);
    console_println!("bwfm-binding: CMD52 scalar timeout retained");
    exercise(true, true, Fault::DataRejected);
    console_println!("bwfm-binding: CMD53 buffer read returned R5 error");
    0
}
