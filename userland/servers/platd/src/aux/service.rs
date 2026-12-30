// SPDX-License-Identifier: BSD-3-Clause
//! Private AUX worker. `plat:bluetooth` exposes only bounded diagnostics;
//! the single scheme dispatcher never waits for a controller or firmware.
use super::{AuxInterrupt, Errno, Error, OwnedAux, endpoint, now, uart};
use crate::control::HOST;
use crate::control::{
    CANCEL, IDLE, JOB, OFFLINE, OPERATING_RATE, RECOVERY_TEST, STARTING, fallback,
};
use crate::recovery::RecoveryError;
use alloc::{format, string::String, vec};
use core::{fmt::Write, sync::atomic::Ordering};
use pi4_radio::{
    discovery::{Devices, Scan},
    hci::{Link, MAX_FRAME},
};
use raven_pi4::bluetooth::ShutdownGpio;
use raven_pi4::{
    bluetooth::{AuxRx, PATCH, Timing, acl_buffers},
    radio::{H4, PI4_B},
};
use raven_plat::Mailbox;
use raven_rt::console_println;
use raven_scheme::{Client, SpinLock};
/// Submit a bounded operation from the platform dispatcher.
pub fn request(data: &[u8]) -> Result<(), Errno> {
    crate::control::request(data)
}
static SNAPSHOT: SpinLock<String> = SpinLock::new(String::new());

/// Each read is an atomic snapshot, including the operation state.
pub fn read(out: &mut [u8]) -> usize {
    let state = JOB.load(Ordering::Acquire);
    let prefix: &[u8] = match state {
        IDLE => b"ready\n",
        OFFLINE => b"offline\n",
        STARTING => b"starting\n",
        HOST => b"external host (last standalone snapshot)\n",
        _ => b"busy\n",
    };
    let text = SNAPSHOT.lock();
    let mut n = 0;
    for part in [prefix, text.as_bytes()] {
        let take = part.len().min(out.len() - n);
        out[n..n + take].copy_from_slice(&part[..take]);
        n += take;
    }
    n
}

#[derive(Default)]
struct Health {
    reset: u32,
    recovery: u32,
    overruns: u32,
    malformed: u32,
    timeouts: u32,
    failed_rate: u32,
}

fn delay(ms: u32) -> Result<(), Error> {
    raven_rt::nanosleep(u64::from(ms) * 1_000_000).map_err(|_| Error::Transport)
}

fn clock(m: &mut impl Mailbox) -> Result<u32, Error> {
    let mut reply = [0; 2];
    if m.query(raven_plat::mailbox::TAG_GET_CLOCKRATE, &[4], &mut reply) != Ok(2) || reply[0] != 4 {
        return Err(Error::Transport);
    }
    Ok(reply[1])
}

impl OwnedAux {
    /// Called only on devd's DT-verified Pi 4 B grant after the ROM probe.
    pub fn run_radio(&mut self, mailbox: &mut impl Mailbox, gpio: ShutdownGpio, hz: u32) {
        JOB.store(STARTING, Ordering::Release);
        if let Err(e) = self.worker(mailbox, gpio, hz) {
            let _ = uart(&mut self.registers).quiesce();
            *SNAPSHOT.lock() = format!("Bluetooth unavailable: {e:?}\n");
            JOB.store(OFFLINE, Ordering::Release);
            console_println!("platd: BT offline: {e:?}");
        }
    }

    fn worker(
        &mut self,
        mailbox: &mut impl Mailbox,
        gpio: ShutdownGpio,
        hz: u32,
    ) -> Result<(), Error> {
        let mut space = vec![0; 128 * 1024];
        let mut health = Health::default();
        let mut rate = OPERATING_RATE;
        let mut test_recovery = false;
        let mut reset = false;
        let mut failures = 0;
        let mut devices = Devices::default();
        loop {
            let short_install = core::mem::take(&mut test_recovery);
            let mount_deadline = now()? + 120_000;
            let result = loop {
                let attempt = crate::recovery::controller_epoch(
                    gpio,
                    mailbox,
                    reset,
                    |mailbox| {
                        let patch = pi4_radio::firmware::bluetooth(
                            &Client::new(),
                            PI4_B,
                            &mut space,
                            || {
                                if now().is_ok_and(|t| t < mount_deadline) {
                                    Ok(())
                                } else {
                                    Err(Errno::ETIMEDOUT)
                                }
                            },
                        )
                        .map_err(RecoveryError::Firmware)?;
                        if clock(mailbox).map_err(RecoveryError::Controller)? != hz {
                            return Err(RecoveryError::Controller(Error::Transport));
                        }
                        Ok(patch)
                    },
                    |mailbox, patch| {
                        if reset {
                            health.reset += 1;
                            console_println!("platd: BT recovering at bootstrap speed");
                            self.identify(hz, 6500)?.patch.ok_or(Error::Identity)?;
                        }
                        let result = self.session(
                            mailbox,
                            hz,
                            &mut rate,
                            patch,
                            &mut devices,
                            &health,
                            short_install,
                        );
                        // An install failure can precede construction of the IRQ pipe.
                        // A UART error still returns through controller_epoch's BT_ON shutdown.
                        uart(&mut self.registers).quiesce()?;
                        result
                    },
                    endpoint::retire,
                    now,
                    |ms| raven_rt::nanosleep(ms * 1_000_000).map_err(|_| Error::Transport),
                );
                match attempt {
                    Ok(result) => break result,
                    Err(RecoveryError::Firmware(
                        Errno::ENOENT | Errno::ENODEV | Errno::ENOSYS | Errno::EAGAIN,
                    )) if now()? < mount_deadline => delay(500)?,
                    Err(e) => {
                        console_println!("platd: BT verification or power control failed: {e:?}");
                        return Err(match e {
                            RecoveryError::Controller(error) => error,
                            RecoveryError::Firmware(_) => Error::Firmware,
                            RecoveryError::Mailbox(_) => Error::Transport,
                        });
                    }
                }
            };
            console_println!("platd: BT shutdown verified");
            reset = true;
            match result {
                Ok(next) => {
                    test_recovery = next == RECOVERY_TEST;
                    failures = 0;
                }
                Err(e) => {
                    console_println!("platd: BT {rate} failed: {e:?}");
                    match e {
                        Error::Overrun => health.overruns += 1,
                        Error::Completion => health.malformed += 1,
                        Error::Timeout => health.timeouts += 1,
                        _ => {}
                    }
                    if !short_install {
                        health.failed_rate = rate;
                    }
                    if failures >= 2 {
                        return Err(e);
                    }
                    failures += 1;
                    health.recovery += 1;
                    if !short_install || e != Error::Timeout {
                        rate = fallback(rate);
                    }
                }
            }
        }
    }

    fn session(
        &mut self,
        mailbox: &mut impl Mailbox,
        hz: u32,
        rate: &mut u32,
        patch: raven_pi4::bluetooth::Patch<'_>,
        devices: &mut Devices,
        health: &Health,
        short_install: bool,
    ) -> Result<u32, Error> {
        let mut aux = uart(&mut self.registers);
        let irq = &mut self.irq;
        let begin = now()?;
        // Root-only recovery diagnostic: bound one real download to two
        // seconds. Consume the request before starting; retries always get
        // the normal budget and the identical authenticated HCD.
        let deadline = begin + if short_install { 2000 } else { 45_000 };
        let mut records = 0;
        let mut bytes = 0;
        patch
            .install(
                &mut |c, e, limit| {
                    let end = deadline.min(now()? + u64::from(limit));
                    let n =
                        aux.exchange_irq(c, e, || Ok(end.saturating_sub(now()?) as u32), irq)?;
                    records += 1;
                    bytes += c.len();
                    Ok(n)
                },
                || Ok(deadline.saturating_sub(now()?) as u32),
                delay,
            )
            .inspect_err(|e| {
                console_println!("platd: BT install stopped after {records} exchanges: {e:?}")
            })?;
        let install = now()? - begin;
        console_println!(
            "platd: BT {PATCH} installed {records} exchanges {bytes} bytes {install} ms"
        );
        let end = now()? + 2000;
        let mut timing = if *rate == 115200 {
            Timing::calculate(hz, *rate)?
        } else {
            aux.change_speed(hz, *rate, irq, || Ok(end.saturating_sub(now()?) as u32))?
        };
        let (mtu, count) = acl_buffers(&mut |c, e, limit| {
            let end = now()? + u64::from(limit);
            aux.exchange_irq(c, e, || Ok(end.saturating_sub(now()?) as u32), irq)
        })?;
        endpoint::MTU.store(mtu, Ordering::Release);
        let mut pipe = Pipe {
            uart: aux.receive_irq()?,
            irq,
            link: Link::new(mtu, count)?,
            h4: H4::default(),
            devices,
            inquiry: false,
            name: None,
            reply: None,
            irqs: 0,
            cts: 0,
            slowest: 0,
            commands: 0,
            total_ms: 0,
        };
        let result = (|| loop {
            let next = pipe.run(mailbox, hz, timing, mtu, count, install, health)?;
            if next == HOST {
                let Some(grant) = pipe.wait_admission(true)? else {
                    return Ok(HOST);
                };
                pipe.link.cancel();
                console_println!("platd: BT external HCI owner acquired");
                let result = endpoint::serve(&mut pipe.uart, pipe.irq, &mut pipe.h4, grant);
                console_println!("platd: BT external HCI owner retired: {result:?}");
                result?;
                return Ok(HOST);
            }
            if matches!(next, 9 | RECOVERY_TEST) {
                return Ok(next);
            }
            if next == *rate {
                continue;
            }
            // FC18 bypasses Link::transmit, just like the host's first Reset.
            pipe.wait_admission(false)?.ok_or(Error::Transport)?;
            if clock(mailbox)? != hz {
                return Err(Error::Transport);
            }
            console_println!("platd: BT live rate change {} -> {next}", *rate);
            *rate = next;
            let deadline = now()? + 2000;
            timing = pipe.uart.retime(hz, next, pipe.irq, || {
                Ok(deadline.saturating_sub(now()?) as u32)
            })?;
        })();
        pipe.link.cancel();
        pipe.uart.quiesce()?;
        pipe.irq.ack()?;
        result
    }
}

struct Pipe<'a, F: FnMut(usize, Option<u32>) -> Result<u32, Error>, I> {
    uart: AuxRx<F>,
    irq: &'a mut I,
    link: Link,
    h4: H4<MAX_FRAME>,
    devices: &'a mut Devices,
    inquiry: bool,
    name: Option<[u8; 6]>,
    reply: Option<([u8; 2], u8, [u8; 251], usize)>,
    irqs: u64,
    cts: u64,
    slowest: u64,
    commands: u64,
    total_ms: u64,
}
impl<F: FnMut(usize, Option<u32>) -> Result<u32, Error>, I: AuxInterrupt> Pipe<'_, F, I> {
    // JOB may change during the idle pump. Inspect the final allowance
    // here, never a snapshot taken by the dispatcher before that pump.
    fn wait_admission(&mut self, host: bool) -> Result<Option<core::num::NonZeroU8>, Error> {
        let deadline = now()? + 2000;
        loop {
            if host && endpoint::closed() {
                return Ok(None);
            }
            if let Some(grant) = crate::host::admission(&self.link, &self.h4) {
                return Ok(Some(grant));
            }
            let left = deadline.saturating_sub(now()?);
            if left == 0 {
                return Err(Error::Timeout);
            }
            self.pump(left.min(100) as u32)?;
        }
    }

    fn pump(&mut self, wait: u32) -> Result<(), Error> {
        self.link.transmit(|p| self.uart.send_fragment(p))?;
        match self.irq.wait(wait.max(1)) {
            Err(Error::Timeout) => return Ok(()),
            r => r?,
        }
        self.irqs += 1;
        if !self.uart.clear_to_send()? {
            self.cts += 1;
        }
        let mut fifo = [0; 128];
        let n = self.uart.drain(&mut fifo)?;
        self.link.transmit(|p| self.uart.send_fragment(p))?;
        self.irq.ack()?;
        for &b in &fifo[..n] {
            let Some(frame) = self.h4.push(b).map_err(|_| Error::Completion)? else {
                continue;
            };
            self.link.receive(frame, |p| {
                match p {
                    [4, 14, _, _, lo, hi, status, payload @ ..] => {
                        let mut buf = [0; 251];
                        buf[..payload.len()].copy_from_slice(payload);
                        self.reply = Some(([*lo, *hi], *status, buf, payload.len()));
                    }
                    [4, 15, 4, status, _, lo, hi] => {
                        self.reply = Some(([*lo, *hi], *status, [0; 251], 0))
                    }
                    [4, 1, 1, 0] => self.inquiry = false,
                    [4, 16, ..] | [4, 1, ..] => return Err(Error::Completion),
                    [4, 7, _, _, addr @ ..] if addr.len() >= 6 => {
                        if self.name.as_ref().is_some_and(|a| a[..] == addr[..6]) {
                            self.name = None;
                        }
                        self.devices.event(p)?;
                    }
                    [4, ..] => self.devices.event(p)?,
                    _ => {}
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn cmd<const N: usize>(&mut self, cmd: &[u8]) -> Result<[u8; N], Error> {
        let start = now()?;
        self.reply = None;
        if !self.link.submit(cmd)? {
            return Err(Error::Transport);
        }
        loop {
            let elapsed = now()? - start;
            if elapsed >= 2000 {
                return Err(Error::Timeout);
            }
            self.pump((2000 - elapsed) as u32)?;
            if let Some((op, status, buf, n)) = self.reply.take() {
                if op != cmd[1..3] || status != 0 || n != N {
                    console_println!("platd: BT opcode={op:x?} status={status} bytes={n}");
                    return Err(Error::Completion);
                }
                let elapsed = now()? - start;
                self.commands += 1;
                self.total_ms += elapsed;
                self.slowest = self.slowest.max(elapsed);
                return buf[..n].try_into().map_err(|_| Error::Completion);
            }
        }
    }
    fn send(&mut self, c: &[u8]) -> Result<(), Error> {
        self.cmd::<0>(c).map(|_| ())
    }
    fn scan(&mut self, mode: Scan) -> Result<(), Error> {
        let classic = mode == Scan::Classic;
        self.inquiry = classic;
        self.send(mode.start())?;
        if !classic {
            self.send(&[1, 12, 32, 2, 1, 0])?;
        }
        let end = now()? + if classic { 10000 } else { 8000 };
        while (!classic || self.inquiry) && now()? < end && JOB.load(Ordering::Acquire) != CANCEL {
            self.pump(50)?;
        }
        if !classic || self.inquiry {
            self.send(mode.cancel())?;
            self.inquiry = false;
        }
        if !classic {
            return Ok(());
        }
        let names_end = now()? + 8000;
        for i in 0..self.devices.entries.len() {
            if now()? >= names_end || JOB.load(Ordering::Acquire) == CANCEL {
                break;
            }
            let d = &self.devices.entries[i];
            if !d.needs_name() {
                continue;
            }
            let mut req = [
                1,
                25,
                4,
                10,
                0,
                0,
                0,
                0,
                0,
                0,
                d.repetition,
                0,
                d.clock[0],
                d.clock[1],
            ];
            req[4..10].copy_from_slice(&d.address);
            self.name = Some(d.address);
            self.send(&req)?;
            let end = names_end.min(now()? + 2000);
            while self.name.is_some() && now()? < end && JOB.load(Ordering::Acquire) != CANCEL {
                self.pump(50)?;
            }
            if let Some(addr) = self.name.take() {
                let mut cancel = [1, 26, 4, 6, 0, 0, 0, 0, 0, 0];
                cancel[4..].copy_from_slice(&addr);
                self.cmd::<6>(&cancel)?;
            }
        }
        Ok(())
    }
    fn run(
        &mut self,
        mailbox: &mut impl Mailbox,
        hz: u32,
        t: Timing,
        mtu: u16,
        count: u16,
        install: u64,
        health: &Health,
    ) -> Result<u32, Error> {
        let version = self.cmd::<8>(&[1, 1, 16, 0])?;
        let commands = self.cmd::<64>(&[1, 2, 16, 0])?;
        let features = self.cmd::<8>(&[1, 3, 16, 0])?;
        let addr = self.cmd::<6>(&[1, 9, 16, 0])?;
        if addr == [0; 6] || addr == [255; 6] {
            return Err(Error::Identity);
        }
        // Inquiry, remote names, controller errors, completed packets, RSSI,
        // extended inquiry and LE Meta events; controller remains nonconnectable.
        self.send(&[1, 1, 12, 8, 0xff, 0xff, 0xff, 0xff, 0xff, 0x5f, 0, 0x20])?;
        self.send(&[1, 1, 32, 8, 2, 0, 0, 0, 0, 0, 0, 0])?;
        let inquiry_mode = if features[6] & 1 != 0 {
            2
        } else if features[3] & 0x40 != 0 {
            1
        } else {
            0
        };
        if inquiry_mode != 0 {
            self.send(&[1, 0x45, 12, 1, inquiry_mode])?;
        }
        let speed = t.baud;
        let mut identity = format!(
            "Controller {PATCH} installed in {install} ms; version={version:02x?} address={addr:02x?} (HCI order)\nACL payload={mtu} packets={count} features={features:02x?} supported commands={commands:02x?}\nUART clock={hz} requested={speed} divisor={} calculated={} error={} ppm RTS/CTS=auto\n",
            t.divisor, t.actual, t.ppm
        );
        let _ = writeln!(
            identity,
            "power_resets={} recovery_attempts={} overruns={} framing_or_protocol_errors={} timeouts={} last_failed_rate={}",
            health.reset,
            health.recovery,
            health.overruns,
            health.malformed,
            health.timeouts,
            health.failed_rate
        );
        console_println!("platd: BT ready rate={speed} ACL={mtu}x{count}");
        let mut measurement = String::new();
        loop {
            if clock(mailbox)? != hz {
                return Err(Error::Transport);
            }
            let mut text = identity.clone();
            let s = self.link.stats;
            let _ = writeln!(
                text,
                "Operational H4 tx={} packets/{} bytes rx={} packets/{} bytes IRQ={} CTS_blocked_samples={} queue_peak={} backpressure={} dropped_reports={} command_count={} latency_total_ms={} max_ms={}",
                s.sent,
                s.tx,
                s.received,
                s.rx,
                self.irqs,
                self.cts,
                s.high,
                s.stalled,
                self.devices.dropped,
                self.commands,
                self.total_ms,
                self.slowest
            );
            text.push_str(&measurement);
            let _ = writeln!(text, "Devices: {}", self.devices.entries.len());
            for d in &self.devices.entries {
                d.render(&mut text);
            }
            *SNAPSHOT.lock() = text;
            JOB.store(IDLE, Ordering::Release);
            while JOB.load(Ordering::Acquire) == IDLE {
                self.pump(100)?;
            }
            let job = JOB.load(Ordering::Acquire);
            if job >= 115200 || matches!(job, 9 | RECOVERY_TEST | HOST) {
                return Ok(job);
            }
            if matches!(job, 5 | 10 | 11) {
                let mut write = [0; 252];
                write[..4].copy_from_slice(&[1, 19, 12, 248]);
                if job != 5 {
                    write[4..].copy_from_slice(&self.cmd::<248>(&[1, 20, 12, 0])?);
                }
                let start = now()?;
                let before = self.link.stats;
                let irq = self.irqs;
                for _ in 0..256 {
                    if JOB.load(Ordering::Acquire) == CANCEL {
                        break;
                    }
                    if job != 5 {
                        self.send(&write)?;
                    }
                    if job == 11 {
                        continue;
                    }
                    let name = self.cmd::<248>(&[1, 20, 12, 0])?;
                    if job == 10 && name != write[4..] {
                        return Err(Error::Completion);
                    }
                }
                let elapsed = (now()? - start).max(1);
                let s = self.link.stats;
                let delivered = self.irqs - irq;
                if job == 11 && self.cmd::<248>(&[1, 20, 12, 0])? != write[4..] {
                    return Err(Error::Completion);
                }
                measurement = format!(
                    "Local Name commands={} elapsed_ms={elapsed} tx_Bps={} rx_Bps={} IRQ={} (not ACL)\n",
                    s.sent - before.sent,
                    (s.tx - before.tx) * 1000 / elapsed,
                    (s.rx - before.rx) * 1000 / elapsed,
                    delivered
                );
            } else if job != CANCEL {
                self.devices.entries.clear();
                if matches!(job, 1 | 2) {
                    self.scan(Scan::Classic)?
                }
                if matches!(job, 1 | 3 | 4) && JOB.load(Ordering::Acquire) != CANCEL {
                    self.scan(if job == 4 {
                        Scan::Active
                    } else {
                        Scan::Passive
                    })?;
                }
            }
        }
    }
}
