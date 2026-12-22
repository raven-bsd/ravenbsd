// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::recovery::{RecoveryError, recover_bluetooth};
use core::cell::{Cell, RefCell};
use raven_abi::errno::Errno;
use raven_pi4::bluetooth::{Aux, Error, ShutdownGpio};
use raven_plat::Mailbox;
use std::collections::VecDeque;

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
                    "readback",
                    "settle",
                    "power on",
                    "readback",
                    "settle",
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
