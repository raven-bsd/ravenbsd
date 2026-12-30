// SPDX-License-Identifier: BSD-3-Clause
//! Shared mixer memory is separate from controller DMA. Only the event
//! loop consumes PCM; the scheme thread never locks the controller.
use crate::streaming::Stream;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_audio::{
    Format, SampleFormat, StreamState,
    ring::{RingConsumer, RingLayout},
};
use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server};
use raven_xhci::{Controller, Seam, XhciError};

const SIZE: usize = 32768;
static ONLINE: AtomicBool = AtomicBool::new(false);
static ID: AtomicU64 = AtomicU64::new(0);
static NAME: raven_rt::sync::Mutex<[u8; 96]> = raven_rt::sync::Mutex::new([0; 96]);

/// Publish descriptor text separately from the opaque output identity.
pub fn set_name(name: Option<&str>) {
    let mut bytes = NAME.lock();
    bytes.fill(0);
    if let Some(name) = name.filter(|s| s.len() <= bytes.len()) {
        bytes[..name.len()].copy_from_slice(name.as_bytes());
    }
}
use crate::capture::device::Mic;
static RING: raven_rt::sync::Mutex<Option<Handle>> = raven_rt::sync::Mutex::new(None);
struct Output;
impl Handler for Output {
    fn close(&mut self, file: u64) -> HandlerResult<()> {
        Mic.close(file)
    }
    fn read(&mut self, file: u64, offset: u64, out: &mut [u8]) -> HandlerResult<usize> {
        if file >= 2 {
            return Mic.read(file, offset, out);
        }
        if file != 1 || !ONLINE.load(Ordering::Acquire) {
            return Err(Errno::ENOENT.into());
        }
        let mut record = [0; 104];
        record[..8].copy_from_slice(&ID.load(Ordering::Acquire).to_le_bytes());
        record[8..].copy_from_slice(&*NAME.lock());
        let data = &record[offset.min(104) as usize..];
        let n = data.len().min(out.len());
        out[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
    fn open(&mut self, path: &str, flags: u32, mode: u32, ctx: &Ctx) -> HandlerResult<Opened> {
        match path {
            "" => Ok(Opened::File(0)),
            "out0" if ONLINE.load(Ordering::Acquire) => {
                Ok(Opened::Attach(RING.lock().ok_or(Errno::ENODEV)?))
            }
            "mic" | "in0" => Mic.open(path, flags, mode, ctx),
            "status" if ONLINE.load(Ordering::Acquire) => Ok(Opened::File(1)),
            _ => Err(Errno::ENOENT.into()),
        }
    }
}
/// RECV is process-wide. One dispatcher owns playback and capture requests.
pub fn serve(_: usize) {
    match Server::register("usbpcm") {
        Ok(mut server) => server.run(&mut Output),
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
    /// Forward only descriptor-decoded consumer edges to the active mixer.
    pub fn volume_event(&mut self, delta: i8, mute: bool) {
        self.ring.volume_event(delta, mute);
    }
    pub fn controls<S: Seam>(
        &mut self,
        c: &mut Controller<S>,
        controls: &mut crate::feature::Controls,
    ) {
        if let Some((level, mute)) = self.ring.requested_gain() {
            self.ring.confirm_gain(controls.apply(c, level, mute));
        }
    }
    pub fn new(depth: usize, id: u64) -> Result<Self, Errno> {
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
        *RING.lock() = Some(h);
        ID.store(id, Ordering::Release);
        ONLINE.store(true, Ordering::Release);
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
        self.ring.confirm_gain(None);
        ONLINE.store(false, Ordering::Release);
        self.pending = 0;
        self.queued = 0;
        self.head = 0;
        self.starved = false;
        let _ = self
            .ring
            .complete_frames(self.ring.available_frames() as usize);
    }
    pub fn online(&mut self, id: u64) {
        ID.store(id, Ordering::Release);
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
