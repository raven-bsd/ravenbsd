// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::recovery::{RecoveryError, recover_bluetooth};
use core::cell::{Cell, RefCell};
use raven_abi::errno::Errno;
use raven_pi4::bluetooth::{Aux, Error, ShutdownGpio};
use raven_plat::Mailbox;
use std::collections::VecDeque;

#[test]
fn missing_set_reply_checks_state_before_configuring_only_bt_on() {
    struct Board {
        raw: bool,
        applied: bool,
        configs: usize,
    }
    impl Mailbox for Board {
        fn query(&mut self, tag: u32, req: &[u32], reply: &mut [u32]) -> Result<usize, Errno> {
            assert_eq!(req[0], 130);
            match tag {
                0x38041 => {
                    if self.applied {
                        self.raw = req[1] != 0;
                    }
                    return Err(Errno::EIO);
                }
                0x30041 => reply.copy_from_slice(&[0, self.raw as u32]),
                0x30043 => reply.copy_from_slice(&[0, 1, 1, 0, 0]),
                0x38043 => {
                    assert_eq!(&req[..5], &[130, 1, 1, 0, 0]);
                    self.raw = req[5] != 0;
                    self.configs += 1;
                    reply[0] = 0;
                }
                _ => panic!(),
            }
            Ok(reply.len())
        }
    }
    for applied in [false, true] {
        let mut board = Board {
            raw: true,
            applied,
            configs: 0,
        };
        let time = Cell::new(0);
        crate::recovery::cycle_power(
            ShutdownGpio::from_cells(2, 0).unwrap(),
            &mut board,
            1000,
            || Ok(time.get()),
            |ms| {
                time.set(time.get() + ms);
                Ok(())
            },
        )
        .unwrap();
        assert!(board.raw);
        assert_eq!(board.configs, if applied { 0 } else { 2 });
    }
}

struct Expander<'a> {
    events: &'a RefCell<Vec<&'static str>>,
    raw: bool,
    inverted: bool,
    stuck: bool,
}

impl Mailbox for Expander<'_> {
    fn query(&mut self, tag: u32, request: &[u32], reply: &mut [u32]) -> Result<usize, Errno> {
        assert_eq!(request[0], 130, "no other expander line may be accessed");
        match tag {
            0x0003_8041 => {
                self.events
                    .borrow_mut()
                    .push(if request[1] == u32::from(!self.inverted) {
                        "power on"
                    } else {
                        "power off"
                    });
                if !self.stuck {
                    self.raw = request[1] != 0;
                }
                reply[0] = 0;
            }
            0x0003_0041 => {
                self.events.borrow_mut().push("readback");
                reply.copy_from_slice(&[0, u32::from(self.raw)]);
            }
            _ => panic!("unexpected property {tag:#x}"),
        }
        Ok(2)
    }
}

#[cfg(feature = "bluetooth-service")]
#[test]
fn worker_drains_unread_withdrawal_before_reset_or_retires_on_timeout() {
    use crate::{
        control::{IDLE, STARTING},
        host::{Lease, retire, wait_admission},
        recovery::controller_epoch,
    };
    use core::sync::atomic::{AtomicU32, Ordering};
    use pi4_radio::{discovery::Devices, hci::Link};
    use raven_pi4::{bluetooth::AuxInterrupt, radio::H4};

    const WITHDRAW: [u8; 6] = [4, 14, 3, 0, 0, 0];
    const RESET: [u8; 4] = [1, 3, 12, 0];
    struct Irq<'a> {
        time: &'a Cell<u64>,
        rx: &'a RefCell<VecDeque<u8>>,
        tx: &'a RefCell<Vec<u8>>,
        slot: &'a RefCell<Option<Lease>>,
        restore: bool,
        acks: usize,
    }
    impl AuxInterrupt for Irq<'_> {
        fn wait(&mut self, ms: u32) -> Result<(), Error> {
            assert!(self.rx.borrow().is_empty());
            assert!(self.tx.borrow().is_empty());
            assert_eq!(
                self.slot.borrow_mut().as_mut().unwrap().write(17, &RESET),
                Err(Errno::EAGAIN)
            );
            self.time.set(self.time.get() + u64::from(ms));
            match (self.restore, self.time.get()) {
                (true, 200) => self.rx.borrow_mut().extend([4, 15, 4, 0, 1]),
                (true, 300) => self.rx.borrow_mut().extend([0, 0]),
                _ => return Err(Error::Timeout),
            }
            Ok(())
        }
        fn ack(&mut self) -> Result<(), Error> {
            assert!(self.rx.borrow().is_empty());
            self.acks += 1;
            Ok(())
        }
    }

    for (late, restore) in [(false, true), (false, false), (true, true)] {
        let time = Cell::new(0);
        let events = RefCell::new(Vec::new());
        let mut board = Expander {
            events: &events,
            raw: true,
            inverted: false,
            stuck: false,
        };
        let rx = RefCell::new(VecDeque::new());
        let tx = RefCell::new(Vec::new());
        let mut uart = Aux::new(|addr, value| {
            Ok(match (addr, value) {
                (0x44, Some(_)) => 0,
                (0x54, None) => 0x60 | u32::from(!rx.borrow().is_empty()),
                (0x40, None) => u32::from(rx.borrow_mut().pop_front().unwrap()),
                (0x40, Some(b)) => {
                    assert_eq!(time.get(), 300);
                    tx.borrow_mut().push(b as u8);
                    0
                }
                _ => panic!("unexpected UART register {addr:x}"),
            })
        })
        .receive_irq()
        .unwrap();
        let mut link = Link::new(1021, 8).unwrap();
        let mut decoder = H4::<258>::default();
        assert!(link.command_allowance().is_some() && decoder.at_boundary());
        if !late {
            rx.borrow_mut().extend(WITHDRAW);
        }
        let state = AtomicU32::new(IDLE);
        let slot = RefCell::new(Some(Lease::claim(&state, 17, 1021).unwrap()));
        let mut irq = Irq {
            time: &time,
            rx: &rx,
            tx: &tx,
            slot: &slot,
            restore,
            acks: 0,
        };
        let mut inject = late;
        let now = || Ok(time.get());
        let outcome = controller_epoch(
            ShutdownGpio::from_cells(2, 0).unwrap(),
            &mut board,
            false,
            |_| Ok(()),
            |_, ()| {
                let admitted = wait_admission(
                    &mut uart,
                    &mut irq,
                    &mut decoder,
                    &mut link,
                    now,
                    || false,
                    &mut Devices::default(),
                    |uart, link, grant| {
                        // Also cover data arriving after the first empty read,
                        // while the worker is acquiring the channel lock.
                        if core::mem::take(&mut inject) {
                            rx.borrow_mut().extend(WITHDRAW);
                        }
                        slot.borrow_mut()
                            .as_mut()
                            .unwrap()
                            .try_admit(uart, link, grant)
                    },
                )?;
                assert!(admitted && restore);
                assert_eq!(time.get(), 300);
                assert_eq!(irq.acks, 2);
                assert_eq!(link.stats.received, 2);
                assert!(link.command_allowance().is_none());
                let mut channel = slot.borrow_mut();
                let lease = channel.as_mut().unwrap();
                assert_eq!(lease.write(17, &RESET), Ok(4));
                lease.transmit(|p| uart.send_fragment(p))?;
                Ok(())
            },
            || {
                drop(retire(&state, &mut *slot.borrow_mut()));
            },
            now,
            |ms| {
                time.set(time.get() + ms);
                Ok(())
            },
        )
        .unwrap();
        if restore {
            assert_eq!(outcome, Ok(()));
            assert_eq!(&tx.borrow()[..], RESET);
        } else {
            assert_eq!(outcome, Err(Error::Timeout));
            assert_eq!(time.get(), 2100); // admission deadline + BT_ON settling
            assert!(tx.borrow().is_empty());
        }
        assert!(!board.raw);
        assert!(slot.borrow().is_none());
        assert_eq!(state.load(Ordering::Acquire), STARTING);
    }
}

#[cfg(feature = "bluetooth-service")]
#[test]
fn last_close_and_fatal_error_shut_down_before_any_reload() {
    use crate::{
        control::{IDLE, STARTING},
        host::{Lease, retire},
        recovery::controller_epoch,
    };
    use core::sync::atomic::{AtomicU32, Ordering};
    for (fatal, stuck) in [(false, false), (true, false), (false, true)] {
        let events = RefCell::new(Vec::new());
        let mut board = Expander {
            events: &events,
            raw: true,
            inverted: false,
            stuck,
        };
        let gpio = ShutdownGpio::from_cells(2, 0).unwrap();
        let time = Cell::new(0);
        let now = || Ok(time.get());
        let delay = |ms| {
            time.set(time.get() + ms);
            Ok(())
        };
        let state = AtomicU32::new(IDLE);
        let slot = RefCell::new(Some(Lease::claim(&state, 17, 1021).unwrap()));
        let release = || {
            drop(retire(&state, &mut *slot.borrow_mut()));
        };
        let unavailable = || {
            assert!(slot.borrow().is_none());
            assert_eq!(state.load(Ordering::Acquire), STARTING);
            assert!(matches!(Lease::claim(&state, 18, 1021), Err(Errno::EBUSY)));
        };
        let result = controller_epoch(
            gpio,
            &mut board,
            false,
            |_| Ok(()),
            |_, ()| {
                if fatal {
                    return Err(Error::Transport);
                }
                slot.borrow_mut().as_mut().unwrap().closed = true;
                Ok(())
            },
            release,
            now,
            delay,
        );
        unavailable();
        assert_eq!(&*events.borrow(), &["power off", "readback"]);
        if stuck {
            assert_eq!(result, Err(RecoveryError::Mailbox(Errno::EIO)));
            continue;
        }
        assert_eq!(
            result.unwrap(),
            if fatal { Err(Error::Transport) } else { Ok(()) }
        );
        assert!(!board.raw);
        for error in [Errno::ENOENT, Errno::EBADMSG] {
            let result = controller_epoch(
                gpio,
                &mut board,
                true,
                |m| {
                    unavailable();
                    assert!(!m.raw);
                    Err(RecoveryError::Firmware(error))
                },
                |_, ()| -> Result<(), Error> { panic!("unverified firmware") },
                release,
                now,
                delay,
            );
            assert_eq!(result, Err(RecoveryError::Firmware(error)));
            assert!(!board.raw);
            unavailable();
        }
        // A failed download, even the final allowed attempt, ends powered off.
        let result = controller_epoch(
            gpio,
            &mut board,
            true,
            |_| Ok(()),
            |m, ()| {
                assert!(m.raw);
                unavailable();
                Err::<(), _>(Error::Timeout)
            },
            release,
            now,
            delay,
        );
        assert_eq!(result, Ok(Err(Error::Timeout)));
        unavailable();
        assert!(!board.raw);
        // Simulate fresh valid initialization and the worker publishing ready.
        controller_epoch(
            gpio,
            &mut board,
            true,
            |m| {
                assert!(!m.raw);
                Ok(())
            },
            |m, ()| {
                assert!(m.raw);
                unavailable();
                state.store(IDLE, Ordering::Release);
                let next = Lease::claim(&state, 18, 1021).unwrap();
                assert_eq!(next.check(17), Err(Errno::EPIPE));
                *slot.borrow_mut() = Some(next);
                Ok(())
            },
            release,
            now,
            delay,
        )
        .unwrap()
        .unwrap();
        unavailable();
        assert!(!board.raw);
    }
}

#[test]
fn recovers_only_after_verified_power_cycle_and_matching_rom() {
    for (inverted, stuck, early, wrong_rom) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (false, false, true, false),
        (false, false, false, true),
    ] {
        let events = RefCell::new(Vec::new());
        let time = Cell::new(0);
        let mut mailbox = Expander {
            events: &events,
            raw: !inverted,
            inverted,
            stuck,
        };
        let mut cmd = Vec::new();
        let mut rx = VecDeque::from([0xff]); // stale byte before recovery
        let mut ier = 3;
        let mut ctl = 3;
        let uart = Aux::new(|addr, value| {
            Ok(match (addr, value) {
                (0x44, Some(v)) => {
                    ier = v;
                    events.borrow_mut().push("mask UART");
                    0
                }
                (0x60, Some(v)) => {
                    ctl = v;
                    0
                }
                (0x04, None) => 6, // SPI bits are already enabled
                (0x04, Some(v)) => {
                    assert_eq!(v, 7);
                    0
                }
                (0x48, Some(6)) => {
                    rx.clear();
                    0
                }
                (0x4c | 0x50 | 0x68, Some(_)) => 0,
                (0x54, None) => 0x20 | u32::from(!rx.is_empty()),
                (0x40, None) => u32::from(rx.pop_front().unwrap()),
                (0x40, Some(b)) => {
                    assert_eq!(ctl, 0xcf);
                    assert!(time.get() >= 200);
                    cmd.push(b as u8);
                    if cmd.len() == 4 {
                        let (name, data) = match cmd.as_slice() {
                            [1, 3, 12, 0] => ("reset", vec![]),
                            [1, 1, 16, 0] => ("version", vec![9, 0, 0, 9, 15, 0, 0x19, 0x61]),
                            [1, 20, 12, 0] => {
                                let mut local = vec![0; 248];
                                local[..9].copy_from_slice(if wrong_rom {
                                    b"BCM4345C5"
                                } else {
                                    b"BCM4345C0"
                                });
                                ("name", local)
                            }
                            _ => panic!("{cmd:?}"),
                        };
                        events.borrow_mut().push(name);
                        rx.extend([4, 14, 4 + data.len() as u8, 1, cmd[1], cmd[2], 0]);
                        rx.extend(data);
                        cmd.clear();
                    }
                    0
                }
                _ => panic!("{addr:#x} {value:?}"),
            })
        });
        let result = recover_bluetooth(
            ShutdownGpio::from_cells(2, u32::from(inverted)).unwrap(),
            &mut mailbox,
            uart,
            250_000_000,
            3_000,
            || Ok(time.get()),
            |ms| {
                events.borrow_mut().push("settle");
                time.set(time.get() + ms - u64::from(early));
                Ok(())
            },
        );
        if stuck || early || wrong_rom {
            let expected = if stuck {
                RecoveryError::Mailbox(Errno::EIO)
            } else if early {
                RecoveryError::Controller(Error::Timeout)
            } else {
                RecoveryError::Controller(Error::Identity)
            };
            assert_eq!(result.err(), Some(expected));
            assert_eq!((ier, ctl), (0, 0));
        } else {
            assert!(result.is_ok());
            assert_eq!(mailbox.raw, !inverted);
            assert_eq!(
                &*events.borrow(),
                &[
                    "mask UART",
                    "power off",
                    "settle",
                    "readback",
                    "power on",
                    "settle",
                    "readback",
                    "mask UART",
                    "reset",
                    "version",
                    "name",
                ]
            );
        }
        if stuck || early {
            assert!(!events.borrow().contains(&"power on"));
        }
    }
}
