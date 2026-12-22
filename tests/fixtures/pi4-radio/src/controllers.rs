// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Script the firmware and trusted service responses. No keys or RF traffic.
use raven_pi4::{
    bcdc::{Control, Frame, Station},
    bluetooth::{self, KeyboardBond},
    radio::H4,
    sdio::{Error, Sdpcm},
};

#[cfg(feature = "firmware")]
#[derive(Default)]
pub struct ClmFifo {
    next: u8,
    reply: [u8; 28],
    pending: usize,
    done: bool,
}

#[cfg(feature = "firmware")]
impl ClmFifo {
    pub fn exchange(&mut self, write: bool, frame: &mut [u8]) -> Result<(), Error> {
        if !write {
            if frame.len() > self.pending {
                return Err(Error::Protocol);
            }
            let start = self.reply.len() - self.pending;
            self.pending -= frame.len();
            frame.copy_from_slice(&self.reply[start..start + frame.len()]);
            return Ok(());
        }
        assert!(!self.done && self.pending == 0);
        let len = usize::from(u16::from_le_bytes([frame[0], frame[1]]));
        assert_eq!(frame[2..4], (!(len as u16)).to_le_bytes());
        assert_eq!(frame[4..8], [self.next, 0, 0, 12]);
        let body = &frame[12..len];
        assert_eq!(&body[..4], &263u32.to_le_bytes());
        assert_eq!(body[4..8], ((body.len() - 16) as u32).to_le_bytes());
        assert_eq!(&body[16..24], b"clmload\0");
        let flags = u16::from_le_bytes([body[24], body[25]]);
        assert_eq!(
            flags & !(1 << 2),
            0x1000 | if self.next == 0 { 2 } else { 0 }
        );
        assert_eq!(body[26..28], [2, 0]);
        assert_eq!(body[28..32], ((body.len() - 36) as u32).to_le_bytes());
        assert_eq!(body[32..36], [0; 4]);
        assert!(!body[36..].is_empty());
        assert!(frame[len..].iter().all(|&b| b == 0));
        self.done = flags & (1 << 2) != 0;
        self.reply[..12].copy_from_slice(&[
            28,
            0,
            227,
            255,
            self.next,
            0,
            0,
            12,
            0,
            self.next.wrapping_add(2),
            0,
            0,
        ]);
        self.reply[12..16].copy_from_slice(&body[..4]);
        self.reply[20..24].copy_from_slice(&body[8..12]);
        self.pending = self.reply.len();
        self.next = self.next.wrapping_add(1);
        Ok(())
    }

    pub fn finished(&self) -> bool {
        self.done && self.pending == 0
    }
}

/// Script an AI enumeration table, two wrappers and three TCM banks.
#[cfg(feature = "firmware")]
pub fn chip_model(mailbox: u32) -> impl FnMut(u32, bool, &mut [u8]) -> Result<(), Error> {
    extern crate alloc;
    let rom: [u32; 19] = [
        0x80001, 0x80001, 0x18000005, 0x18100085, 0x81201, 0x4001, 3, 0x18001005, 0x181010c5,
        0x82901, 0x80001, 0x18003005, 0x18103085, 0x83e01, 0x4001, 3, 0x18005005, 0x181050c5, 15,
    ];
    let mut ram = alloc::vec![0u8;0xc0000];
    let mut regs = [1u32, 0, 1, 0];
    let mut banks = 0;
    let mut vector = 0;
    let mut version_advertised = false;
    let mut device_irqs = 0x40u32; // frame indication remains pending after mailbox ACK
    move |addr, write, data| {
        if let Some(offset) = addr.checked_sub(0x198000).filter(|&n| n < ram.len() as u32) {
            assert_eq!(regs, [33, 0, 5, 0]);
            assert_eq!(banks, 3);
            let dst = &mut ram[offset as usize..offset as usize + data.len()];
            if write {
                dst.copy_from_slice(data);
            } else {
                data.copy_from_slice(dst);
            }
            return Ok(());
        }
        let value = match (addr, write) {
            (0, true) => {
                assert_eq!(regs, [33, 0, 5, 0]);
                vector = u32::from_le_bytes(data.try_into().unwrap());
                assert_eq!(&vector.to_le_bytes(), &ram[..4]);
                return Ok(());
            }
            (0, false) => vector,
            (0x18003020, true) => {
                let bits = u32::from_le_bytes(data.try_into().unwrap());
                match bits {
                    u32::MAX => assert_eq!(regs, [33, 0, 5, 0]),
                    0x80 => assert!(version_advertised && regs == [1, 0, 5, 0]),
                    _ => panic!(),
                }
                device_irqs &= !bits;
                return Ok(());
            }
            (0x18003048, true) => {
                assert_ne!(vector, 0);
                assert_eq!(regs, [1, 0, 5, 0]);
                assert_eq!(data, &0x40000u32.to_le_bytes());
                version_advertised = true;
                device_irqs = 0xc0;
                return Ok(());
            }
            (0x18003024, true) => {
                assert!(version_advertised);
                assert_eq!(data, &0x200000f0u32.to_le_bytes());
                return Ok(());
            }
            (0x18003020, false) => device_irqs,
            (0x1800304c, false) => mailbox,
            (0x18003040, true) => {
                assert_eq!(device_irqs, 0x40);
                assert_eq!(data, &2u32.to_le_bytes());
                return Ok(());
            }
            (0x180000fc, false) => 0x180ff000,
            (0x180ff000..=0x180ffffc, false) => rom[((addr - 0x180ff000) / 4) as usize],
            (0x18005004, false) => 0x21,
            (0x18005040, true) => {
                assert_eq!(data, &u32::to_le_bytes(banks));
                banks += 1;
                return Ok(());
            }
            (0x18005044, false) => 31,
            _ => {
                let i = [0x18105408, 0x18105800, 0x18101408, 0x18101800]
                    .iter()
                    .position(|&a| a == addr)
                    .ok_or(Error::Range)?;
                if write {
                    regs[i] = u32::from_le_bytes(data.try_into().unwrap());
                    return Ok(());
                }
                regs[i]
            }
        };
        data.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
}

/// Model the controller side of the AUX FIFO, with no MMIO or RF grants.
/// Check the bytes received on the wire against the signed-off package.
#[cfg(feature = "firmware")]
pub fn patch(
    client: &raven_scheme::Client,
    space: &mut [u8],
    deadline: u64,
    now: impl Fn() -> Result<u64, raven_abi::errno::Errno>,
) -> Option<()> {
    extern crate alloc;
    use alloc::{collections::VecDeque, vec::Vec};
    use bluetooth::{Aux, Error};
    use core::cell::RefCell;
    use pi4_radio::firmware::{BluetoothStartError, start_bluetooth};
    use raven_abi::errno::Errno;
    use raven_pi4::{firmware::Package, radio::PI4_B};
    use raven_plat::Mailbox;
    use raven_platd::recovery::{RecoveryError, recover_bluetooth};

    #[derive(Default)]
    struct Controller {
        reply: VecDeque<u8>,
        command: Vec<u8>,
        received: Vec<u8>,
        stage: u8,
        uart: bool,
        powered: bool,
        stuck: bool,
        overrun: bool,
        cycles: u8,
    }

    impl Controller {
        fn register(&mut self, offset: usize, value: Option<u32>) -> Result<u32, Error> {
            match (offset, value) {
                (0x04, None) => Ok(6),
                (0x04, Some(7)) | (0x44, Some(0)) | (0x4c | 0x50 | 0x68, Some(_)) => Ok(0),
                (0x48, Some(6)) => {
                    self.reply.clear();
                    Ok(0)
                }
                (0x60, Some(v @ (0 | 0xcf))) => {
                    self.uart = v != 0;
                    Ok(0)
                }
                (0x54, None) if self.overrun && !self.received.is_empty() => Ok(2),
                (0x54, None) if self.uart && self.powered => {
                    Ok(0x20 | u32::from(!self.reply.is_empty()))
                }
                (0x40, None) => self
                    .reply
                    .pop_front()
                    .map(u32::from)
                    .ok_or(Error::Transport),
                (0x40, Some(byte)) if self.uart && self.powered && self.reply.is_empty() => {
                    self.command.push(byte as u8);
                    if self.command.len() < 4
                        || self.command.len() < 4 + usize::from(self.command[3])
                    {
                        return Ok(0);
                    }
                    self.hci()?;
                    Ok(0)
                }
                _ => Err(Error::Transport),
            }
        }

        fn hci(&mut self) -> Result<(), Error> {
            let mut extra = [0; 248];
            let n = match (self.stage, self.command.as_slice()) {
                (0 | 3, [1, 3, 12, 0]) => {
                    self.stage = 1;
                    0
                }
                (1, [1, 1, 16, 0]) => {
                    self.stage = 2;
                    extra[..8].copy_from_slice(&[9, 0, 0, 9, 15, 0, 0x19, 0x61]);
                    8
                }
                (2, [1, 20, 12, 0]) => {
                    self.stage = 3;
                    extra[..9].copy_from_slice(b"BCM4345C0");
                    248
                }
                (3, [1, 0x2e, 0xfc, 0]) => {
                    self.stage = 4;
                    0
                }
                (4, [1, _, 0xfc, ..]) => {
                    self.received.extend_from_slice(&self.command[1..]);
                    0
                }
                (4, [1, 3, 12, 0]) => {
                    self.stage = 5;
                    0
                }
                _ => return Err(Error::Completion),
            };
            self.reply
                .extend([4, 14, 4 + n, 1, self.command[1], self.command[2], 0]);
            self.reply.extend(&extra[..usize::from(n)]);
            self.command.clear();
            Ok(())
        }
    }

    struct Expander<'a>(&'a RefCell<Controller>);
    impl Mailbox for Expander<'_> {
        fn query(&mut self, tag: u32, request: &[u32], reply: &mut [u32]) -> Result<usize, Errno> {
            let mut chip = self.0.borrow_mut();
            assert!(
                !chip.uart,
                "power transition while the transport is enabled"
            );
            match (tag, request) {
                (0x0003_0041, [130, 0]) => reply.copy_from_slice(&[0, u32::from(!chip.powered)]),
                (0x0003_8041, [130, 1]) => {
                    if !chip.stuck {
                        chip.powered = false;
                        chip.stage = 0;
                        chip.overrun = false;
                        chip.command.clear();
                        chip.received.clear();
                    }
                    reply[0] = 0;
                }
                (0x0003_8041, [130, 0]) => {
                    assert!(!chip.powered);
                    chip.powered = true;
                    chip.cycles += 1;
                    reply[0] = 0;
                }
                _ => return Err(Errno::EPROTO),
            }
            Ok(2)
        }
    }

    let plan = raven_platd::resources::parse(&[
        "mailbox=3:64",
        "gpio=4:240",
        "dma=5:256",
        "pi4-pins=aux",
        "bt-shutdown=2:1",
    ])
    .ok()?;
    let gpio = plan.shutdown?;
    let chip = RefCell::new(Controller {
        uart: true,
        powered: true,
        overrun: true,
        stuck: true,
        ..Controller::default()
    });
    let access = |offset, value| chip.borrow_mut().register(offset, value);
    let wait = |ms| raven_rt::nanosleep(ms * 1_000_000).map_err(|_| Error::Transport);
    let mut expander = Expander(&chip);
    let failed = start_bluetooth(
        client,
        PI4_B,
        space,
        deadline,
        &now,
        |ms| wait(u64::from(ms)),
        || Ok(Aux::new(access)),
    )
    .err();
    assert_eq!(
        failed,
        Some(BluetoothStartError::RecoveryRequired(Error::Overrun))
    );
    assert_eq!(chip.borrow().stage, 4);
    raven_rt::console_println!("pi4-radio: simulated AUX overrun retired transport");

    let clock = || now().map_err(|_| Error::Transport);
    let recovery = recover_bluetooth(
        gpio,
        &mut expander,
        Aux::new(access),
        250_000_000,
        deadline,
        clock,
        wait,
    );
    assert_eq!(recovery.err(), Some(RecoveryError::Mailbox(Errno::EIO)));
    assert_eq!(chip.borrow().cycles, 0);
    assert_eq!(chip.borrow().stage, 4);
    raven_rt::console_println!("pi4-radio: AUX shutdown readback blocked re-enable");
    chip.borrow_mut().stuck = false;
    let aux = recover_bluetooth(
        gpio,
        &mut expander,
        Aux::new(access),
        250_000_000,
        deadline,
        clock,
        wait,
    )
    .inspect_err(|err| raven_rt::console_println!("pi4-radio: AUX recovery {err:?}"))
    .ok()?;
    assert_eq!(chip.borrow().cycles, 1);
    assert_eq!(chip.borrow().stage, 3);
    raven_rt::console_println!("pi4-radio: AUX controller recovered after power cycle");

    start_bluetooth(
        client,
        PI4_B,
        space,
        deadline,
        now,
        |ms| wait(u64::from(ms)),
        || Ok(aux),
    )
    .inspect_err(|err| raven_rt::console_println!("pi4-radio: HCD recovery {err:?}"))
    .ok()?;
    let chip = chip.borrow();
    assert_eq!(chip.stage, 5);
    assert!(chip.reply.is_empty());
    let list = space.get(..space.len().checked_sub(chip.received.len())?)?;
    Package::verify(list)?
        .bluetooth(PI4_B, &chip.received)
        .ok()?;
    raven_rt::console_println!("pi4-radio: simulated AUX exact HCD and final reset");
    Some(())
}

pub fn keyboard() -> Result<(), bluetooth::Error> {
    let address = [1, 2, 3, 4, 5, 6];
    let connect = [4, 3, 11, 0, 9, 0, 1, 2, 3, 4, 5, 6, 1, 0];
    let report = [
        2, 9, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ];
    let mut bond = KeyboardBond::default();
    assert!(bond.connect(&connect, 0x41).is_err());
    bond.approve(address)?;
    let mut h4 = H4::<64>::default();
    for reconnect in [false, true] {
        bond.connect(&connect, 0x41)?;
        bond.event(&[4, 6, 3, 0, 9, 0])?;
        bond.event(&[4, 8, 4, 0, 9, 0, 1])?;
        assert!(bond.input(&report).is_err());
        bond.verified(address, 9)?;
        let mut presses = 0;
        for &byte in report.iter().chain(&report) {
            if let Some(packet) = h4.push(byte).map_err(|_| bluetooth::Error::Transport)? {
                presses += bond
                    .input(packet)?
                    .iter()
                    .filter(|k| k.ascii == Some(b'a'))
                    .count();
            }
        }
        assert_eq!(presses, 1);
        let released = if reconnect {
            bond.forget()
        } else {
            bond.event(&[4, 5, 4, 0, 9, 0, 19])?
        };
        assert!(released.iter().any(|k| k.usage == 4 && !k.pressed));
    }
    assert!(bond.connect(&connect, 0x41).is_err());
    Ok(())
}

pub fn station(bus: &mut Sdpcm) -> Result<(), Error> {
    let mut ctl = Control::default();
    let mut request = [0; 64];
    let mut wire = [0; 128];
    let get = ctl.get("cur_etheraddr", 6, &mut request)?;
    bus.send_control(get, &mut wire, |frame| {
        assert_eq!(&frame[28..42], b"cur_etheraddr\0");
        Ok(())
    })?;
    wire[9] = 10;
    wire[16] = 6;
    wire[28..34].copy_from_slice(&[2, 0, 0, 0, 0, 2]);
    let (channel, reply) = bus.receive(&wire)?;
    assert_eq!(channel, 0);
    let mut stale = [0; 36];
    stale.copy_from_slice(reply);
    assert!(ctl.complete(&reply[..20]).is_err());
    assert_eq!(ctl.complete(reply)?, [2, 0, 0, 0, 0, 2]);
    let set = ctl.set("mpc", &1u32.to_le_bytes(), &mut request)?;
    bus.send_control(set, &mut wire, |_| Ok(()))?;
    assert!(ctl.complete(&stale).is_err());
    wire[9] = 10;
    wire[16] = 0;
    assert!(ctl.complete(bus.receive(&wire)?.1)?.is_empty());

    // Synthetic two-part regulatory transfer through the real SDPCM credit
    // and sequence checks. The simulated peer returns one DCMD per part.
    let mut blob = [0x55; 2676];
    blob[1400..].fill(0xaa);
    let mut part = 0;
    ctl.load_clm(&blob, &mut [0; 1436], |buf, n| {
        let mut frame = [0; 1536];
        let (size, flags, byte) = match part {
            0 => (1400, 2, 0x55),
            1 => (1276, 4, 0xaa),
            _ => return Err(Error::Protocol),
        };
        bus.send_control(&buf[..n], &mut frame, |wire| {
            assert_eq!(wire.len(), 1536);
            assert_eq!(wire[4], part + 3);
            assert_eq!(&wire[28..36], b"clmload\0");
            assert_eq!(&wire[36..40], &[flags, 0x10, 2, 0]);
            assert_eq!(n, 36 + size);
            assert!(wire[48..48 + size].iter().all(|b| *b == byte));
            assert!(wire[48 + size..].iter().all(|b| *b == 0));
            Ok(())
        })?;
        frame[..4].copy_from_slice(&[28, 0, 227, 255]);
        frame[9] = 12;
        frame[16..20].fill(0);
        let (channel, response) = bus.receive(&frame[..28])?;
        assert_eq!(channel, 0);
        buf[..response.len()].copy_from_slice(response);
        part += 1;
        Ok(response.len())
    })?;
    assert_eq!(part, 2);

    let mut link = Station::default();
    let mut event = [0; 88];
    event[..12].copy_from_slice(&[88, 0, 167, 255, 3, 1, 0, 12, 0, 10, 0, 0]);
    event[12] = 0x20;
    event[28..30].copy_from_slice(&[0x88, 0x6c]);
    event[35..40].copy_from_slice(&[0, 16, 24, 0, 1]);
    event[47] = 16;
    event[64..70].copy_from_slice(&[2, 1, 2, 3, 4, 5]);
    let mut data = [0; 22];
    data[0] = 0x20;
    data[4..10].copy_from_slice(&event[64..70]);
    let mut old = None;
    for seq in [5, 8] {
        event[4] = seq;
        event[43] = 1;
        let (ch, body) = bus.receive(&event)?;
        let Frame::Associated(now) = link.receive(ch, body)? else {
            return Err(Error::Protocol);
        };
        if let Some(last) = old {
            assert!(link.keys_installed(last).is_err());
        }
        data[16..].copy_from_slice(&[0x88, 0x8e, 2, 1, 0, 0]);
        assert!(matches!(link.receive(2, &data)?, Frame::Eapol(_)));
        link.send_eapol(now, bus, &data[4..], &mut wire, |_| Ok(()))?;
        data[16..18].copy_from_slice(&[8, 0]);
        assert!(link.receive(2, &data).is_err());
        link.keys_installed(now)?;
        link.transmit(bus, &data[4..], &mut wire, |_| Ok(()))?;
        wire[4] = seq + 1;
        wire[9] = 10;
        let (ch, body) = bus.receive(&wire)?;
        assert_eq!(link.receive(ch, body)?, Frame::Ethernet(&data[4..]));
        event[4] = seq + 2;
        event[43] = 0;
        let (ch, body) = bus.receive(&event)?;
        assert_eq!(link.receive(ch, body)?, Frame::Disconnected);
        assert!(link.receive(2, &data).is_err());
        old = Some(now);
    }
    Ok(())
}
