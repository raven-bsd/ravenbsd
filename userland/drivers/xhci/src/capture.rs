// SPDX-License-Identifier: BSD-3-Clause
//! Packet-to-reader queue. Keep the newest whole frames on overflow.
use alloc::collections::VecDeque;

pub struct Samples {
    data: VecDeque<u8>,
    limit: usize,
    frame: usize,
    pub dropped: u64,
}
impl Samples {
    pub fn new(frames: usize, frame: usize) -> Option<Self> {
        let limit = frames.checked_mul(frame)?;
        if !(1..=8).contains(&frame) || limit == 0 || limit > 1024 * 1024 {
            return None;
        }
        Some(Self {
            data: VecDeque::with_capacity(limit),
            limit,
            frame,
            dropped: 0,
        })
    }
    pub fn push(&mut self, mut packet: &[u8]) -> Option<()> {
        if !packet.len().is_multiple_of(self.frame) {
            return None;
        }
        let drop = (self.data.len() + packet.len()).saturating_sub(self.limit);
        self.dropped = self.dropped.saturating_add((drop / self.frame) as u64);
        let old = drop.min(self.data.len());
        self.data.drain(..old);
        packet = &packet[drop - old..];
        self.data.extend(packet.iter().copied());
        Some(())
    }
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        let n = out.len().min(self.data.len()) / self.frame * self.frame;
        for (byte, sample) in out.iter_mut().zip(self.data.drain(..n)) {
            *byte = sample
        }
        n
    }
}

#[test]
fn short_packets_and_overruns_preserve_alignment() {
    let mut q = Samples::new(4, 2).unwrap();
    assert_eq!(q.push(&[1]), None);
    q.push(&[1, 2, 3, 4]).unwrap();
    q.push(&[5, 6, 7, 8, 9, 10]).unwrap();
    assert_eq!(q.dropped, 1);
    let mut out = [0; 5];
    assert_eq!(q.read(&mut out), 4);
    assert_eq!(out, [3, 4, 5, 6, 0]);
    q.push(&[11; 12]).unwrap();
    assert_eq!(q.dropped, 5);
    assert_eq!(q.read(&mut out), 4);
    assert_eq!(out, [11, 11, 11, 11, 0]);
}

#[cfg(target_os = "none")]
pub mod device {
    use super::Samples;
    use core::sync::atomic::{AtomicU64, Ordering};
    use raven_abi::errno::Errno;
    use raven_rt::sync::Mutex;
    use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server};
    static NEXT: AtomicU64 = AtomicU64::new(2);
    static REQUEST: AtomicU64 = AtomicU64::new(0);
    static DEVICE: Mutex<Option<Input>> = Mutex::new(None);
    static LOST: AtomicU64 = AtomicU64::new(0);
    struct Input {
        queue: Samples,
        rate: u32,
        channels: u8,
        id: u64,
    }
    struct Mic;
    impl Handler for Mic {
        fn open(&mut self, path: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
            if path.is_empty() {
                return Ok(Opened::File(0));
            }
            let mut device = DEVICE.lock();
            let input = device.as_mut().ok_or(Errno::ENODEV)?;
            match path {
                "status" => Ok(Opened::File(1)),
                "in0" => {
                    let token = NEXT.fetch_add(1, Ordering::Relaxed);
                    REQUEST
                        .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
                        .map_err(|_| Errno::EBUSY)?;
                    input.queue.data.clear();
                    Ok(Opened::File(token))
                }
                _ => Err(Errno::ENOENT.into()),
            }
        }
        fn read(&mut self, file: u64, offset: u64, out: &mut [u8]) -> HandlerResult<usize> {
            let mut device = DEVICE.lock();
            let input = device.as_mut().ok_or(Errno::ENODEV)?;
            if file == 1 {
                let mut status = [0; 21];
                status[..8].copy_from_slice(&input.id.to_le_bytes());
                status[8..12].copy_from_slice(&input.rate.to_le_bytes());
                status[12] = input.channels;
                status[13..].copy_from_slice(
                    &input
                        .queue
                        .dropped
                        .saturating_add(LOST.load(Ordering::Relaxed))
                        .to_le_bytes(),
                );
                let s = &status[offset.min(21) as usize..];
                let n = out.len().min(s.len());
                out[..n].copy_from_slice(&s[..n]);
                return Ok(n);
            }
            if file < 2 || request() != file {
                return Err(Errno::ENODEV.into());
            }
            if out.len() < input.queue.frame {
                return Err(Errno::EINVAL.into());
            }
            match input.queue.read(out) {
                0 => Err(Errno::EAGAIN.into()),
                n => Ok(n),
            }
        }
        fn close(&mut self, file: u64) -> HandlerResult<()> {
            if file >= 2 {
                let _ = REQUEST.compare_exchange(file, 0, Ordering::AcqRel, Ordering::Acquire);
            }
            Ok(())
        }
    }
    pub fn serve(_: usize) {
        if let Ok(mut server) = Server::register("usbmic") {
            server.run(&mut Mic)
        }
    }
    pub fn request() -> u64 {
        REQUEST.load(Ordering::Acquire)
    }
    pub fn attach(id: u64, rate: u32, channels: u8) {
        let queue = Samples::new(rate as usize / 5, usize::from(channels) * 2).unwrap();
        LOST.store(0, Ordering::Relaxed);
        *DEVICE.lock() = Some(Input {
            id,
            rate,
            channels,
            queue,
        });
    }
    pub fn detach() {
        let mut d = DEVICE.lock();
        REQUEST.store(0, Ordering::Release);
        *d = None;
    }
    pub fn push(token: u64, bytes: &[u8], frames: usize) {
        if let Some(mut guard) = DEVICE.try_lock() {
            if token != 0
                && token == request()
                && let Some(input) = guard.as_mut()
            {
                let _ = input.queue.push(bytes);
            }
        } else {
            LOST.fetch_add(frames as u64, Ordering::Relaxed);
        }
    }
}
