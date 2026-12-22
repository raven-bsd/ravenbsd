// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Diskless BCM2711 shared-IRQ guest: NetBSD SDIO deferred work and EMMC2
//! completions must both make progress through the existing kernel line.
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{ffi::c_void, ptr, slice};
use raven_abi::{
    errno::Errno,
    syscall::{IRQ_PI4_EMMC2, IRQ_PI4_SDIO},
    types::Handle,
};
use raven_driver::MmioRegion;
use raven_pi4::sdio::{Card, CommandHost, Error, NetbsdCard};
use raven_rt::{
    entry,
    event::{EventQueue, EvqEvent, SIGNALED},
    println,
    sys::*,
};

type Execute = unsafe extern "C" fn(*mut c_void, u16, u32, u16, *mut u8, usize, *mut u32) -> i32;
type IrqEnable = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type IrqAck = unsafe extern "C" fn(*mut c_void) -> i32;
type Handler = unsafe extern "C" fn(*mut c_void) -> i32;

unsafe extern "C" {
    fn raven_sdmmc_new() -> *mut c_void;
    fn raven_sdmmc_free(host: *mut c_void);
    fn raven_sdmmc_bind(
        host: *mut c_void,
        functions: *const Function,
        count: usize,
        rca: u16,
        max_block_size: u16,
        execute: Execute,
        owner: *mut c_void,
        enable: IrqEnable,
        ack: IrqAck,
        irq_owner: *mut c_void,
        dev: *mut c_void,
    ) -> i32;
    fn raven_sdmmc_intr_establish(
        host: *mut c_void,
        handler: Handler,
        arg: *mut c_void,
        name: *const core::ffi::c_char,
    ) -> *mut c_void;
    fn raven_sdmmc_intr_disestablish(host: *mut c_void, cookie: *mut c_void);
    fn raven_sdmmc_irq(host: *mut c_void) -> i32;
    fn bwfm_test_irq(host: *mut c_void, handle: i32) -> i32;
    fn raven_sdmmc_work_run(host: *mut c_void) -> i32;
    fn raven_sdmmc_unbind(host: *mut c_void);
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Function {
    manufacturer: u16,
    product: u16,
    interface: u8,
}

struct TestHost<F> {
    issue: F,
    card_irq: bool,
}

impl<F: FnMut(raven_pi4::EncodedCommand, &mut [u8]) -> Result<u32, Error>> CommandHost
    for TestHost<F>
{
    fn issue(&mut self, command: raven_pi4::EncodedCommand, data: &mut [u8]) -> Result<u32, Error> {
        (self.issue)(command, data)
    }

    fn set_card_interrupt(&mut self, enable: bool) -> Result<(), Error> {
        self.card_irq = enable;
        Ok(())
    }
}

struct State {
    card: *mut c_void,
    sdio: *mut MmioRegion,
    irq_handle: Handle,
    enabled: i32,
    handler_calls: u32,
    ack_calls: u32,
    bad_ack_order: bool,
}

const CARD_INTERRUPT: u32 = 1 << 8;
const ERROR: u32 = 1 << 16;
// QEMU raspi4b does not source SDIO card interrupts. Add the forced-error
// bit used by the existing mmc.rs shared-IRQ guest to assert the same line.
const TEST_SOURCE: u32 = CARD_INTERRUPT | ERROR;

unsafe extern "C" fn irq_enable<H: CommandHost>(cookie: *mut c_void, enable: i32) -> i32 {
    // SAFETY: the synchronous test owns the selected card and MMIO page.
    let state = unsafe { &mut *cookie.cast::<State>() };
    let card = unsafe { &mut *state.card.cast::<NetbsdCard<'_, H>>() };
    if card.set_card_interrupt(enable != 0).is_err() {
        return 5;
    }
    // SAFETY: the MMIO mapping and state are live for the guest.
    let sdio = unsafe { &mut *state.sdio };
    let value = if enable != 0 { TEST_SOURCE } else { 0 };
    let enable_bits = sdio.read_u32(0x34).unwrap() & !TEST_SOURCE | value;
    let signal_bits = sdio.read_u32(0x38).unwrap() & !TEST_SOURCE | value;
    sdio.write_u32(0x34, enable_bits).unwrap();
    sdio.write_u32(0x38, signal_bits).unwrap();
    state.enabled = enable;
    0
}

unsafe extern "C" fn deferred_ack(cookie: *mut c_void) -> i32 {
    // SAFETY: the synchronous test owns the state for the callback.
    let state = unsafe { &mut *cookie.cast::<State>() };
    if state.handler_calls != state.ack_calls.saturating_add(1) {
        state.bad_ack_order = true;
    }
    state.ack_calls = state.ack_calls.saturating_add(1);
    if irq_ack_syscall(state.irq_handle).is_err() {
        return 5;
    }
    0
}

fn irq_ack_syscall(handle: Handle) -> Result<(), Errno> {
    raven_rt::irq_ack(handle)
}

unsafe extern "C" fn irq_handler(cookie: *mut c_void) -> i32 {
    // SAFETY: the synchronous test owns the state for the callback.
    let state = unsafe { &mut *cookie.cast::<State>() };
    state.handler_calls = state.handler_calls.saturating_add(1);
    // SAFETY: the MMIO mapping and state are live for the guest.
    let sdio = unsafe { &mut *state.sdio };
    sdio.write_u32(0x30, ERROR).unwrap();
    1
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
    // SAFETY: the synchronous C caller holds the borrowed card.
    let owner = unsafe { &mut *owner.cast::<NetbsdCard<'_, H>>() };
    let data = if len == 0 {
        &mut []
    } else {
        // SAFETY: the C caller supplies exactly c_datalen writable bytes.
        unsafe { slice::from_raw_parts_mut(data, len) }
    };
    match owner.execute(opcode, argument, block_size, data) {
        Ok(value) => {
            // SAFETY: the C caller passes its response word.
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

fn page(base: u64) -> Result<MmioRegion, Errno> {
    let handle = mmio_create(Handle::ROOT_DEVICE, base, 4096, 0)?;
    let window = map_mmio_mut(handle, 4096)?;
    MmioRegion::with_offset(window, 0, 256).map_err(|_| Errno::EINVAL)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn raven_bwfm_binding_log(bytes: *const u8, len: usize) {
    // SAFETY: the C logger lends initialized bytes for this call.
    let message = unsafe { slice::from_raw_parts(bytes, len) };
    let _ = raven_rt::debug_write(message);
}

fn bind_host<H: CommandHost>(
    host: *mut c_void,
    functions: *const Function,
    count: usize,
    card: &mut NetbsdCard<'_, H>,
    state: &mut State,
) -> i32 {
    unsafe {
        raven_sdmmc_bind(
            host,
            functions,
            count,
            card.relative_address(),
            card.max_block_size(),
            execute::<H>,
            (card as *mut NetbsdCard<'_, H>).cast(),
            irq_enable::<H>,
            deferred_ack,
            (state as *mut State).cast(),
            ptr::null_mut(),
        )
    }
}

fn force_emmc(emmc: &mut MmioRegion) -> Result<(), Errno> {
    emmc.write_u32(0x50, ERROR).map_err(|_| Errno::EIO)
}

fn clear_emmc(emmc: &mut MmioRegion) -> Result<(), Errno> {
    emmc.write_u32(0x30, ERROR).map_err(|_| Errno::EIO)
}

fn run() -> Result<(), Errno> {
    let root = Handle::ROOT_DEVICE;
    let disk = irq_create(root, IRQ_PI4_EMMC2, 158, None)?;
    let wifi = irq_create(root, IRQ_PI4_SDIO, 158, None)?;
    let mut emmc = page(0xfe34_0000)?;
    let mut sdio = page(0xfe30_0000)?;

    let issue = |cmd: raven_pi4::EncodedCommand, _: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 1 << 16,
            7 => 0,
            52 => {
                if cmd.argument >> 31 != 0 {
                    0
                } else {
                    let reg = (cmd.argument >> 9) & 0x1ffff;
                    let byte: u8 = match reg {
                        4 => 0,
                        10 => 0x10,
                        0x100 => 7,
                        0x10a => 0x11,
                        0x20a => 0x12,
                        0x1000..=0x1006 => {
                            [0x20, 4, 0xd0, 2, 0x45, 0x43, 0xff][(reg - 0x1000) as usize]
                        }
                        0x1100..=0x1106 => {
                            [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][(reg - 0x1100) as usize]
                        }
                        0x1200..=0x1206 => {
                            [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][(reg - 0x1200) as usize]
                        }
                        _ => 0,
                    };
                    u32::from(byte)
                }
            }
            _ => panic!("unexpected SDIO command in IRQ test"),
        })
    };
    let mut host = TestHost {
        issue,
        card_irq: false,
    };
    {
        let mut card = Card::probe_host(&mut host, 1)
            .unwrap()
            .into_netbsd()
            .unwrap();
        let count = card.inventory().functions().len();
        let mut functions = [Function::default(); 8];
        {
            for (dst, src) in functions.iter_mut().zip(card.inventory().functions()) {
                let (manufacturer, product) = src.cis.manfid.unwrap_or_default();
                *dst = Function {
                    manufacturer,
                    product,
                    interface: src.interface,
                };
            }
        }
        let mut state = State {
            card: (&mut card as *mut NetbsdCard<'_, _>).cast(),
            sdio: &mut sdio,
            irq_handle: wifi,
            enabled: 0,
            handler_calls: 0,
            ack_calls: 0,
            bad_ack_order: false,
        };
        let host_ptr = unsafe { raven_sdmmc_new() };
        assert!(!host_ptr.is_null());
        assert_eq!(
            bind_host(host_ptr, functions.as_ptr(), count, &mut card, &mut state),
            0
        );
        let cookie = unsafe {
            raven_sdmmc_intr_establish(
                host_ptr,
                irq_handler,
                (&mut state as *mut State).cast(),
                c"wifi-irq".as_ptr(),
            )
        };
        assert!(!cookie.is_null());
        assert_eq!(state.enabled, 1);
        assert_eq!(
            sdio.read_u32(0x38).map_err(|_| Errno::EIO)? & TEST_SOURCE,
            TEST_SOURCE
        );
        irq_ack(disk)?;
        irq_ack(wifi)?;

        // Assert the real shared SDIO source and consume its event. The hard
        // stage only queues NetBSD's deferred task; no handler has run yet.
        sdio.write_u32(0x34, TEST_SOURCE).map_err(|_| Errno::EIO)?;
        sdio.write_u32(0x38, TEST_SOURCE).map_err(|_| Errno::EIO)?;
        sdio.write_u32(0x50, ERROR).map_err(|_| Errno::EIO)?;
        let wifi_count = irq_wait(wifi, 500_000_000)?;
        assert_eq!(wifi_count, 1);
        assert_eq!(unsafe { raven_sdmmc_irq(host_ptr) }, 0);
        assert_eq!((state.handler_calls, state.ack_calls), (0, 0));

        // EMMC2 completes while the SDIO work item is still queued.
        emmc.write_u32(0x34, ERROR).map_err(|_| Errno::EIO)?;
        emmc.write_u32(0x38, ERROR).map_err(|_| Errno::EIO)?;
        force_emmc(&mut emmc)?;
        assert_eq!(irq_wait(disk, 500_000_000)?, 1);
        assert_eq!(emmc.read_u32(0x30).map_err(|_| Errno::EIO)? & ERROR, ERROR);
        clear_emmc(&mut emmc)?;
        irq_ack(disk)?;

        assert_eq!(unsafe { raven_sdmmc_work_run(host_ptr) }, 0);
        assert_eq!((state.handler_calls, state.ack_calls), (1, 1));
        assert!(!state.bad_ack_order);
        assert_eq!(sdio.read_u32(0x30).map_err(|_| Errno::EIO)? & ERROR, 0);

        // The shared source remains usable after the deferred ACK.
        force_emmc(&mut emmc)?;
        assert_eq!(irq_wait(disk, 500_000_000)?, 1);
        clear_emmc(&mut emmc)?;
        irq_ack(disk)?;
        assert_eq!(irq_wait(wifi, 5_000_000)?, 0);

        // The live NIC loop only sees EVQ readiness. The hook itself must
        // consume the delivery and let deferred ACK restore the source.
        let queue = EventQueue::create()?;
        queue.add(wifi, SIGNALED, 2)?;
        let mut events = [EvqEvent::default()];
        for expected in 2..=3 {
            sdio.write_u32(0x50, ERROR).map_err(|_| Errno::EIO)?;
            assert_eq!(queue.wait(&mut events, 500_000_000)?, 1);
            assert_eq!((events[0].cookie, events[0].events), (2, SIGNALED));
            // SAFETY: the owner and IRQ grant stay live throughout dispatch.
            assert_eq!(unsafe { bwfm_test_irq(host_ptr, wifi.0 as i32) }, 0);
            assert_eq!((state.handler_calls, state.ack_calls), (expected, expected));
            assert!(!state.bad_ack_order);
            let status = sdio.read_u32(0x30).map_err(|_| Errno::EIO)? & ERROR;
            let signals = sdio.read_u32(0x38).map_err(|_| Errno::EIO)? & TEST_SOURCE;
            let repeated = queue.wait(&mut events, 5_000_000)?;
            println!(
                "wifi-irq: hook {expected} status={status:#x} signals={signals:#x} repeated={repeated}"
            );
            assert_eq!((status, signals, repeated), (0, TEST_SOURCE, 0));
        }
        handle_close(queue.handle())?;
        unsafe { raven_sdmmc_intr_disestablish(host_ptr, cookie) };
        assert_eq!(state.enabled, 0);
        assert_eq!(
            sdio.read_u32(0x38).map_err(|_| Errno::EIO)? & TEST_SOURCE,
            0
        );
        unsafe { raven_sdmmc_unbind(host_ptr) };
        unsafe { raven_sdmmc_free(host_ptr) };
    }
    assert!(!host.card_irq);
    handle_close(disk)?;
    handle_close(wifi)?;
    Ok(())
}

entry!(main);

fn main(_: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("wifi-irq: shared SDIO deferred ACK and EMMC2 progress passed");
            0
        }
        Err(error) => {
            println!("wifi-irq: failed {error:?}");
            1
        }
    }
}
