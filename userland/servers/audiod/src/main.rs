// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD audio server (`audio:` scheme).
//!
//! A configured hardware sink must attach before the audio scheme is published.
//! The deterministic null sink is used by test profiles without a device.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use audiod::mixer::{DeviceSink, Mixer, PERIOD_FRAMES};
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, map, prot};
    use raven_proto_audio::ring::{RingHeader, RingLayout, RingProducer};
    use raven_proto_audio::settings::{
        COMP_BYTES, Compressor, EQ_BYTES, Equaliser, MAX_SETTINGS, Settings,
    };
    use raven_proto_audio::{Call, StreamRequest, StreamResponse, StreamState};
    use raven_proto_fs::{S_IFCHR, Stat};
    use raven_rt::spawn::{RtSys, Sys};
    use raven_rt::sync::Mutex;
    use raven_rt::{entry, map_mmio_mut, thread};
    use raven_scheme::{
        CallReply, Client, Completer, Ctx, Handler, HandlerError, HandlerResult, Opened, Server,
    };

    entry!(main);

    /// The only device served in the first gate.
    const DEVICE: &str = "out0";
    /// The driver ring mapping used by the HDA sink (the driver initialises the header).
    const DRIVER_RING_BYTES: usize = 32 * 1024;
    /// One device period at 48 kHz; the pump thread uses this to pace the sink.
    const DEVICE_PERIOD_NS: u64 = 10_000_000;

    static MIXER: Mutex<Option<Mixer>> = Mutex::new(None);
    static SINK: Mutex<Option<HdaSink>> = Mutex::new(None);
    static SINK_PATH: Mutex<Option<alloc::string::String>> = Mutex::new(None);
    static PREFERRED: AtomicU64 = AtomicU64::new(0);
    static PROFILES: Mutex<Settings> = Mutex::new(Settings::INITIAL);
    static ACTIVE: AtomicU64 = AtomicU64::new(0);
    static PREVIEW: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    static AVAILABLE: AtomicU64 = AtomicU64::new(0);
    static NAME: Mutex<[u8; 96]> = Mutex::new([0; 96]);

    fn usb_id() -> Option<u64> {
        let client = Client::new();
        let file = client.open("usbpcm:status", 1).ok()?;
        // A microphone status record starts with an identity too. Reject
        // longer records, including on hosts with the older split dispatch.
        let mut bytes = [0; 104];
        let reply = client.read(file, 0, &mut bytes);
        let _ = client.close(file);
        match reply {
            Ok(8 | 104) => {
                NAME.lock().copy_from_slice(&bytes[8..]);
                Some(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
            }
            // A foreign record gives no evidence of removal. Keep the last
            // observation until the next poll; a failed open/read clears it.
            Ok(21) => Some(AVAILABLE.load(Ordering::Acquire)),
            _ => None,
        }
    }

    // Keep discovery IPC off the mixer pump. A missing preferred USB
    // function falls back to the configured native sink.
    fn watch_outputs(_: usize) {
        let mut active = 0;
        loop {
            let id = usb_id().unwrap_or(0);
            AVAILABLE.store(id, Ordering::Release);
            let target = PREVIEW
                .lock()
                .map_or_else(|| PREFERRED.load(Ordering::Acquire), |(_, id)| id);
            let desired = if id == target { id } else { 0 };
            if active != desired {
                let path = if desired == 0 {
                    "vcaudio:out0"
                } else {
                    "usbpcm:out0"
                };
                if let Ok(device) = HdaSink::open(path) {
                    let mut guard = SINK.lock();
                    with_mixer(|m| {
                        let mut profiles = PROFILES.lock();
                        let _ = profiles.set(active, m.committed_levels());
                        let _ = m.switch_output(active, desired, &profiles);
                        ACTIVE.store(desired, Ordering::Release);
                    });
                    *guard = Some(device);
                    *SINK_PATH.lock() = Some(path.into());
                    active = desired;
                    raven_rt::console_println!("audiod: {path} selected");
                }
            }
            if raven_rt::nanosleep(250_000_000).is_err() {
                return;
            }
        }
    }

    struct HdaSink {
        buttons: [u8; 2],
        usb: bool,
        address: usize,
        producer: RingProducer<'static>,
        block_device: bool,
    }

    impl HdaSink {
        // The analogue driver may have stopped AUDS after the last drain.
        // Publish PCM and ring state before notifying it, once per start.
        fn resume_analogue(&self) -> Result<(), Errno> {
            let client = Client::new();
            let file = client.open_flags("vcaudio:resume", raven_proto_fs::OpenFlags::WRITE)?;
            let result = client.write(file, 0, &[1]);
            let _ = client.close(file);
            match result? {
                1 => Ok(()),
                _ => Err(Errno::EIO),
            }
        }

        fn open(path: &str) -> Result<Self, Errno> {
            let client = Client::new();
            let handle = client.open_flags(path, raven_proto_fs::OpenFlags::READ_WRITE)?;
            let mapped = if path.starts_with("usbpcm:") {
                raven_rt::sys::map_shared_ring(handle, DRIVER_RING_BYTES)
            } else {
                map_mmio_mut(handle, DRIVER_RING_BYTES)
            };
            let _ = raven_rt::handle_close(handle);
            let region = mapped?;
            let address = region.as_ptr() as usize;
            let header = RingHeader::read_from(region).map_err(|_| Errno::EINVAL)?;
            let layout =
                RingLayout::from_header(&header, region.len()).map_err(|_| Errno::EINVAL)?;
            let format = header.format();
            if format.rate != 48_000
                || format.channels != 2
                || format.sample != raven_proto_audio::SampleFormat::S16Le
                || header.period_frames != PERIOD_FRAMES
                || header.period_count != 17
            {
                return Err(Errno::EOPNOTSUPP);
            }
            let producer = RingProducer::new(region, layout).map_err(|_| Errno::EINVAL)?;
            Ok(Self {
                buttons: if path.starts_with("usbpcm:") {
                    producer.volume_events()
                } else {
                    [0; 2]
                },
                usb: path.starts_with("usbpcm:"),
                address,
                producer,
                block_device: path == "vcaudio:out0" || path.starts_with("usbpcm:"),
            })
        }
    }

    impl Drop for HdaSink {
        fn drop(&mut self) {
            self.producer.stop();
            let _ = raven_rt::sys::unmap(Handle::SELF_PROC, self.address, DRIVER_RING_BYTES);
        }
    }

    impl DeviceSink for HdaSink {
        fn write(&mut self, period: &[i16]) -> Result<(), Errno> {
            let mut bytes = alloc::vec::Vec::with_capacity(period.len().saturating_mul(2));
            for sample in period {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            if self.producer.state() == StreamState::Stopped && !self.block_device {
                self.producer.start();
            }
            match self.producer.write(&bytes) {
                Ok(frames) if frames == period.len() / 2 => Ok(()),
                _ => Err(Errno::EIO),
            }
        }

        fn position_frames(&self) -> u64 {
            self.producer.position_frames()
        }

        fn underruns(&self) -> u32 {
            self.producer.underruns()
        }

        fn idle(&mut self) {
            if self.producer.available_frames() == 0
                && self.producer.state() != StreamState::Stopped
            {
                if self.block_device {
                    // Report once per idle transition, outside the refill path.
                    raven_rt::console_println!(
                        "audiod: {} completed={} frames, cumulative underruns={}",
                        if SINK_PATH.lock().as_deref() == Some("vcaudio:out0") {
                            "vcaudio"
                        } else {
                            "usbpcm"
                        },
                        self.producer.read_index(),
                        self.producer.underruns()
                    );
                }
                self.producer.stop();
                raven_rt::console_println!("audiod: sink idle");
            }
        }
    }

    fn pump(_argument: usize) {
        loop {
            if raven_rt::nanosleep(DEVICE_PERIOD_NS).is_err() {
                return;
            }
            let mut sink = SINK.lock();
            if sink.is_none() {
                let path = {
                    let guard = SINK_PATH.lock();
                    guard.as_ref().cloned()
                };
                let Some(path) = path else {
                    continue;
                };
                match HdaSink::open(&path) {
                    Ok(device) => {
                        *sink = Some(device);
                        with_mixer(|mixer| mixer.set_auto_pump(false));
                        raven_rt::console_println!("audiod: {path} connected");
                    }
                    Err(_) => continue,
                }
            }
            let Some(device) = sink.as_mut() else {
                continue;
            };
            let mut resume = false;
            let result = with_mixer(|mixer| {
                if device.usb {
                    let current = device.producer.volume_events();
                    if current != device.buttons {
                        mixer.volume_buttons(
                            current[0].wrapping_sub(device.buttons[0]) as i8,
                            current[1] != device.buttons[1],
                        );
                        device.buttons = current;
                    }
                }
                let [level, mute] = mixer.master();
                mixer.confirmed_gain(if device.usb {
                    device.producer.hardware_gain(level, mute != 0)
                } else {
                    None
                });
                if device.block_device {
                    let queued = device.producer.available_frames();
                    let stopped = device.producer.state() == StreamState::Stopped;
                    let count = mixer.pump_block_device(device, queued)?;
                    if !mixer.has_live_source() {
                        if device.producer.state() == StreamState::Running || count > 0 {
                            device.producer.drain();
                        }
                    } else if count > 0 && device.producer.state() != StreamState::Running {
                        device.producer.start();
                    }
                    resume = !device.usb && stopped && (count > 0 || queued > 0);
                    if resume && count == 0 {
                        // Finish an existing tail after reconnect or output change.
                        device.producer.drain();
                    }
                    Ok(count)
                } else {
                    mixer.pump_device(device)
                }
            })
            .and_then(|count| {
                if resume {
                    device.resume_analogue()?;
                }
                Ok(count)
            });
            match result {
                Ok(0) => device.idle(),
                Ok(_) => {}
                Err(_) => {
                    let _ = sink.take();
                    with_mixer(|mixer| mixer.set_auto_pump(false));
                    raven_rt::console_eprintln!("audiod: hardware sink stopped");
                }
            }
        }
    }

    fn with_mixer<R>(function: impl FnOnce(&mut Mixer) -> R) -> R {
        let mut guard = MIXER.lock();
        let mixer = guard.get_or_insert_with(Mixer::new);
        function(mixer)
    }

    /// Map a client memory object with `MAP_SHARED` so both sides see the ring indices.
    fn map_shared(handle: Handle, len: usize) -> Result<&'static mut [u8], Errno> {
        if len == 0 || !len.is_multiple_of(4096) {
            return Err(Errno::EINVAL);
        }
        let mut sys = RtSys;
        let flags = map::pack(prot::READ | prot::WRITE, map::SHARED);
        let address = sys.map(Handle::SELF_PROC, handle, 0, 0, len, flags)?;
        // SAFETY: `MAP_SHARED` mapped a readable/writable region of `len` bytes at `address` in
        // this process; the mapping lives until process exit and this is the only alias the
        // server creates for the client ring.
        Ok(unsafe { core::slice::from_raw_parts_mut(address as *mut u8, len) })
    }

    const MASTER: u64 = 1 << 63;

    struct Drain {
        file: u64,
        token: u64,
        target: Option<(usize, u64)>,
        deadline: u64,
        written: usize,
        close: bool,
    }

    fn now_ms() -> Result<u64, Errno> {
        let t = raven_rt::clock_get(raven_abi::types::clock::MONOTONIC)?;
        Ok(t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000)
    }

    impl Drain {
        fn ready(&mut self) -> Result<bool, Errno> {
            if now_ms()? >= self.deadline {
                return Err(Errno::EIO);
            }
            if with_mixer(|m| m.view(self.file))?.state != StreamState::Stopped {
                return Ok(false);
            }
            let sink = SINK.lock();
            let Some(device) = sink.as_ref().filter(|s| s.block_device) else {
                return Ok(true);
            };
            let (address, end) = *self
                .target
                .get_or_insert_with(|| (device.address, device.producer.write_index()));
            Ok(device.address != address
                || device.producer.read_index().wrapping_sub(end) < (1 << 63))
        }
    }

    // RECV has no timeout on hardware. Check fences independently of new
    // client traffic, without doing reply IPC on the device pump.
    static PENDING: Mutex<alloc::vec::Vec<Drain>> = Mutex::new(alloc::vec::Vec::new());
    static WAKE: AtomicU32 = AtomicU32::new(0);
    static REPLIES: Mutex<Option<Completer>> = Mutex::new(None);

    fn finish_drains(_: usize) {
        let replies = REPLIES.lock().take().unwrap();
        let mut active = alloc::vec::Vec::new();
        loop {
            WAKE.store(0, Ordering::Release);
            active.append(&mut PENDING.lock());
            if active.is_empty() {
                let _ = raven_rt::futex_wait(&WAKE, 0, None);
                continue;
            }
            active.retain_mut(|drain| {
                let mut result = match drain.ready() {
                    Ok(false) => return true,
                    Ok(true) => Ok(drain.written),
                    Err(e) => Err(e),
                };
                if drain.close {
                    result = result.and(with_mixer(|m| m.close(drain.file)).map(|_| 0));
                }
                let _ = replies.complete(drain.token, result);
                false
            });
            if !active.is_empty() {
                let _ = raven_rt::nanosleep(DEVICE_PERIOD_NS);
            }
        }
    }

    const INPUT: u64 = MASTER - 1;
    const MIC: u64 = MASTER - 2;
    struct AudioHandler {
        drains: alloc::vec::Vec<Drain>,
        input: Option<Handle>,
        gain: u8,
        muted: bool,
        next_control: u64,
    }

    impl AudioHandler {
        // Encode into the captured response before deferring. Only the
        // scheme token and frame fence survive the dispatch call.
        fn drain(&mut self, file: u64, ctx: &Ctx, written: usize, close: bool) -> HandlerError {
            match now_ms() {
                Ok(now) => {
                    self.drains.push(Drain {
                        file,
                        token: ctx.token,
                        target: None,
                        deadline: now + 3000,
                        written,
                        close,
                    });
                    HandlerError::Defer(ctx.token)
                }
                Err(e) => {
                    if close {
                        let _ = with_mixer(|m| m.close(file));
                    }
                    e.into()
                }
            }
        }
    }

    impl Handler for AudioHandler {
        fn open(
            &mut self,
            path: &str,
            _flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            if path.is_empty() {
                // svcd's scheme readiness probe opens `audio:` with no path.
                return Ok(Opened::File(0));
            }
            if path == "master" {
                let id = self.next_control;
                self.next_control = id.checked_add(1).ok_or(Errno::EBUSY)?;
                return Ok(Opened::File(id));
            }
            if path == "mic" {
                return Ok(Opened::File(MIC));
            }
            if path == "in0" {
                if self.input.is_some() {
                    return Err(Errno::EBUSY.into());
                }
                self.input = Some(Client::new().open("usbpcm:in0", 1)?);
                return Ok(Opened::File(INPUT));
            }
            if path == "dsp" {
                return Ok(Opened::File(with_mixer(Mixer::open_dsp)));
            }
            if path != DEVICE {
                return Err(Errno::ENOENT.into());
            }
            let id = with_mixer(Mixer::open);
            Ok(Opened::File(id))
        }

        fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            if file == MIC {
                let mut status = [0; 23];
                status[0] = self.gain;
                status[1] = u8::from(self.muted);
                let client = Client::new();
                let handle = client.open("usbpcm:mic", 1)?;
                let n = client.read(handle, 0, &mut status[2..]);
                let _ = client.close(handle);
                if n? != 21 {
                    return Err(Errno::EIO.into());
                }
                let bytes = &status[offset.min(23) as usize..];
                let len = buffer.len().min(bytes.len());
                buffer[..len].copy_from_slice(&bytes[..len]);
                return Ok(len);
            }
            if file == INPUT {
                let n = Client::new().read(self.input.ok_or(Errno::EBADF)?, 0, buffer)?;
                if self.muted {
                    buffer[..n].fill(0)
                } else if self.gain != 100 {
                    for pair in buffer[..n].chunks_exact_mut(2) {
                        let sample = i16::from_le_bytes([pair[0], pair[1]]);
                        pair.copy_from_slice(
                            &((i32::from(sample) * i32::from(self.gain) / 100) as i16)
                                .to_le_bytes(),
                        );
                    }
                }
                return Ok(n);
            }
            if file < MASTER {
                return Err(Errno::EBADF.into());
            }
            let [level, mute, left, right] = with_mixer(|mixer| mixer.levels());
            // The first two bytes remain the legacy master control. Output
            // identity is observed from the active sink, never persisted.
            let output = match SINK_PATH.lock().as_deref() {
                Some("vcaudio:out0") => 1,
                Some(path) if path.starts_with("usbpcm:") => 3,
                Some(_) => 2,
                None => 0,
            };
            let mut record = [0; 118];
            record[..5].copy_from_slice(&[level, mute, left, right, output]);
            record[5..13].copy_from_slice(&AVAILABLE.load(Ordering::Acquire).to_le_bytes());
            record[13..21].copy_from_slice(&PREFERRED.load(Ordering::Acquire).to_le_bytes());
            if buffer.len() > 21 {
                record[21..117].copy_from_slice(&*NAME.lock());
            }
            if buffer.len() > 117 {
                record[117] = with_mixer(|m| m.reduction_db());
            }
            let data = &record[offset.min(118) as usize..];
            let len = data.len().min(buffer.len());
            buffer[..len].copy_from_slice(&data[..len]);
            Ok(len)
        }

        fn write(&mut self, file: u64, _offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            if file == MIC {
                let [gain @ 0..=100, mute @ 0..=1] = buffer else {
                    return Err(Errno::EINVAL.into());
                };
                self.gain = *gain;
                self.muted = *mute != 0;
                return Ok(2);
            }
            if file == INPUT {
                return Err(Errno::EBADF.into());
            }
            if file >= MASTER {
                if let [b'D', data @ ..] = buffer
                    && data.len() >= 12
                {
                    let target = u64::from_le_bytes(data[..8].try_into().unwrap());
                    let next = Settings::decode(&data[8..]).ok_or(Errno::EINVAL)?;
                    if !next.entries().iter().any(|e| e.0 == target) {
                        return Err(Errno::EINVAL.into());
                    }
                    with_mixer(|m| {
                        *PROFILES.lock() = next;
                        PREFERRED.store(target, Ordering::Release);
                        m.install(&next, ACTIVE.load(Ordering::Acquire))
                    })?;
                    return Ok(buffer.len());
                }
                if let [b'R', id @ ..] = buffer
                    && id.len() == 8
                {
                    let id = u64::from_le_bytes(id.try_into().unwrap());
                    if id != 0 && id != AVAILABLE.load(Ordering::Acquire) {
                        return Err(Errno::ENODEV.into());
                    }
                    let mut preview = PREVIEW.lock();
                    if preview.is_some_and(|(owner, _)| owner != file) {
                        return Err(Errno::EBUSY.into());
                    }
                    *preview = Some((file, id));
                    return Ok(buffer.len());
                }
                if let [b'O', id @ ..] = buffer
                    && id.len() == 8
                {
                    PREFERRED.store(
                        u64::from_le_bytes(id.try_into().unwrap()),
                        Ordering::Release,
                    );
                    return Ok(buffer.len());
                }
                with_mixer(|mixer| match buffer {
                    [b'P', data @ ..] if data.len() == 4 + EQ_BYTES + COMP_BYTES => {
                        let eq = Equaliser::decode(&data[4..4 + EQ_BYTES]).ok_or(Errno::EINVAL)?;
                        let c = Compressor::decode(&data[4 + EQ_BYTES..]).ok_or(Errno::EINVAL)?;
                        mixer.preview_effects(file, &data[..4], eq, c)
                    }
                    [b'P', levels @ ..]
                        if levels.len() == 4 + raven_proto_audio::settings::EQ_BYTES =>
                    {
                        let eq = raven_proto_audio::settings::Equaliser::decode(&levels[4..])
                            .ok_or(Errno::EINVAL)?;
                        mixer.preview_profile(file, &levels[..4], eq)
                    }
                    [b'P', data @ ..] if matches!(data.len(), 2 | 4) => {
                        mixer.preview_master(file, data)
                    }
                    _ => mixer.set_master(buffer),
                })?;
                return Ok(buffer.len());
            }
            with_mixer(|mixer| {
                let written = mixer.write(file, buffer)?;
                mixer.pump_if_null();
                Ok(written)
            })
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            if let Some(body) = request.strip_prefix(b"OSS\0") {
                if body.len() != 8 || response.len() < 4 {
                    return Err(Errno::EINVAL.into());
                }
                let op = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                let arg = i32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let id = if file >= MASTER { u64::MAX } else { file };
                let value = with_mixer(|m| m.oss(id, op, arg))?;
                response[..4].copy_from_slice(&value.to_le_bytes());
                if op == 0x2000_5001 {
                    return Err(self.drain(file, ctx, 4, false));
                }
                return Ok(CallReply::new(4));
            }
            let decoded = match StreamRequest::decode(request) {
                Ok(decoded) => decoded,
                Err(_) => {
                    return reply(response, StreamResponse::Err(Errno::EINVAL)).map(CallReply::new);
                }
            };
            let answer = match decoded {
                StreamRequest::Open { .. } => StreamResponse::Err(Errno::EINVAL),
                StreamRequest::Write { data } => with_mixer(|mixer| {
                    let _ = mixer.write(file, data)?;
                    mixer.pump_if_null();
                    Ok::<StreamResponse, Errno>(StreamResponse::Ok)
                })
                .unwrap_or_else(StreamResponse::Err),
                StreamRequest::Call(Call::SetBuffer {
                    handle,
                    period_frames,
                    period_count,
                }) => {
                    let result = (|| -> Result<(), Errno> {
                        let format =
                            with_mixer(|mixer| mixer.stream(file).map(|stream| stream.format))?;
                        let frame_bytes = usize::from(format.bytes_per_frame());
                        let data = usize::try_from(period_frames)
                            .map_err(|_| Errno::EINVAL)?
                            .saturating_mul(usize::from(period_count))
                            .saturating_mul(frame_bytes);
                        let data_offset = (raven_proto_audio::ring::HEADER_LEN
                            .div_ceil(raven_proto_audio::ring::DATA_ALIGN))
                            * raven_proto_audio::ring::DATA_ALIGN;
                        let region = map_shared(handle, data_offset.saturating_add(data))?;
                        let result = with_mixer(|mixer| {
                            mixer.set_buffer(file, region, period_frames, period_count)
                        });
                        let _ = raven_rt::handle_close(handle);
                        result
                    })();
                    match result {
                        Ok(()) => StreamResponse::Ok,
                        Err(error) => StreamResponse::Err(error),
                    }
                }
                StreamRequest::Call(Call::Drain)
                    if SINK.lock().as_ref().is_some_and(|s| s.block_device) =>
                {
                    with_mixer(|m| m.call(file, Call::Drain))?;
                    let written = reply(response, StreamResponse::Ok)?;
                    return Err(self.drain(file, ctx, written, false));
                }
                StreamRequest::Call(call) => with_mixer(|mixer| match mixer.call(file, call) {
                    Ok(Some(status)) => Ok(StreamResponse::Status(status)),
                    Ok(None) => Ok(StreamResponse::Ok),
                    Err(error) => Err(error),
                })
                .unwrap_or_else(StreamResponse::Err),
            };
            reply(response, answer).map(CallReply::new)
        }

        fn close_with(&mut self, file: u64, ctx: &Ctx) -> HandlerResult<()> {
            if file == MIC {
                return Ok(());
            }
            if file == INPUT {
                Client::new().close(self.input.take().ok_or(Errno::EBADF)?)?;
                return Ok(());
            }
            if file >= MASTER {
                with_mixer(|m| m.release_preview(file));
                let mut preview = PREVIEW.lock();
                if preview.is_some_and(|(owner, _)| owner == file) {
                    *preview = None;
                }
                return Ok(());
            }
            if file == 0 {
                return Ok(());
            }
            if with_mixer(|m| m.stream(file).is_ok_and(|s| s.dsp)) {
                if let Err(e) = with_mixer(|m| m.oss(file, 0x2000_5001, 0)) {
                    let _ = with_mixer(|m| m.close(file));
                    return Err(e.into());
                }
                return Err(self.drain(file, ctx, 0, true));
            }
            with_mixer(|m| m.close(file)).map_err(Into::into)
        }

        fn fstat(&mut self, _file: u64) -> HandlerResult<Stat> {
            Ok(Stat {
                mode: S_IFCHR | 0o666,
                nlink: 1,
                ..Stat::default()
            })
        }
    }

    fn reply(response: &mut [u8], answer: StreamResponse) -> HandlerResult<usize> {
        match answer.encode(response) {
            Ok(length) => Ok(length),
            Err(_) => Err(Errno::EPROTO.into()),
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        match raven_rt::fs::open("file:/etc/audio.master", 0) {
            Ok(mut file) => {
                let mut record = [0; MAX_SETTINGS + 1];
                if let Some(settings) = file
                    .read(&mut record)
                    .ok()
                    .and_then(|n| Settings::decode(&record[..n]))
                {
                    *PROFILES.lock() = settings;
                    PREFERRED.store(settings.default_id, Ordering::Release);
                    let _ = with_mixer(|m| m.install(&settings, 0));
                } else {
                    raven_rt::console_eprintln!("audiod: invalid master settings, muted");
                    let _ = with_mixer(|m| m.set_master(&[0, 1]));
                }
            }
            Err(Errno::ENOENT) => {
                let _ = with_mixer(|m| m.set_master(&[85, 0, 100, 100]));
            }
            Err(_) => {
                raven_rt::console_eprintln!("audiod: cannot read master settings, muted");
                let _ = with_mixer(|m| m.set_master(&[0, 1]));
            }
        }
        let path = args.env_get("RAVEN_AUDIO_SINK");
        let mut sink_name = "null sink";
        let device = match audiod::connect_sink(path, HdaSink::open) {
            Ok(device) => device,
            Err(error) => {
                raven_rt::console_eprintln!(
                    "audiod: {path:?} unavailable: {}",
                    error.description()
                );
                return 1;
            }
        };
        if let Some(path) = path {
            *SINK_PATH.lock() = Some(alloc::string::String::from(path));
            with_mixer(|mixer| mixer.set_auto_pump(false));
            sink_name = if path == "vcaudio:out0" {
                "vcaudio sink"
            } else if path.starts_with("usbpcm:") {
                "USB sink"
            } else {
                "hda sink"
            };
            *SINK.lock() = device;
            if path == "vcaudio:out0" && thread::spawn(watch_outputs, 0, 64 * 1024).is_err() {
                raven_rt::console_eprintln!("audiod: USB discovery unavailable");
            }
            if let Err(error) = thread::spawn(pump, 0, 64 * 1024) {
                raven_rt::console_eprintln!("audiod: pump thread: {}", error.description());
                let _ = SINK.lock().take();
                return 1;
            }
        }
        let mut server = match Server::register("audio") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("audiod: {}", error.description());
                return 1;
            }
        };
        raven_rt::console_println!("audiod: ready ({sink_name}, {PERIOD_FRAMES} frames/period)");
        let mut handler = AudioHandler {
            drains: alloc::vec::Vec::new(),
            input: None,
            gain: 100,
            muted: false,
            next_control: MASTER,
        };
        *REPLIES.lock() = Some(server.completer());
        if thread::spawn(finish_drains, 0, 64 * 1024).is_err() {
            raven_rt::console_eprintln!("audiod: cannot start drain thread");
            return 1;
        }
        loop {
            if let Some(packet) = server.poll(None) {
                let _ = server.dispatch(packet, &mut handler);
            }
            // Dispatch must register the deferred token before publication.
            if !handler.drains.is_empty() {
                PENDING.lock().append(&mut handler.drains);
                WAKE.store(1, Ordering::Release);
                let _ = raven_rt::futex_wake(&WAKE, 1);
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
