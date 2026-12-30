// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Stream state and the integer mixer behind `audio:out0`.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_audio_core::format::{downmix_mono, mono_to_stereo};
use raven_audio_core::mix::{self, GAIN_UNITY};
use raven_audio_core::resample::resample_linear;
use raven_proto_audio::ring::{RingConsumer, RingHeader, RingLayout};
use raven_proto_audio::stream::{Call, Status, StreamState};
use raven_proto_audio::{Format, SampleFormat};

/// The device sample rate.
pub const DEVICE_RATE: u32 = 48_000;
/// The device channel count.
pub const DEVICE_CHANNELS: u8 = 2;
/// Frames per null-sink period (10 ms at 48 kHz).
pub const PERIOD_FRAMES: u32 = 480;
/// The per-stream buffer is bounded to two seconds at the stream rate.
pub const MAX_BUFFER_SECONDS: u32 = 2;

/// One stream as seen by `GET_STATUS` and the tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamView {
    /// Numeric stream id.
    pub id: u64,
    /// Stream format (rate, channels, S16LE).
    pub format: Format,
    /// Left volume in Q15.
    pub volume_left: u16,
    /// Right volume in Q15.
    pub volume_right: u16,
    /// State.
    pub state: StreamState,
    /// Frames consumed since the last START.
    pub position_frames: u64,
    /// Short periods since the stream was opened.
    pub underruns: u32,
    /// Buffered frames at the stream rate.
    pub buffered_frames: usize,
}

/// One client stream.
pub struct Stream {
    /// OSS playback begins with the first write.
    pub dsp: bool,
    /// Numeric id (assigned by [`Mixer::open`]).
    pub id: u64,
    /// Format selected by `SET_FORMAT`.
    pub format: Format,
    /// Left volume in Q15.
    pub volume_left: u16,
    /// Right volume in Q15.
    pub volume_right: u16,
    /// Playback state.
    pub state: StreamState,
    /// Frames consumed since the last START.
    pub position_frames: u64,
    /// Short periods.
    pub underruns: u32,
    samples: VecDeque<i16>,
    ring: Option<RingConsumer<'static>>,
}

impl Stream {
    fn new(id: u64) -> Self {
        Self {
            id,
            dsp: false,
            format: Format {
                rate: DEVICE_RATE,
                channels: DEVICE_CHANNELS,
                sample: SampleFormat::S16Le,
            },
            volume_left: GAIN_UNITY,
            volume_right: GAIN_UNITY,
            state: StreamState::Stopped,
            position_frames: 0,
            underruns: 0,
            samples: VecDeque::new(),
            ring: None,
        }
    }

    /// A snapshot for status and tests.
    #[must_use]
    pub fn view(&self) -> StreamView {
        if let Some(ring) = &self.ring {
            return StreamView {
                id: self.id,
                format: self.format,
                volume_left: self.volume_left,
                volume_right: self.volume_right,
                state: self.state,
                position_frames: ring.position_frames(),
                underruns: ring.underruns(),
                buffered_frames: ring.available_frames() as usize,
            };
        }
        StreamView {
            id: self.id,
            format: self.format,
            volume_left: self.volume_left,
            volume_right: self.volume_right,
            state: self.state,
            position_frames: self.position_frames,
            underruns: self.underruns,
            buffered_frames: self.buffered_frames(),
        }
    }

    /// Buffered frames at the stream rate.
    #[must_use]
    pub fn buffered_frames(&self) -> usize {
        let channels = usize::from(self.format.channels.max(1));
        self.samples.len() / channels
    }

    fn max_samples(&self) -> usize {
        let frames = usize::try_from(self.format.rate)
            .unwrap_or(usize::MAX / 2)
            .saturating_mul(MAX_BUFFER_SECONDS as usize);
        frames.saturating_mul(usize::from(self.format.channels.max(1)))
    }

    fn in_frames_for(&self, out_frames: usize) -> usize {
        if out_frames == 0 {
            return 0;
        }
        let scaled = (out_frames as u128).saturating_mul(u128::from(self.format.rate));
        let frames = scaled.saturating_add(u128::from(DEVICE_RATE).saturating_sub(1))
            / u128::from(DEVICE_RATE);
        usize::try_from(frames).unwrap_or(usize::MAX).max(1)
    }

    /// Append PCM bytes; returns the number of bytes accepted (even).
    pub fn write(&mut self, bytes: &[u8]) -> usize {
        let channels = usize::from(self.format.channels.max(1));
        let max_samples = self.max_samples();
        let free = max_samples.saturating_sub(self.samples.len());
        let free_frames = free / channels;
        let requested_frames = bytes.len() / (channels * 2);
        let frames = requested_frames.min(free_frames);
        for chunk in bytes.chunks_exact(2).take(frames.saturating_mul(channels)) {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
            self.samples.push_back(sample);
        }
        frames.saturating_mul(channels).saturating_mul(2)
    }

    /// Pull `out.len()/2` stereo frames, applying volume and channel conversion.
    ///
    /// A short stream contributes silence after its buffered frames. `draining` marks the final
    /// partial period of `DRAIN`: it is not an underrun.
    fn pull_stereo(&mut self, out: &mut [i16], draining: bool) -> bool {
        out.fill(0);
        let out_frames = out.len() / 2;
        if out_frames == 0 {
            return false;
        }
        let channels = usize::from(self.format.channels.max(1));
        let in_frames = self.in_frames_for(out_frames);
        let available = self.buffered_frames();
        let short = available < in_frames;
        let use_frames = available.min(in_frames);
        if short && !draining {
            self.underruns = self.underruns.saturating_add(1);
            self.state = StreamState::Underrun;
        }
        let mut input: Vec<i16> = Vec::with_capacity(in_frames.saturating_mul(channels));
        for _ in 0..use_frames.saturating_mul(channels) {
            input.push(self.samples.pop_front().unwrap_or(0));
        }
        input.resize(in_frames.saturating_mul(channels), 0);
        let resampled = if self.format.rate == DEVICE_RATE {
            input
        } else {
            resample_linear(
                &input,
                self.format.channels.max(1),
                self.format.rate,
                DEVICE_RATE,
            )
            .unwrap_or_else(|| vec![0i16; out.len()])
        };
        let stereo_frames = resampled.len() / channels;
        match channels {
            2 => {
                let count = stereo_frames.min(out_frames).saturating_mul(2);
                if let Some(target) = out.get_mut(..count)
                    && let Some(source) = resampled.get(..count)
                {
                    target.copy_from_slice(source);
                }
            }
            1 => {
                let count = mono_to_stereo(resampled.get(..stereo_frames).unwrap_or(&[]), out);
                let _ = count;
            }
            _ => {
                let mut mono = vec![0i16; stereo_frames];
                let count = downmix_mono(
                    resampled
                        .get(..stereo_frames.saturating_mul(channels))
                        .unwrap_or(&[]),
                    self.format.channels.max(1),
                    &mut mono,
                );
                let _ = mono_to_stereo(mono.get(..count).unwrap_or(&[]), out);
            }
        }
        for frame in out.chunks_exact_mut(2) {
            let left =
                (i64::from(frame[0]) * i64::from(self.volume_left.clamp(0, GAIN_UNITY))) >> 15;
            let right =
                (i64::from(frame[1]) * i64::from(self.volume_right.clamp(0, GAIN_UNITY))) >> 15;
            frame[0] = clamp_i16(left);
            frame[1] = clamp_i16(right);
        }
        if !short && self.state == StreamState::Underrun {
            self.state = StreamState::Running;
        }
        if draining && self.samples.is_empty() {
            self.state = StreamState::Stopped;
        }
        short
    }
}

fn clamp_i16(value: i64) -> i16 {
    if value > i64::from(i16::MAX) {
        i16::MAX
    } else if value < i64::from(i16::MIN) {
        i16::MIN
    } else {
        value as i16
    }
}

/// The device clock and publisher for a ring sink.
pub trait DeviceSink {
    /// Publish one or more complete stereo periods in a single write.
    fn write(&mut self, period: &[i16]) -> Result<(), Errno>;
    /// Frames played by the device since it was opened.
    fn position_frames(&self) -> u64;
    /// Periods the device could not fill.
    fn underruns(&self) -> u32;
    /// The mixer has no running stream; stop the device clock.
    fn idle(&mut self) {}
}

use crate::equaliser::Processor;
use raven_proto_audio::settings::{Compressor, Equaliser, Settings};

#[derive(Clone, Copy)]
struct Controls {
    levels: [u8; 4],
    eq: Equaliser,
    compressor: Compressor,
}

/// The `audio:out0` device state.
pub struct Mixer {
    master: [u8; 4],
    hardware_gain: Option<u8>,
    eq: Processor,
    preview: Option<(u64, Controls)>,
    suspended_preview: Option<(u64, u64, Controls)>,
    streams: BTreeMap<u64, Stream>,
    next_id: u64,
    auto_pump: bool,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    /// A mixer with no streams.
    #[must_use]
    pub fn new() -> Self {
        Self {
            streams: BTreeMap::new(),
            master: [100, 0, 100, 100],
            hardware_gain: None,
            eq: Processor::new(),
            preview: None,
            suspended_preview: None,
            next_id: 1,
            auto_pump: true,
        }
    }

    /// `audio:master` contains a percentage and an independent mute flag.
    pub fn master(&self) -> [u8; 2] {
        [self.master[0], self.master[1]]
    }

    /// Master percentage, mute flag, left and right channel percentages.
    pub fn levels(&self) -> [u8; 4] {
        self.master
    }

    /// A temporary Setup preview must never overwrite a device's runtime profile.
    pub fn committed_levels(&self) -> [u8; 4] {
        self.preview
            .map_or(self.master, |(_, original)| original.levels)
    }

    fn controls(&self) -> Controls {
        Controls {
            levels: self.master,
            eq: self.eq.profile,
            compressor: self.eq.compressor,
        }
    }

    /// Current stereo gain reduction in dB, excluding the peak limiter.
    pub fn reduction_db(&self) -> u8 {
        if self
            .streams
            .values()
            .any(|s| matches!(s.state, StreamState::Running | StreamState::Draining))
        {
            self.eq.reduction_db()
        } else {
            0
        }
    }

    /// Activate a committed profile for the current sink.
    pub fn install(&mut self, settings: &Settings, id: u64) -> Result<(), Errno> {
        self.set_master(&settings.get(id))?;
        self.eq.set(settings.equaliser(id));
        self.eq.set_compressor(settings.compressor(id));
        Ok(())
    }

    /// Keep a live preview with its device while using the fallback sink.
    /// Closing its file cancels it even while the device is absent.
    pub fn switch_output(&mut self, from: u64, to: u64, settings: &Settings) -> Result<(), Errno> {
        let pending = self
            .preview
            .map(|(owner, _)| (from, owner, self.controls()))
            .or(self.suspended_preview);
        self.install(settings, to)?;
        self.eq.reset_history();
        if let Some((id, owner, edits)) = pending {
            if id == to {
                self.preview_effects(owner, &edits.levels, edits.eq, edits.compressor)?;
            } else {
                self.suspended_preview = pending;
            }
        }
        Ok(())
    }

    /// Consumer Control buttons adjust runtime gain in five percentage
    /// point steps. Leave channel trims and any preview lease intact.
    pub fn volume_buttons(&mut self, steps: i8, toggle: bool) {
        self.master[0] = (i16::from(self.master[0]) + 5 * i16::from(steps)).clamp(0, 100) as u8;
        self.master[1] ^= u8::from(toggle);
    }

    /// Reject malformed records without changing the last valid settings.
    pub fn set_master(&mut self, data: &[u8]) -> Result<(), Errno> {
        self.master = match *data {
            [level @ 0..=100, muted @ 0..=1] => {
                let [_, _, left, right] = self.master;
                [level, muted, left, right]
            }
            [
                level @ 0..=100,
                muted @ 0..=1,
                left @ 0..=100,
                right @ 0..=100,
            ] => [level, muted, left, right],
            _ => return Err(Errno::EINVAL),
        };
        self.preview = None;
        self.suspended_preview = None;
        Ok(())
    }

    /// Keep the original gain until this controller closes or a normal write commits.
    pub fn preview_master(&mut self, owner: u64, data: &[u8]) -> Result<(), Errno> {
        self.preview_profile(owner, data, self.eq.profile)
    }

    /// Preview both stages under the same mixer-file lease.
    pub fn preview_profile(&mut self, owner: u64, data: &[u8], eq: Equaliser) -> Result<(), Errno> {
        self.preview_effects(owner, data, eq, self.eq.compressor)
    }

    /// Validate the complete preview before changing any mixer control.
    pub fn preview_effects(
        &mut self,
        owner: u64,
        data: &[u8],
        eq: Equaliser,
        c: Compressor,
    ) -> Result<(), Errno> {
        let (current, original) = self.preview.unwrap_or((owner, self.controls()));
        if current != owner {
            return Err(Errno::EBUSY);
        }
        let eq = Equaliser::decode(&eq.encode()).ok_or(Errno::EINVAL)?;
        if !c.valid() {
            return Err(Errno::EINVAL);
        }
        self.set_master(data)?;
        self.eq.set(eq);
        self.eq.set_compressor(c);
        self.preview = Some((owner, original));
        Ok(())
    }

    /// A disconnected controller cannot leave a preview active.
    pub fn release_preview(&mut self, owner: u64) {
        if self
            .suspended_preview
            .is_some_and(|(_, file, _)| file == owner)
        {
            self.suspended_preview = None;
        }
        if let Some((current, original)) = self.preview
            && current == owner
        {
            self.master = original.levels;
            self.eq.set(original.eq);
            self.eq.set_compressor(original.compressor);
            self.preview = None;
        }
    }

    /// Keep software attenuation until the active sink confirms the level.
    pub fn confirmed_gain(&mut self, level: Option<u8>) {
        self.hardware_gain = level;
    }

    fn apply_master(&mut self, out: &mut [i16]) {
        self.eq.process(out);
        let [level, mute, left, right] = self.master;
        if mute != 0 || level == 0 {
            out.fill(0);
            return;
        }
        let level = if self.hardware_gain == Some(level) {
            100
        } else {
            level
        };
        let gain = [left, right].map(|v| i32::from(v) * i32::from(level));
        if gain == [10000, 10000] {
            return;
        }
        for (i, sample) in out.iter_mut().enumerate() {
            // S16 times 100² fits i32. Round only once, towards zero.
            *sample = (i32::from(*sample) * gain[i % 2] / 10000) as i16;
        }
    }

    /// Enable or disable the null-sink pull-on-write behaviour.
    ///
    /// The null sink pulls a period whenever a producer writes; a real device sink (the HDA pump
    /// thread) is the clock instead, so the write path must leave the samples buffered.
    pub fn set_auto_pump(&mut self, enabled: bool) {
        self.auto_pump = enabled;
    }

    /// Whether writes pull a null-sink period.
    #[must_use]
    pub fn auto_pump(&self) -> bool {
        self.auto_pump
    }

    /// Open a stream on the null sink.
    pub fn open(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.streams.insert(id, Stream::new(id));
        id
    }

    /// Open an OSS stream with the same buffering and conversion as native clients.
    pub fn open_dsp(&mut self) -> u64 {
        let id = self.open();
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.dsp = true;
        }
        id
    }

    /// OSS integer requests from sys/soundcard.h. Only master gain and S16LE playback.
    pub fn oss(&mut self, id: u64, request: u32, arg: i32) -> Result<i32, Errno> {
        if id != u64::MAX && !self.stream(id)?.dsp {
            return Err(Errno::ENOTTY);
        }
        match request {
            0x4004_4dfe => return Ok(1), // SOUND_MASK_VOLUME
            0xc004_4d00 | 0x4004_4d00 => {
                if request == 0xc004_4d00 {
                    let [l, r, _, _] = arg.to_le_bytes();
                    let (l, r) = (l.min(100), r.min(100));
                    if l == r {
                        self.set_master(&[l, 0, 100, 100])?;
                    } else {
                        self.set_master(&[100, 0, l, r])?;
                    }
                }
                let [level, mute, l, r] = self.levels();
                let effective = |v| i32::from(level) * i32::from(v) / 100;
                return Ok(if mute == 0 {
                    effective(l) | (effective(r) << 8)
                } else {
                    0
                });
            }
            _ if id == u64::MAX => return Err(Errno::ENOTTY),
            _ => {}
        }
        let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
        let mut format = stream.format;
        match request {
            0x2000_5000 => {
                stream.samples.clear();
                stream.state = StreamState::Stopped;
                return Ok(0);
            }
            0x2000_5001 => {
                if stream.state != StreamState::Stopped {
                    self.call(id, Call::Drain)?;
                }
                return Ok(0);
            }
            0x4004_500b | 0xc004_5005 => return Ok(16), // AFMT_S16_LE
            0xc004_5004 => return Ok(1920),             // one 48 kHz stereo period
            0xc004_5002 if arg == 0 => return Ok(format.rate as i32),
            0xc004_5002 => format.rate = u32::try_from(arg).map_err(|_| Errno::EINVAL)?,
            0xc004_5003 if (0..=1).contains(&arg) => format.channels = arg as u8 + 1,
            0xc004_5006 if (1..=2).contains(&arg) => format.channels = arg as u8,
            0xc004_5003 | 0xc004_5006 => return Err(Errno::EINVAL),
            _ => return Err(Errno::ENOTTY),
        }
        if !stream.samples.is_empty() {
            return Err(Errno::EBUSY);
        }
        self.call(id, Call::SetFormat { format })?;
        Ok(arg)
    }

    /// Close a stream.
    pub fn close(&mut self, id: u64) -> Result<(), Errno> {
        if self.streams.remove(&id).is_some() {
            if self.streams.is_empty() {
                self.eq.reset_history();
            }
            Ok(())
        } else {
            Err(Errno::EBADF)
        }
    }

    /// One stream, or `EBADF`.
    pub fn stream(&self, id: u64) -> Result<&Stream, Errno> {
        self.streams.get(&id).ok_or(Errno::EBADF)
    }

    /// A snapshot of one stream.
    pub fn view(&self, id: u64) -> Result<StreamView, Errno> {
        self.stream(id).map(Stream::view)
    }

    /// Attach a client PCM ring to a stream.
    ///
    /// The mapped region must be exactly the ring geometry for the stream format. The header is
    /// initialised by audiod; the client ring is then consumed by [`Self::pump_device`]. The null
    /// sink never calls this path, so its `SET_BUFFER` remains `EOPNOTSUPP`.
    pub fn set_buffer(
        &mut self,
        id: u64,
        region: &'static mut [u8],
        period_frames: u32,
        period_count: u16,
    ) -> Result<(), Errno> {
        let format = self.stream(id)?.format;
        if format.sample != SampleFormat::S16Le {
            return Err(Errno::EOPNOTSUPP);
        }
        if format.rate != DEVICE_RATE || format.channels != DEVICE_CHANNELS {
            return Err(Errno::EOPNOTSUPP);
        }
        let layout = RingLayout::new(region.len(), format, period_frames, period_count)
            .map_err(|_| Errno::EINVAL)?;
        let existing = RingHeader::read_from(region);
        let layout = match existing {
            Ok(header)
                if header.period_frames == period_frames
                    && header.period_count == period_count
                    && header.format() == format =>
            {
                RingLayout::from_header(&header, region.len()).map_err(|_| Errno::EINVAL)?
            }
            _ => {
                layout.write_header(region, 0).map_err(|_| Errno::EINVAL)?;
                layout
            }
        };
        let consumer = RingConsumer::new(region, layout).map_err(|_| Errno::EINVAL)?;
        let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
        stream.ring = Some(consumer);
        Ok(())
    }

    /// An ending block may intentionally contain fewer than four periods.
    pub fn has_live_source(&self) -> bool {
        self.streams
            .values()
            .any(|s| matches!(s.state, StreamState::Running | StreamState::Underrun))
    }

    /// VCHIQ can deliver two completions before the pump runs again. Keep
    /// two blocks ready in addition to the two in flight (16 of 17 periods).
    /// Publish a complete block at once so a callback cannot take a prefix.
    pub fn pump_block_device(
        &mut self,
        sink: &mut dyn DeviceSink,
        queued: u32,
    ) -> Result<u32, Errno> {
        const BLOCK: u32 = 4;
        let budget = (4 * BLOCK).saturating_sub(queued.div_ceil(PERIOD_FRAMES));
        let mut count = 0;
        while count < budget {
            let want = BLOCK.min(budget - count);
            let ready = |s: &Stream, periods: u32| {
                s.state == StreamState::Draining
                    || (matches!(s.state, StreamState::Running | StreamState::Underrun)
                        && s.ring.as_ref().map_or_else(
                            || {
                                s.buffered_frames()
                                    >= s.in_frames_for(PERIOD_FRAMES as usize) * periods as usize
                            },
                            // A small client ring must be consumed to let its producer progress.
                            |r| {
                                r.available_frames()
                                    >= (periods * r.period_frames()).min(r.capacity_frames())
                            },
                        ))
            };
            if !self.streams.values().any(|s| ready(s, want)) {
                break;
            }
            let mut block = Vec::with_capacity((want * PERIOD_FRAMES * 2) as usize);
            for _ in 0..want {
                if !self.streams.values().any(|s| ready(s, 1)) {
                    break;
                }
                let Some(period) = self.render_period()? else {
                    break;
                };
                block.extend_from_slice(&period);
                count += 1;
            }
            if block.is_empty() {
                break;
            }
            sink.write(&block)?;
        }
        Ok(count)
    }

    /// Mix one period from the attached client rings and copy streams into a device sink.
    ///
    /// A ring underrun contributes silence and is counted by the ring header. The sink is the
    /// device clock: one call publishes one period.
    pub fn pump_device(&mut self, sink: &mut dyn DeviceSink) -> Result<u32, Errno> {
        let Some(mixed) = self.render_period()? else {
            return Ok(0);
        };
        sink.write(&mixed)?;
        Ok(1)
    }

    fn render_period(&mut self) -> Result<Option<Vec<i16>>, Errno> {
        let period = PERIOD_FRAMES as usize;
        let mut mixed = vec![0i16; period * 2];
        let ids: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, stream)| {
                matches!(
                    stream.state,
                    StreamState::Running | StreamState::Underrun | StreamState::Draining
                )
            })
            .map(|(id, _)| *id)
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        let mut buffers: Vec<Vec<i16>> = Vec::new();
        for id in &ids {
            let Some(stream) = self.streams.get_mut(id) else {
                continue;
            };
            let mut buffer = vec![0i16; period * 2];
            if let Some(ring) = stream.ring.as_mut() {
                let frame_bytes = usize::from(ring.frame_bytes());
                let mut bytes = vec![0u8; period * frame_bytes];
                let result = if stream.state == StreamState::Draining {
                    let result = ring.read(&mut bytes);
                    if ring.available_frames() == 0 {
                        stream.state = StreamState::Stopped;
                    }
                    result
                } else {
                    ring.read_period(&mut bytes)
                };
                match result {
                    Ok(_) => {
                        for (index, pair) in bytes.chunks_exact(2).enumerate() {
                            if let Some(slot) = buffer.get_mut(index) {
                                *slot = i16::from_le_bytes([pair[0], pair[1]]);
                            }
                        }
                    }
                    Err(raven_proto_audio::RingError::Underrun) => {}
                    Err(_) => return Err(Errno::EIO),
                }
            } else {
                let draining = stream.state == StreamState::Draining;
                let _ = stream.pull_stereo(&mut buffer, draining);
                stream.position_frames = stream.position_frames.saturating_add(period as u64);
            }
            buffers.push(buffer);
        }
        let streams: Vec<mix::Stream<'_>> = buffers
            .iter()
            .map(|buffer| mix::Stream::new(buffer, GAIN_UNITY))
            .collect();
        mix::mix(&streams, &mut mixed);
        self.apply_master(&mut mixed);
        Ok(Some(mixed))
    }

    /// Append PCM to a stream. `EIO` once the stream is draining.
    pub fn write(&mut self, id: u64, bytes: &[u8]) -> Result<usize, Errno> {
        let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
        if stream.ring.is_some() {
            return Err(Errno::EOPNOTSUPP);
        }
        if stream.state == StreamState::Draining {
            return Err(Errno::EIO);
        }
        if stream.dsp
            && !bytes
                .len()
                .is_multiple_of(usize::from(stream.format.channels) * 2)
        {
            return Err(Errno::EINVAL);
        }
        let written = stream.write(bytes);
        if stream.dsp && !bytes.is_empty() {
            if written == 0 {
                return Err(Errno::EAGAIN);
            }
            stream.state = StreamState::Running;
        }
        Ok(written)
    }

    /// Apply one typed operation.
    pub fn call(&mut self, id: u64, call: Call) -> Result<Option<Status>, Errno> {
        call.check()?;
        match call {
            Call::SetFormat { format } => {
                if format.sample != SampleFormat::S16Le {
                    return Err(Errno::EOPNOTSUPP);
                }
                let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
                stream.format = format;
                stream.samples.clear();
                Ok(None)
            }
            Call::SetBuffer { .. } => Err(Errno::EOPNOTSUPP),
            Call::Start => {
                let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
                let has_ring = stream.ring.is_some();
                stream.state = StreamState::Running;
                if !has_ring {
                    stream.position_frames = 0;
                    if self.auto_pump {
                        self.pump();
                    }
                }
                Ok(None)
            }
            Call::Stop => {
                let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
                stream.state = StreamState::Stopped;
                Ok(None)
            }
            Call::Drain => {
                let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
                let has_ring = stream.ring.is_some();
                stream.state = StreamState::Draining;
                if !has_ring && self.auto_pump {
                    self.pump();
                }
                Ok(None)
            }
            Call::SetVolume { left, right } => {
                let stream = self.streams.get_mut(&id).ok_or(Errno::EBADF)?;
                stream.volume_left = left.min(GAIN_UNITY);
                stream.volume_right = right.min(GAIN_UNITY);
                Ok(None)
            }
            Call::GetStatus => {
                let stream = self.streams.get(&id).ok_or(Errno::EBADF)?;
                if let Some(ring) = &stream.ring {
                    Ok(Some(Status {
                        position_frames: ring.position_frames(),
                        underruns: ring.underruns(),
                        state: stream.state,
                    }))
                } else {
                    Ok(Some(Status {
                        position_frames: stream.position_frames,
                        underruns: stream.underruns,
                        state: stream.state,
                    }))
                }
            }
        }
    }

    /// Mix one period into `out` (stereo interleaved, `out.len()/2` frames).
    pub fn mix_period(&mut self, out: &mut [i16]) -> Result<(), Errno> {
        out.fill(0);
        let frames = out.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        let ids: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, stream)| {
                stream.ring.is_none()
                    && matches!(
                        stream.state,
                        StreamState::Running | StreamState::Underrun | StreamState::Draining
                    )
            })
            .map(|(id, _)| *id)
            .collect();
        let mut buffers: Vec<Vec<i16>> = Vec::new();
        for id in &ids {
            let Some(stream) = self.streams.get_mut(id) else {
                continue;
            };
            let draining = stream.state == StreamState::Draining;
            let mut buffer = vec![0i16; out.len()];
            let _ = stream.pull_stereo(&mut buffer, draining);
            stream.position_frames = stream.position_frames.saturating_add(frames as u64);
            buffers.push(buffer);
        }
        let streams: Vec<mix::Stream<'_>> = buffers
            .iter()
            .map(|buffer| mix::Stream::new(buffer, GAIN_UNITY))
            .collect();
        mix::mix(&streams, out);
        self.apply_master(out);
        for id in &ids {
            if let Some(stream) = self.streams.get_mut(id)
                && stream.state == StreamState::Draining
                && stream.samples.is_empty()
            {
                stream.state = StreamState::Stopped;
            }
        }
        Ok(())
    }

    /// Drain every running stream into the null sink while it has a full period.
    ///
    /// The null sink is pull-on-demand: a period is mixed only when every running stream has
    /// enough frames, so a cooperative client pair never underruns. Returns the periods mixed.
    pub fn pump(&mut self) -> u32 {
        let mut periods = 0u32;
        loop {
            let running: Vec<&Stream> = self
                .streams
                .values()
                .filter(|stream| {
                    matches!(stream.state, StreamState::Running | StreamState::Underrun)
                })
                .collect();
            let draining = self
                .streams
                .values()
                .any(|stream| stream.state == StreamState::Draining);
            if running.is_empty() && !draining {
                break;
            }
            let running_ready = running.iter().all(|stream| {
                stream.buffered_frames() >= stream.in_frames_for(PERIOD_FRAMES as usize)
            });
            if !running_ready {
                break;
            }
            let mut out = vec![0i16; PERIOD_FRAMES as usize * 2];
            let _ = self.mix_period(&mut out);
            periods = periods.saturating_add(1);
            if periods > 1_000_000 {
                break;
            }
            if self
                .streams
                .values()
                .all(|stream| stream.state == StreamState::Stopped)
            {
                break;
            }
        }
        periods
    }

    /// Pull null-sink periods only when no real device sink owns the clock.
    pub fn pump_if_null(&mut self) -> u32 {
        if self.auto_pump { self.pump() } else { 0 }
    }
}

#[test]
fn confirmed_hardware_gain_keeps_channel_balance_and_mute() {
    let mut m = Mixer::new();
    m.set_master(&[50, 0, 100, 50]).unwrap();
    for (ack, expected) in [
        (None, [500, 250]),
        (Some(49), [500, 250]),
        (Some(50), [1000, 500]),
    ] {
        m.confirmed_gain(ack);
        let mut frame = [1000; 2];
        m.apply_master(&mut frame);
        assert_eq!(frame, expected);
    }
    m.set_master(&[50, 1, 100, 50]).unwrap();
    let mut frame = [1000; 2];
    m.apply_master(&mut frame);
    assert_eq!(frame, [0; 2]);
}
