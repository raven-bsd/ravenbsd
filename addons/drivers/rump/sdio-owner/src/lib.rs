// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! C ABI bridge reusing `raven-pi4`'s verified SDIO owner and Cypress firmware
//! package verifier inside the `rump-host-bwfm` driver process.
#![no_std]

use core::{
    ffi::{CStr, c_char},
    ptr, slice,
};
use raven_abi::errno::Errno;
use raven_pi4::{
    firmware::{Package, UFS_DIRECTORY},
    radio::wifi_firmware,
    sdio::{self, Error, NetbsdSession, Sdhci},
};

const EINVAL: i32 = Errno::EINVAL.0 as i32;
const EIO: i32 = Errno::EIO.0 as i32;
const ETIMEDOUT: i32 = Errno::ETIMEDOUT.0 as i32;
const EOPNOTSUPP: i32 = Errno::EOPNOTSUPP.0 as i32;
const ENODEV: i32 = Errno::ENODEV.0 as i32;
const EBADMSG: i32 = Errno::EBADMSG.0 as i32;

type RegFn = unsafe extern "C" fn(*mut u8, usize, u32, u8) -> i32;
type ReadFn = unsafe extern "C" fn(*mut u8, usize, *mut u32) -> i32;
type ClockMsFn = unsafe extern "C" fn(*mut u8) -> u64;
type DelayUsFn = unsafe extern "C" fn(*mut u8, u32) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RavenSdioFunction {
    pub manufacturer: u16,
    pub product: u16,
    pub interface: u8,
}

#[repr(C)]
pub struct RavenSdioInfo {
    pub rca: u16,
    pub max_block_size: u16,
    pub count: usize,
    pub rate_hz: u32,
    pub chip: u32,
    pub rev: u8,
    pub product: u16,
    pub functions: [RavenSdioFunction; 8],
}

#[repr(C)]
pub struct RavenWifiNames {
    pub code: *const u8,
    pub code_len: usize,
    pub nvram: *const u8,
    pub nvram_len: usize,
    pub clm: *const u8,
    pub clm_len: usize,
    pub directory: *const u8,
    pub directory_len: usize,
}

struct Owner {
    ctx: *mut u8,
    read_reg: ReadFn,
    write_reg: RegFn,
    now_ms: ClockMsFn,
    delay_us: DelayUsFn,
    base_hz: u32,
    session: NetbsdSession,
}

// Single-threaded rump host owns this handle exclusively.
static mut OWNER: Option<Owner> = None;

fn map_error(error: Error) -> i32 {
    match error {
        Error::Timeout => ETIMEDOUT,
        Error::Range => EINVAL,
        Error::Unsupported => EOPNOTSUPP,
        _ => EIO,
    }
}

fn reg_io(
    ctx: *mut u8,
    read_reg: ReadFn,
    write_reg: RegFn,
    offset: usize,
    value: Option<u32>,
) -> Result<u32, Error> {
    if let Some(word) = value {
        let rc = unsafe { write_reg(ctx, offset, word, 1) };
        if rc != 0 {
            return Err(Error::Protocol);
        }
        Ok(0)
    } else {
        let mut word = 0u32;
        let rc = unsafe { read_reg(ctx, offset, &mut word) };
        if rc != 0 {
            return Err(Error::Protocol);
        }
        Ok(word)
    }
}

/// Initialize SDHCI, identify ChipCommon `(chip, rev)` on the live card,
/// release function 1, and hand off the exclusive selected card to NetBSD.
///
/// # Safety
/// Caller must pass valid function pointers and a valid writable `info` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_sdio_owner_open(
    ctx: *mut u8,
    read_reg: Option<ReadFn>,
    write_reg: Option<RegFn>,
    now_ms: Option<ClockMsFn>,
    delay_us: Option<DelayUsFn>,
    base_hz: u32,
    info: *mut RavenSdioInfo,
) -> i32 {
    let (Some(read_reg), Some(write_reg), Some(now_ms), Some(delay_us)) =
        (read_reg, write_reg, now_ms, delay_us)
    else {
        return EINVAL;
    };
    if info.is_null() || base_hz == 0 {
        return EINVAL;
    }
    let start = unsafe { now_ms(ctx) };
    let limit = start.saturating_add(5000);
    let mut io = |reg, v| reg_io(ctx, read_reg, write_reg, reg, v);
    let check = || {
        if unsafe { now_ms(ctx) } < limit {
            Ok(())
        } else {
            Err(Error::Timeout)
        }
    };
    let rate_hz = match sdio::initialize_host(&mut io, base_hz, check) {
        Ok(rate) => rate,
        Err(err) => return map_error(err),
    };
    if unsafe { delay_us(ctx, 2_000) } != 0 {
        return ETIMEDOUT;
    }
    let mut delay = |us: u32| {
        if unsafe { delay_us(ctx, us) } != 0 {
            return Err(Error::Timeout);
        }
        check()
    };
    let mut check_host = check;
    let mut host = Sdhci::new(base_hz, &mut io, &mut check_host, &mut delay);
    let mut card = match host.select_card(100) {
        Ok(card) => card,
        Err(err) => return map_error(err),
    };
    let product = card.product();
    if let Err(err) = card.enable(1, 64, 100) {
        return map_error(err);
    }
    let identity = card.bwfm_chip(|us| {
        if unsafe { delay_us(ctx, us) } != 0 {
            return Err(Error::Timeout);
        }
        if unsafe { now_ms(ctx) } >= limit {
            return Err(Error::Timeout);
        }
        Ok(())
    });
    let released = card.release(1);
    let (chip, rev) = match identity {
        Ok(pair) => pair,
        Err(err) => return map_error(err),
    };
    if let Err(err) = released {
        return map_error(err);
    }
    let netbsd = match card.into_netbsd() {
        Ok(card) => card,
        Err(err) => return map_error(err),
    };
    let (session, inventory) = netbsd.into_session();
    let funcs = inventory.functions();
    let mut out = RavenSdioInfo {
        rca: session.relative_address(),
        max_block_size: session.max_block_size(),
        count: funcs.len(),
        rate_hz,
        chip,
        rev,
        product,
        functions: [RavenSdioFunction::default(); 8],
    };
    for (dst, src) in out.functions.iter_mut().zip(funcs.iter()) {
        let (manufacturer, prod) = src.cis.manfid.unwrap_or((0, 0));
        *dst = RavenSdioFunction {
            manufacturer,
            product: prod,
            interface: src.interface,
        };
    }
    unsafe {
        OWNER = Some(Owner {
            ctx,
            read_reg,
            write_reg,
            now_ms,
            delay_us,
            base_hz,
            session,
        });
        ptr::write(info, out);
    }
    0
}

/// Issue one NetBSD CMD52/CMD53 command through the owned SDHCI controller.
///
/// # Safety
/// Caller must ensure `resp` is valid and `data` has at least `len` writable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_sdio_owner_exec(
    opcode: u16,
    argument: u32,
    block_size: u16,
    data: *mut u8,
    len: usize,
    resp: *mut u32,
) -> i32 {
    if resp.is_null() || (len != 0 && data.is_null()) {
        return EINVAL;
    }
    let Some(owner) = (unsafe { (*ptr::addr_of_mut!(OWNER)).as_mut() }) else {
        return ENODEV;
    };
    let limit = unsafe { (owner.now_ms)(owner.ctx) }.saturating_add(2000);
    let (ctx, read_reg, write_reg, now_ms, delay_us, base_hz) = (
        owner.ctx,
        owner.read_reg,
        owner.write_reg,
        owner.now_ms,
        owner.delay_us,
        owner.base_hz,
    );
    let mut io = |reg, v| reg_io(ctx, read_reg, write_reg, reg, v);
    let check = || {
        if unsafe { now_ms(ctx) } < limit {
            Ok(())
        } else {
            Err(Error::Timeout)
        }
    };
    let mut delay = |us: u32| {
        if unsafe { delay_us(ctx, us) } != 0 {
            return Err(Error::Timeout);
        }
        check()
    };
    let mut check_host = check;
    let mut host = Sdhci::new(base_hz, &mut io, &mut check_host, &mut delay);
    let buf = if len == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(data, len) }
    };
    match owner
        .session
        .execute(&mut host, opcode, argument, block_size, buf)
    {
        Ok(r5) => {
            unsafe { ptr::write(resp, r5) };
            0
        }
        Err(err) => map_error(err),
    }
}

/// Enable or disable the SDHCI card-interrupt status and signal bits.
#[unsafe(no_mangle)]
pub extern "C" fn raven_sdio_owner_set_irq(enable: i32) -> i32 {
    let Some(owner) = (unsafe { (*ptr::addr_of_mut!(OWNER)).as_mut() }) else {
        return ENODEV;
    };
    let limit = unsafe { (owner.now_ms)(owner.ctx) }.saturating_add(1000);
    let (ctx, read_reg, write_reg, now_ms, delay_us, base_hz) = (
        owner.ctx,
        owner.read_reg,
        owner.write_reg,
        owner.now_ms,
        owner.delay_us,
        owner.base_hz,
    );
    let mut io = |reg, v| reg_io(ctx, read_reg, write_reg, reg, v);
    let check = || {
        if unsafe { now_ms(ctx) } < limit {
            Ok(())
        } else {
            Err(Error::Timeout)
        }
    };
    let mut delay = |us: u32| {
        if unsafe { delay_us(ctx, us) } != 0 {
            return Err(Error::Timeout);
        }
        check()
    };
    let mut check_host = check;
    let mut host = Sdhci::new(base_hz, &mut io, &mut check_host, &mut delay);
    match owner.session.set_card_interrupt(&mut host, enable != 0) {
        Ok(()) => 0,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn raven_sdio_owner_close() {
    unsafe { OWNER = None };
}

/// Resolve the exact approved firmware filenames for `(chip, rev, board)`.
///
/// # Safety
/// `board` must be a valid NUL-terminated string and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_sdio_owner_wifi_names(
    chip: u32,
    rev: u8,
    board: *const c_char,
    out: *mut RavenWifiNames,
) -> i32 {
    if board.is_null() || out.is_null() {
        return EINVAL;
    }
    let Ok(board) = (unsafe { CStr::from_ptr(board) }).to_str() else {
        return EINVAL;
    };
    let Some(files) = wifi_firmware(chip, rev, board) else {
        return ENODEV;
    };
    unsafe {
        ptr::write(
            out,
            RavenWifiNames {
                code: files.code.as_ptr(),
                code_len: files.code.len(),
                nvram: files.nvram.as_ptr(),
                nvram_len: files.nvram.len(),
                clm: files.clm.as_ptr(),
                clm_len: files.clm.len(),
                directory: UFS_DIRECTORY.as_ptr(),
                directory_len: UFS_DIRECTORY.len(),
            },
        );
    }
    0
}

/// Verify the UFS inventory and all three Wi-Fi files against the pinned SHA-256 trust anchor.
///
/// # Safety
/// All byte pointers must be valid for their declared lengths and `board` must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_sdio_owner_verify_firmware(
    chip: u32,
    rev: u8,
    board: *const c_char,
    sums: *const u8,
    sums_len: usize,
    code: *const u8,
    code_len: usize,
    nvram: *const u8,
    nvram_len: usize,
    clm: *const u8,
    clm_len: usize,
) -> i32 {
    if board.is_null() || sums.is_null() || code.is_null() || nvram.is_null() || clm.is_null() {
        return EINVAL;
    }
    let Ok(board) = (unsafe { CStr::from_ptr(board) }).to_str() else {
        return EINVAL;
    };
    let sums = unsafe { slice::from_raw_parts(sums, sums_len) };
    let code = unsafe { slice::from_raw_parts(code, code_len) };
    let nvram = unsafe { slice::from_raw_parts(nvram, nvram_len) };
    let clm = unsafe { slice::from_raw_parts(clm, clm_len) };
    let Some(package) = Package::verify(sums) else {
        return EBADMSG;
    };
    match package.wifi((chip, rev), board, code, nvram, clm) {
        Ok(_) => 0,
        Err(_) => EBADMSG,
    }
}

#[cfg(test)]
#[test]
fn invalid_inventory_returns_native_bad_message() {
    let data = b"invalid";
    // SAFETY: all input slices and the C string outlive the call.
    let result = unsafe {
        raven_sdio_owner_verify_firmware(
            0,
            0,
            c"unknown".as_ptr(),
            data.as_ptr(),
            data.len(),
            data.as_ptr(),
            data.len(),
            data.as_ptr(),
            data.len(),
            data.as_ptr(),
            data.len(),
        )
    };
    assert_eq!(result, i32::from(raven_abi::errno::Errno::EBADMSG.0));
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe extern "C" {
        fn abort() -> !;
    }
    unsafe { abort() }
}
