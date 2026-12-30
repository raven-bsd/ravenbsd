// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! The hosted NetBSD audio driver consumes Raven's shared PCM ring.
#![cfg_attr(not(test), no_std)]

use raven_abi::{
    errno::Errno,
    types::{Handle, Rights},
};
use raven_proto_audio::{
    Format, SampleFormat,
    ring::{RingConsumer, RingLayout},
};
use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server, SpinLock};

const SIZE: usize = 32768;
static CONSUMER: SpinLock<Option<Playback<'static>>> = SpinLock::new(None);

fn layout() -> RingLayout {
    RingLayout::new(
        SIZE,
        Format {
            rate: 48000,
            channels: 2,
            sample: SampleFormat::S16Le,
        },
        480,
        17,
    )
    .expect("fixed PCM layout")
}

struct Playback<'a> {
    ring: RingConsumer<'a>,
    pending: [usize; 2],
    quiet_blocks: u8,
}

impl<'a> Playback<'a> {
    fn new(ring: RingConsumer<'a>) -> Self {
        Self {
            ring,
            pending: [0; 2],
            quiet_blocks: 0,
        }
    }

    fn idle(&self) -> bool {
        self.pending == [0; 2]
            && self.ring.state() == raven_proto_audio::StreamState::Stopped
            && self.ring.available_frames() == 0
    }

    fn refill(&mut self, block: &mut [u8]) -> bool {
        block.fill(0);
        self.ring
            .complete_frames(self.pending[0])
            .expect("in-flight PCM");
        let staged = self
            .ring
            .peek_frames(self.pending[1], block)
            .expect("PCM geometry");
        if self.ring.state() == raven_proto_audio::StreamState::Running {
            for _ in staged / 480..block.len() / 1920 {
                self.ring.note_underrun();
            }
        }
        self.pending = [self.pending[1], staged];
        // Allow five 40 ms callbacks for closely spaced clips. Never halt
        // on a running underrun, or while either block holds real samples.
        self.quiet_blocks = if self.idle() {
            self.quiet_blocks.saturating_add(1)
        } else {
            0
        };
        self.quiet_blocks >= 5
    }
}

/// # Safety
/// Called once with the exclusive consumer mapping of the PCM grant, valid
/// for the process lifetime, before any VCHIQ workers have been created.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_audio_prepare(pcm: *mut u8) -> i32 {
    // SAFETY: see caller contract above.
    let bytes = unsafe { core::slice::from_raw_parts_mut(pcm, SIZE) };
    let layout = layout();
    if layout.write_header(bytes, 0).is_err() {
        return -1;
    }
    let Ok(reader) = RingConsumer::new(bytes, layout) else {
        return -1;
    };
    *CONSUMER.lock() = Some(Playback::new(reader));
    0
}

/// # Safety
/// NetBSD serialises callbacks under sc_intr_lock and passes an exclusive
/// 40 ms block which is no longer being read by its worker.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn raven_audio_fill(dst: *mut u8, size: usize) -> i32 {
    assert_eq!(size, 7680);
    // SAFETY: the two blocks are owned by vcaudio_attach.c.
    let block = unsafe { core::slice::from_raw_parts_mut(dst, size) };
    i32::from(
        CONSUMER
            .lock()
            .as_mut()
            .expect("PCM initialised")
            .refill(block),
    )
}

/// Recheck after the stop worker acquires the driver's locks.
#[unsafe(no_mangle)]
pub extern "C" fn raven_audio_idle() -> i32 {
    i32::from(CONSUMER.lock().as_ref().is_some_and(Playback::idle))
}

#[unsafe(no_mangle)]
pub extern "C" fn raven_audio_pcm_test() -> i32 {
    extern crate alloc;
    use raven_proto_audio::ring::RingProducer;
    let mut region = alloc::vec![0; SIZE];
    let layout = layout();
    layout.write_header(&mut region, 0).unwrap();
    let mut writer = RingProducer::new(&mut region, layout).unwrap();
    for level in 1..=5 {
        assert_eq!(writer.write(&[level; 1920]), Ok(480));
    }
    let mut reader = Playback::new(RingConsumer::new(&mut region, layout).unwrap());
    let mut block = [0xff; 7680];
    reader.refill(&mut block);
    for (i, chunk) in block.chunks_exact(1920).enumerate() {
        assert_eq!(chunk, [i as u8 + 1; 1920]);
    }
    reader.refill(&mut block);
    assert_eq!(block[..1920], [5; 1920]);
    assert_eq!(block[1920..], [0; 5760]);
    assert_eq!(reader.ring.read_index(), 0);
    reader.refill(&mut block);
    assert_eq!(reader.ring.read_index(), 1920);
    reader.refill(&mut block);
    assert_eq!(reader.ring.read_index(), 2400);
    0
}

struct Output;
const RESUME: u64 = 1;
impl Handler for Output {
    fn open(&mut self, path: &str, _: u32, _: u32, ctx: &Ctx) -> HandlerResult<Opened> {
        if path.is_empty() {
            return Ok(Opened::File(2));
        }
        if !matches!(path, "out0" | "resume") {
            return Err(Errno::ENOENT.into());
        }
        if ctx.credentials.euid != 0 {
            return Err(Errno::EPERM.into());
        }
        if path == "resume" {
            return Ok(Opened::File(RESUME));
        }
        unsafe extern "C" {
            fn raven_pcm_duplicate() -> i32;
        }
        // SAFETY: this duplicates the fixed PCM handle and accepts no pointers.
        let handle = unsafe { raven_pcm_duplicate() };
        if handle < 0 {
            return Err(Errno::EIO.into());
        }
        Ok(Opened::attach_with_rights(
            Handle(handle as u32),
            Rights::READ.union(Rights::WRITE).union(Rights::MAP),
        )?)
    }

    fn write(&mut self, file: u64, _: u64, data: &[u8]) -> HandlerResult<usize> {
        if file != RESUME || data != [1] {
            return Err(Errno::EINVAL.into());
        }
        unsafe extern "C" {
            fn raven_audio_resume() -> i32;
        }
        // SAFETY: the attachment is permanent and serializes with halt.
        if unsafe { raven_audio_resume() } != 0 {
            return Err(Errno::EIO.into());
        }
        Ok(1)
    }

    fn close(&mut self, _: u64) -> HandlerResult<()> {
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn raven_audio_serve() -> i32 {
    match Server::register("vcaudio") {
        Ok(mut server) => server.run(&mut Output),
        Err(_) => 1,
    }
}

#[cfg(not(test))]
mod runtime {
    use core::alloc::{GlobalAlloc, Layout};
    unsafe extern "C" {
        fn posix_memalign(out: *mut *mut u8, align: usize, size: usize) -> i32;
        fn free(p: *mut u8);
        fn abort() -> !;
    }
    #[global_allocator]
    static HEAP: Host = Host;
    struct Host;
    // SAFETY: allocations and frees use the host process's thread-safe libc.
    unsafe impl GlobalAlloc for Host {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let mut p = core::ptr::null_mut();
            // SAFETY: aligned, non-zero size and writable result slot.
            unsafe {
                posix_memalign(
                    &mut p,
                    layout.align().max(size_of::<usize>()),
                    layout.size(),
                )
            };
            p
        }
        unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
            // SAFETY: p was allocated by posix_memalign above.
            unsafe { free(p) }
        }
    }
    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        // SAFETY: abort terminates this host process.
        unsafe { abort() }
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
