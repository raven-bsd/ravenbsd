// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Diskless BCM2711 guest. Only VideoCore GPIO state is modeled: AUX MMIO,
//! GIC delivery, devd grants, PL011 and EMMC2 interrupt service are real.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;
use alloc::vec::Vec;
use raven_abi::errno::Errno;
use raven_pi4::bluetooth::{Error, Identity, ShutdownGpio};
use raven_plat::Mailbox;
use raven_platd::{aux::OwnedAux, resources, sdio_probe};
use raven_rt::{console_println, entry};
use raven_scheme::Client;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    if args.get(1) == Some("sdio-probe") {
        return match sdio_probe::run(args.get(2).unwrap_or_default()) {
            Ok(()) => 0,
            Err(error) => {
                console_println!("platd: sdio-probe deferred: {}", error.description());
                1
            }
        };
    }

    let tokens: Vec<_> = args.iter().skip(1).collect();
    let plan = resources::parse(&tokens).unwrap();
    let gpio = plan.shutdown.unwrap();
    let mut aux = OwnedAux::from_grants(plan.aux.unwrap()).unwrap();
    console_println!("platd: AUX MMIO and IRQ received");
    let client = Client::new();
    let result = run(&mut aux, gpio, &client);
    check_disk(&client, "plat:disk/done").unwrap();
    match result {
        Ok(identity) => {
            let (manufacturer, hci, lmp) = identity.version;
            console_println!("platd: BT manufacturer={manufacturer:#x} HCI={hci:#x} LMP={lmp:#x}");
            match identity.patch {
                Some(file) => console_println!("platd: BT Local Name verified: {file}"),
                None => console_println!("platd: BT no patch matches version and Local Name"),
            }
            0
        }
        Err(Error::Completion) => {
            console_println!("platd: AUX malformed HCI reply retired");
            0
        }
        Err(error) => {
            console_println!("platd: AUX owner failed: {error:?}");
            1
        }
    }
}

fn run(aux: &mut OwnedAux, gpio: ShutdownGpio, client: &Client) -> Result<Identity, Error> {
    // Same fixed core clock as the diskless SDIO/AUX readiness fixture.
    let core = 250_000_000;
    check_disk(client, "plat:disk/check").map_err(|_| Error::Transport)?;
    match aux.identify(core, 6_000) {
        Err(Error::Timeout) => {
            let mut mailbox = Expander {
                gpio,
                level: gpio.level(true),
                client,
            };
            aux.recover(&mut mailbox, gpio, core, 6_000)
                .map_err(|_| Error::Transport)?;
            let identity = aux.identify(core, 6_000)?;
            console_println!("platd: AUX IRQ live after controller recovery");
            Ok(identity)
        }
        result => result,
    }
}

fn check_disk(client: &Client, path: &str) -> Result<(), Errno> {
    for _ in 0..100 {
        match client.open(path, 1) {
            Ok(fd) => return client.close(fd),
            Err(Errno::ENOENT | Errno::ENODEV) => raven_rt::nanosleep(5_000_000)?,
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

struct Expander<'a> {
    gpio: ShutdownGpio,
    level: bool,
    client: &'a Client,
}

impl Mailbox for Expander<'_> {
    fn query(&mut self, tag: u32, request: &[u32], reply: &mut [u32]) -> Result<usize, Errno> {
        if request[0] != 128 + self.gpio.offset() {
            return Err(Errno::EINVAL);
        }
        match tag {
            0x0003_8041 => {
                self.level = request[1] != 0;
                let powered = self.level == self.gpio.level(true);
                check_disk(self.client, "plat:disk/check")?;
                console_println!("platd: PL011 live, AUX powered={powered}");
                reply[0] = 0;
            }
            0x0003_0041 => reply.copy_from_slice(&[0, u32::from(self.level)]),
            _ => return Err(Errno::ENOSYS),
        }
        Ok(2)
    }
}
