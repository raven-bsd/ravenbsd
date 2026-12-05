// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Recording fake-panel fixture for the Waveshare 7.5-inch UC8179 path.
//!
//! The fixture drives the real `ravenbsd_eink::Uc8179` encoder through a recording `Transport`
//! and `Delay`. It asserts the complete reset/power/panel-setting/frame/refresh/sleep byte
//! sequence, the command/data split, the 800x480 1-bit frame and the bounded BUSY wait. No SPI
//! device and no panel are opened; the real Pi 4 transport stays behind the same trait.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

use ravenbsd_eink::{
    CMD_BOOSTER_SOFT_START, CMD_DATA_START, CMD_DEEP_SLEEP, CMD_DISPLAY_REFRESH, CMD_LUT_BB,
    CMD_LUT_BW, CMD_LUT_VCOM, CMD_LUT_WB, CMD_LUT_WW, CMD_PANEL_SETTING, CMD_PLL_CONTROL,
    CMD_POWER_OFF, CMD_POWER_ON, CMD_POWER_SETTING, CMD_RESOLUTION, CMD_TCON, CMD_VCOM, Canvas,
    DEFAULT_FRAME_BYTES, Delay, Error, LUT_BB, LUT_BW, LUT_VCOM, LUT_WB, LUT_WW, MAX_BUSY_POLLS,
    POWER_ON_MS, REFRESH_MS, RESET_MS, Transport, Uc8179,
};

/// Bytes of a short command payload kept inline in the recording.
const HEAD_BYTES: usize = 44;
/// Transport events for the init, frame, refresh and sleep sequence.
const MAX_EVENTS: usize = 64;
/// Delay calls for the same sequence.
const MAX_DELAYS: usize = 1024;
/// Frame rows are 800 pixels at one bit per pixel.
const FRAME_WIDTH: usize = 800;
/// Frame height in pixels.
const FRAME_HEIGHT: usize = 480;
/// Expected frame length in bytes.
pub const FRAME_BYTES: usize = DEFAULT_FRAME_BYTES;
/// FNV-1a of the expected frame: first byte 0x7f (the single black pixel), then 0xff.
pub const FRAME_FNV: u64 = 0x4fd6_8f8f_8000_5825;
/// Serialized command+data bytes of the init sequence.
pub const INIT_BYTES: usize = 243;
/// FNV-1a of the serialized init sequence.
pub const INIT_FNV: u64 = 0x7e13_8404_d2d8_2b2d;

/// The expected init command/data pairs in encoder order.
///
/// The short arrays come from the UC8179 datasheet; the LUT arrays are the vendor tables the
/// encoder must send unchanged.
pub const INIT_SEQUENCE: &[(u8, &[u8])] = &[
    (CMD_PANEL_SETTING, &[0x1f, 0x0f]),
    (CMD_POWER_SETTING, &[0x07, 0x07, 0x3f, 0x3f]),
    (CMD_POWER_ON, &[]),
    (CMD_BOOSTER_SOFT_START, &[0x17, 0x17, 0x28, 0x17]),
    (CMD_PLL_CONTROL, &[0x3c]),
    (CMD_RESOLUTION, &[0x03, 0x20, 0x01, 0xe0]),
    (CMD_VCOM, &[0x11, 0x07]),
    (CMD_LUT_VCOM, &LUT_VCOM),
    (CMD_LUT_WW, &LUT_WW),
    (CMD_LUT_BW, &LUT_BW),
    (CMD_LUT_WB, &LUT_WB),
    (CMD_LUT_BB, &LUT_BB),
    (CMD_TCON, &[0x22]),
];

/// One recorded transport operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Reset line asserted or released.
    Reset(bool),
    /// One command byte.
    Command(u8),
    /// Command data: length, inline head, first/last byte and full FNV-1a.
    Data {
        /// Payload length in bytes.
        len: usize,
        /// First [`HEAD_BYTES`] bytes of the payload.
        head: [u8; HEAD_BYTES],
        /// First payload byte (zero for an empty payload).
        first: u8,
        /// Last payload byte (zero for an empty payload).
        last: u8,
        /// FNV-1a over the complete payload.
        fnv: u64,
    },
    /// One BUSY line read.
    Busy,
}

/// A recorded panel failure with the position and expected/actual shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The transport log overflowed or the encoder returned an unexpected error.
    Transport,
    /// The event at `index` had the wrong kind.
    Event {
        /// Event index.
        index: usize,
        /// Expected event kind.
        expected: &'static str,
        /// Actual event kind.
        actual: &'static str,
    },
    /// The command byte at `index` differed.
    Command {
        /// Event index.
        index: usize,
        /// Expected command byte.
        expected: u8,
        /// Actual command byte.
        actual: u8,
    },
    /// The data payload at `index` differed.
    Data {
        /// Event index.
        index: usize,
        /// Expected payload length.
        expected_len: usize,
        /// Actual payload length.
        actual_len: usize,
        /// First differing byte offset, or the common length.
        offset: usize,
    },
    /// The frame or init digest differed.
    Digest {
        /// Expected byte count.
        expected_len: usize,
        /// Actual byte count.
        actual_len: usize,
        /// Expected FNV-1a.
        expected_fnv: u64,
        /// Actual FNV-1a.
        actual_fnv: u64,
    },
    /// The BUSY wait was not bounded by `MAX_BUSY_POLLS`.
    Busy {
        /// Expected poll count.
        expected: u32,
        /// Actual poll count.
        actual: u32,
    },
}

/// Successful fixture measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// Number of commands in the init sequence.
    pub init_commands: usize,
    /// Serialized init bytes.
    pub init_bytes: usize,
    /// FNV-1a of the serialized init bytes.
    pub init_fnv: u64,
    /// Frame length in bytes.
    pub frame_bytes: usize,
    /// FNV-1a of the frame payload.
    pub frame_fnv: u64,
    /// BUSY reads before the bounded wait timed out.
    pub busy_polls: u32,
    /// Delays issued by the bounded wait.
    pub busy_delays: u32,
}

struct TransportLog {
    events: [Event; MAX_EVENTS],
    len: usize,
    busy_reads: u32,
}

impl TransportLog {
    const fn new() -> Self {
        Self {
            events: [Event::Busy; MAX_EVENTS],
            len: 0,
            busy_reads: 0,
        }
    }

    fn push(&mut self, event: Event) -> Result<(), Error> {
        match self.events.get_mut(self.len) {
            Some(slot) => {
                *slot = event;
                self.len += 1;
                Ok(())
            }
            None => Err(Error::Transport),
        }
    }

    fn busy(&mut self, record: bool) -> Result<(), Error> {
        self.busy_reads = self.busy_reads.saturating_add(1);
        if record {
            self.push(Event::Busy)
        } else {
            Ok(())
        }
    }

    fn get(&self, index: usize) -> Option<Event> {
        self.events.get(index).copied()
    }

    fn len(&self) -> usize {
        self.len
    }

    fn count_busy(&self) -> u32 {
        self.busy_reads
    }
}

struct RecordingTransport<'a> {
    log: &'a mut TransportLog,
    busy: bool,
    record_busy: bool,
}

impl Transport for RecordingTransport<'_> {
    fn reset(&mut self, asserted: bool) -> Result<(), Error> {
        self.log.push(Event::Reset(asserted))
    }

    fn command(&mut self, command: u8) -> Result<(), Error> {
        self.log.push(Event::Command(command))
    }

    fn data(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut head = [0u8; HEAD_BYTES];
        for (slot, byte) in head.iter_mut().zip(data.iter()) {
            *slot = *byte;
        }
        self.log.push(Event::Data {
            len: data.len(),
            head,
            first: data.first().copied().unwrap_or(0),
            last: data.last().copied().unwrap_or(0),
            fnv: fnv1a(data),
        })
    }

    fn busy(&mut self) -> Result<bool, Error> {
        self.log.busy(self.record_busy)?;
        Ok(self.busy)
    }
}

struct DelayLog {
    delays: [u32; MAX_DELAYS],
    len: usize,
}

impl DelayLog {
    const fn new() -> Self {
        Self {
            delays: [0; MAX_DELAYS],
            len: 0,
        }
    }

    fn push(&mut self, milliseconds: u32) {
        if let Some(slot) = self.delays.get_mut(self.len) {
            *slot = milliseconds;
            self.len += 1;
        }
    }

    fn get(&self, index: usize) -> Option<u32> {
        self.delays.get(index).copied()
    }

    fn len(&self) -> usize {
        self.len
    }
}

struct RecordingDelay<'a> {
    log: &'a mut DelayLog,
}

impl Delay for RecordingDelay<'_> {
    fn delay_ms(&mut self, milliseconds: u32) {
        self.log.push(milliseconds);
    }
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn event_name(event: Event) -> &'static str {
    match event {
        Event::Reset(_) => "reset",
        Event::Command(_) => "command",
        Event::Data { .. } => "data",
        Event::Busy => "busy",
    }
}

fn expect_reset(log: &TransportLog, index: usize, asserted: bool) -> Result<usize, Failure> {
    match log.get(index) {
        Some(Event::Reset(value)) if value == asserted => Ok(index + 1),
        Some(event) => Err(Failure::Event {
            index,
            expected: "reset",
            actual: event_name(event),
        }),
        None => Err(Failure::Event {
            index,
            expected: "reset",
            actual: "end",
        }),
    }
}

fn expect_command(log: &TransportLog, index: usize, command: u8) -> Result<usize, Failure> {
    match log.get(index) {
        Some(Event::Command(value)) if value == command => Ok(index + 1),
        Some(Event::Command(value)) => Err(Failure::Command {
            index,
            expected: command,
            actual: value,
        }),
        Some(event) => Err(Failure::Event {
            index,
            expected: "command",
            actual: event_name(event),
        }),
        None => Err(Failure::Event {
            index,
            expected: "command",
            actual: "end",
        }),
    }
}

fn expect_busy(log: &TransportLog, index: usize) -> Result<usize, Failure> {
    match log.get(index) {
        Some(Event::Busy) => Ok(index + 1),
        Some(event) => Err(Failure::Event {
            index,
            expected: "busy",
            actual: event_name(event),
        }),
        None => Err(Failure::Event {
            index,
            expected: "busy",
            actual: "end",
        }),
    }
}

fn expect_data(log: &TransportLog, index: usize, data: &[u8]) -> Result<usize, Failure> {
    match log.get(index) {
        Some(Event::Data { len, head, .. }) => {
            let common = len.min(data.len());
            let offset = head
                .iter()
                .zip(data.iter())
                .take(common)
                .position(|(actual, expected)| actual != expected)
                .unwrap_or(common);
            if len == data.len() && offset == common {
                Ok(index + 1)
            } else {
                Err(Failure::Data {
                    index,
                    expected_len: data.len(),
                    actual_len: len,
                    offset,
                })
            }
        }
        Some(event) => Err(Failure::Event {
            index,
            expected: "data",
            actual: event_name(event),
        }),
        None => Err(Failure::Event {
            index,
            expected: "data",
            actual: "end",
        }),
    }
}

fn expect_frame(log: &TransportLog, index: usize) -> Result<usize, Failure> {
    match log.get(index) {
        Some(Event::Data {
            len,
            head,
            first,
            last,
            fnv,
        }) => {
            let head_ok =
                head.first() == Some(&0x7f) && head.iter().skip(1).all(|byte| *byte == 0xff);
            if len == FRAME_BYTES && first == 0x7f && last == 0xff && fnv == FRAME_FNV && head_ok {
                Ok(index + 1)
            } else {
                Err(Failure::Digest {
                    expected_len: FRAME_BYTES,
                    actual_len: len,
                    expected_fnv: FRAME_FNV,
                    actual_fnv: fnv,
                })
            }
        }
        Some(event) => Err(Failure::Event {
            index,
            expected: "frame data",
            actual: event_name(event),
        }),
        None => Err(Failure::Event {
            index,
            expected: "frame data",
            actual: "end",
        }),
    }
}

fn verify_init(log: &TransportLog) -> Result<usize, Failure> {
    let mut index = expect_reset(log, 0, true)?;
    index = expect_reset(log, index, false)?;
    index = expect_busy(log, index)?;
    for (command, data) in INIT_SEQUENCE {
        index = expect_command(log, index, *command)?;
        if !data.is_empty() {
            index = expect_data(log, index, data)?;
        }
        if *command == CMD_POWER_ON {
            index = expect_busy(log, index)?;
        }
    }
    Ok(index)
}

fn verify_display(log: &TransportLog, index: usize) -> Result<usize, Failure> {
    let mut index = expect_command(log, index, CMD_DATA_START)?;
    index = expect_frame(log, index)?;
    index = expect_command(log, index, CMD_DISPLAY_REFRESH)?;
    expect_busy(log, index)
}

fn verify_sleep(log: &TransportLog, index: usize) -> Result<usize, Failure> {
    let mut index = expect_command(log, index, CMD_POWER_OFF)?;
    index = expect_command(log, index, CMD_DEEP_SLEEP)?;
    expect_data(log, index, &[0xa5])
}

fn verify_delays(log: &DelayLog) -> Result<(), Failure> {
    let expected = [RESET_MS, RESET_MS, POWER_ON_MS, REFRESH_MS, POWER_ON_MS];
    if log.len() != expected.len() {
        return Err(Failure::Digest {
            expected_len: expected.len(),
            actual_len: log.len(),
            expected_fnv: 0,
            actual_fnv: 0,
        });
    }
    for (index, wanted) in expected.iter().enumerate() {
        if log.get(index) != Some(*wanted) {
            return Err(Failure::Digest {
                expected_len: expected.len(),
                actual_len: log.len(),
                expected_fnv: u64::from(*wanted),
                actual_fnv: u64::from(log.get(index).unwrap_or(0)),
            });
        }
    }
    Ok(())
}

fn init_digest(log: &TransportLog, end: usize) -> (usize, u64) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut bytes = 0usize;
    let mut feed = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        bytes += 1;
    };
    for event in log.events.iter().take(end) {
        match event {
            Event::Command(command) => feed(*command),
            Event::Data { len, head, .. } => {
                for byte in head.iter().take(*len) {
                    feed(*byte);
                }
            }
            Event::Reset(_) | Event::Busy => {}
        }
    }
    (bytes, hash)
}

/// Run the fake-panel sequence and return the measured values.
pub fn run_checks() -> Result<Report, Failure> {
    if FRAME_BYTES != FRAME_WIDTH / 8 * FRAME_HEIGHT {
        return Err(Failure::Digest {
            expected_len: FRAME_BYTES,
            actual_len: FRAME_WIDTH / 8 * FRAME_HEIGHT,
            expected_fnv: FRAME_FNV,
            actual_fnv: 0,
        });
    }

    let mut transport_log = TransportLog::new();
    let mut delay_log = DelayLog::new();
    let mut canvas = Canvas::new();
    if canvas.panel_width() != FRAME_WIDTH
        || canvas.panel_height() != FRAME_HEIGHT
        || !canvas.set_pixel(0, 0, true)
    {
        return Err(Failure::Digest {
            expected_len: FRAME_BYTES,
            actual_len: 0,
            expected_fnv: FRAME_FNV,
            actual_fnv: 0,
        });
    }
    {
        let transport = RecordingTransport {
            log: &mut transport_log,
            busy: false,
            record_busy: true,
        };
        let delay = RecordingDelay {
            log: &mut delay_log,
        };
        let mut panel = Uc8179::new(transport, delay);
        panel.init().map_err(|_| Failure::Transport)?;
        panel.display(&canvas).map_err(|_| Failure::Transport)?;
        panel.sleep().map_err(|_| Failure::Transport)?;
    }

    let index = verify_init(&transport_log)?;
    let init_end = index;
    let index = verify_display(&transport_log, index)?;
    let index = verify_sleep(&transport_log, index)?;
    if index != transport_log.len() {
        return Err(Failure::Event {
            index,
            expected: "end",
            actual: "event",
        });
    }
    verify_delays(&delay_log)?;

    let (init_bytes, init_fnv) = init_digest(&transport_log, init_end);
    if init_bytes != INIT_BYTES || init_fnv != INIT_FNV {
        return Err(Failure::Digest {
            expected_len: INIT_BYTES,
            actual_len: init_bytes,
            expected_fnv: INIT_FNV,
            actual_fnv: init_fnv,
        });
    }

    let mut busy_log = TransportLog::new();
    let mut busy_delays = DelayLog::new();
    {
        let transport = RecordingTransport {
            log: &mut busy_log,
            busy: true,
            record_busy: false,
        };
        let delay = RecordingDelay {
            log: &mut busy_delays,
        };
        let mut panel = Uc8179::new(transport, delay);
        match panel.init() {
            Err(Error::BusyTimeout) => {}
            _ => {
                return Err(Failure::Busy {
                    expected: MAX_BUSY_POLLS as u32,
                    actual: 0,
                });
            }
        }
    }
    let polls = busy_log.count_busy();
    let total_delays = busy_delays.len();
    let reset_delays = 2usize;
    let wait_delays: u32 = total_delays
        .saturating_sub(reset_delays)
        .try_into()
        .unwrap_or(u32::MAX);
    let delays_ok = busy_delays.get(0) == Some(RESET_MS)
        && busy_delays.get(1) == Some(RESET_MS)
        && (reset_delays..total_delays).all(|index| busy_delays.get(index) == Some(10));
    if polls != MAX_BUSY_POLLS as u32 || wait_delays != MAX_BUSY_POLLS as u32 || !delays_ok {
        return Err(Failure::Busy {
            expected: MAX_BUSY_POLLS as u32,
            actual: if polls != MAX_BUSY_POLLS as u32 {
                polls
            } else {
                wait_delays
            },
        });
    }

    Ok(Report {
        init_commands: INIT_SEQUENCE.len(),
        init_bytes,
        init_fnv,
        frame_bytes: FRAME_BYTES,
        frame_fnv: FRAME_FNV,
        busy_polls: polls,
        busy_delays: wait_delays,
    })
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
