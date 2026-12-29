// SPDX-License-Identifier: BSD-3-Clause
//! Shared mixer memory is separate from controller DMA. Only the event
//! loop consumes PCM; the scheme thread never locks the controller.
use crate::streaming::Stream;
use core::sync::atomic::{AtomicBool, Ordering};
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_audio::{
    Format, SampleFormat, StreamState,
    ring::{RingConsumer, RingLayout},
};
use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server};
use raven_xhci::{Controller, Seam, XhciError};

const SIZE: usize = 32768;
static ONLINE: AtomicBool = AtomicBool::new(false);
struct Output(Handle);
impl Handler for Output {
    fn open(&mut self, path: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
        match path {
            "" => Ok(Opened::File(0)),
            "out0" if ONLINE.load(Ordering::Acquire) => Ok(Opened::Attach(self.0)),
            "status" if ONLINE.load(Ordering::Acquire) => Ok(Opened::File(1)),
            _ => Err(Errno::ENOENT.into()),
        }
    }
}
fn serve(raw: usize) {
    match Server::register("usbpcm") {
        Ok(mut server) => server.run(&mut Output(Handle(raw as _))),
        Err(e) => raven_rt::console_eprintln!("usbpcm: {}", e.description()),
    }
}

/// Record the real frame count in every pending TD, excluding silence.
pub struct Playback {
    ring: RingConsumer<'static>,
    sizes: [usize; 32],
    pending: usize,
    head: usize,
    queued: usize,
    depth: usize,
    starved: bool,
}
impl Playback {
    pub fn new(depth: usize) -> Result<Self, Errno> {
        if !(2..=32).contains(&depth) {
            return Err(Errno::EINVAL);
        }
        let format = Format {
            rate: 48000,
            channels: 2,
            sample: SampleFormat::S16Le,
        };
        let layout = RingLayout::new(SIZE, format, 480, 17).map_err(|_| Errno::EINVAL)?;
        let h = raven_rt::sys::memobj_create(SIZE)?;
        let bytes = raven_rt::sys::map_shared_ring(h, SIZE)?;
        layout.write_header(bytes, 0).map_err(|_| Errno::EINVAL)?;
        let ring = RingConsumer::new(bytes, layout).map_err(|_| Errno::EINVAL)?;
        ONLINE.store(true, Ordering::Release);
        raven_rt::thread::spawn(serve, h.0 as usize, 65536)?;
        Ok(Self {
            ring,
            sizes: [0; 32],
            pending: 0,
            head: 0,
            queued: 0,
            depth,
            starved: false,
        })
    }
    /// Call after Disable Slot or controller reset. Never replay a previous
    /// attachment's pending samples into a replacement device.
    pub fn offline(&mut self) {
        ONLINE.store(false, Ordering::Release);
        self.pending = 0;
        self.queued = 0;
        self.head = 0;
        self.starved = false;
        let _ = self
            .ring
            .complete_frames(self.ring.available_frames() as usize);
    }
    pub fn online(&mut self) {
        let _ = self
            .ring
            .complete_frames(self.ring.available_frames() as usize);
        ONLINE.store(true, Ordering::Release);
    }
    pub fn refill<S: Seam>(
        &mut self,
        c: &mut Controller<S>,
        stream: &mut Stream,
    ) -> Result<(), XhciError> {
        while let Some(n) = stream.reap(c, &mut [])? {
            let frames = self.sizes[self.head];
            if n < frames * 4 {
                self.ring.note_underrun();
            }
            self.ring
                .complete_frames(frames)
                .map_err(|_| XhciError::Length)?;
            self.pending -= frames;
            self.head = (self.head + 1) % 32;
            self.queued -= 1;
        }
        while self.queued < self.depth {
            let mut used = 0;
            stream.queue_output(c, |packet| {
                if matches!(
                    self.ring.state(),
                    StreamState::Running | StreamState::Draining
                ) {
                    used = self.ring.peek_frames(self.pending, packet).unwrap_or(0);
                    let empty =
                        used * 4 < packet.len() && self.ring.state() == StreamState::Running;
                    if empty && !self.starved {
                        self.ring.note_underrun();
                    }
                    self.starved = empty;
                }
            })?;
            self.sizes[(self.head + self.queued) % 32] = used;
            self.pending += used;
            self.queued += 1;
        }
        Ok(())
    }
}
