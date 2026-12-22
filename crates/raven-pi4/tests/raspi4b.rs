// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Device-model tests. Use QEMU's qtest register interface while CPUs are
//! stopped. No disk image, host network, or physical serial port is opened.
#![cfg(unix)]

use raven_pi4::bluetooth::{Aux, Error};
use raven_pi4::sdio::{
    Controller::{Emmc2, Sdio},
    MmcOwners,
};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

struct Pi {
    child: Child,
    output: BufReader<ChildStdout>,
    edges: Vec<bool>,
}

impl Drop for Pi {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Pi {
    fn start(serial: &str) -> Self {
        let mut child = Command::new(
            std::env::var("QEMU_PI4").unwrap_or_else(|_| "qemu-system-aarch64".into()),
        )
        .args([
            "-machine",
            "raspi4b",
            "-S",
            "-display",
            "none",
            "-monitor",
            "none",
            "-serial",
            "null",
            "-serial",
            serial,
            "-qtest",
            "stdio",
            "-qtest-log",
            "/dev/null",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            output,
            edges: Vec::new(),
        }
    }

    fn command(&mut self, command: &str) -> u32 {
        writeln!(self.child.stdin.as_mut().unwrap(), "{command}").unwrap();
        loop {
            let mut line = String::new();
            self.output.read_line(&mut line).unwrap();
            match line.trim() {
                "IRQ raise 0" => self.edges.push(true),
                "IRQ lower 0" => self.edges.push(false),
                "OK" => return 0,
                reply => {
                    return u32::from_str_radix(
                        reply
                            .strip_prefix("OK 0x")
                            .unwrap_or_else(|| panic!("{command}: {reply}")),
                        16,
                    )
                    .unwrap();
                }
            }
        }
    }

    fn reg(&mut self, address: u32, value: Option<u32>) -> u32 {
        if let Some(value) = value {
            self.command(&format!("writel {address:#x} {value:#x}"))
        } else {
            self.command(&format!("readl {address:#x}"))
        }
    }
}

#[test]
#[ignore = "requires QEMU with raspi4b and qtest"]
fn shared_mmc_irq() {
    const BASE: [u32; 2] = [0xfe34_0000, 0xfe30_0000];
    const TIMEOUT: u32 = 1 << 16;
    let pi = RefCell::new(Pi::start("null"));
    pi.borrow_mut()
        .command("irq_intercept_out /machine/soc/peripherals/mmc_irq_orgate");
    let reg = |source, offset, value| pi.borrow_mut().reg(BASE[source as usize] + offset, value);
    let mut hosts = MmcOwners::new();
    assert!(!hosts.claim(Sdio, 1));
    assert!(hosts.claim(Emmc2, 2));
    assert!(hosts.claim(Sdio, 1));
    let signals = |source, value: Option<u32>| {
        if value.is_some() {
            reg(source, 0x38, value);
        }
        reg(source, 0x38, None)
    };
    let card_status = |_| panic!("forced errors must not change card detection");
    let dispatch = |hosts: &mut MmcOwners<u32>| {
        hosts.fire(|source| reg(source, 0x30, None), signals, card_status)
    };
    for source in [Emmc2, Sdio] {
        reg(source, 0x34, Some(TIMEOUT));
        reg(source, 0x38, Some(TIMEOUT));
        // SDHCI Force Event for Error Interrupt Status.
        reg(source, 0x50, Some(TIMEOUT));
    }
    let [disk, wifi] = dispatch(&mut hosts);
    assert_eq!(pi.borrow().edges, [true, false]);
    assert_eq!(reg(Sdio, 0x30, None) & TIMEOUT, TIMEOUT);
    reg(Emmc2, 0x30, Some(TIMEOUT));
    // A second disk event arrives before the first ACK. SDIO is stuck.
    reg(Emmc2, 0x50, Some(TIMEOUT));
    assert!(hosts.ack(Emmc2, &disk.unwrap(), signals, card_status));
    let [late, none] = dispatch(&mut hosts);
    assert!(late.is_some() && none.is_none());
    assert!(hosts.remove(Sdio, &wifi.unwrap(), signals));
    assert!(hosts.claim(Sdio, 3));
    assert!(!hosts.ack(Sdio, &wifi.unwrap(), signals, card_status));
    reg(Emmc2, 0x30, Some(TIMEOUT));
    assert!(hosts.ack(Emmc2, &late.unwrap(), signals, card_status));
    assert_eq!(pi.borrow().edges, [true, false, true, false]);
    assert_eq!(reg(Sdio, 0x38, None), 0);
    assert_eq!(reg(Emmc2, 0x38, None), TIMEOUT);
}

#[test]
#[ignore = "requires QEMU with raspi4b and qtest"]
fn identification_clock_leaves_disk_untouched() {
    let mut pi = Pi::start("null");
    let disk = [0x28, 0x2c, 0x30, 0x34, 0x38].map(|reg| pi.reg(0xfe340000 + reg, None));
    let deadline = Instant::now() + Duration::from_secs(2);
    let rate = raven_pi4::sdio::initialize_host(
        &mut |offset, value| Ok(pi.reg(0xfe300000 + offset as u32, value)),
        100_000_000,
        || {
            if Instant::now() < deadline {
                Ok(())
            } else {
                Err(raven_pi4::sdio::Error::Timeout)
            }
        },
    )
    .unwrap();
    assert!((1..=400_000).contains(&rate));
    assert_eq!(pi.reg(0xfe300038, None), 0);
    assert_eq!(
        disk,
        [0x28, 0x2c, 0x30, 0x34, 0x38].map(|reg| pi.reg(0xfe340000 + reg, None))
    );
}

#[test]
#[ignore = "requires QEMU with raspi4b and qtest"]
fn aux_h4_reset() {
    let path = std::env::temp_dir().join(format!("raven-aux-{}.sock", std::process::id()));
    let server = UnixListener::bind(&path).unwrap();
    let mut pi = Pi::start(&format!("unix:{}", path.display()));
    let ready = pi.reg(0xfe21_5054, None);
    std::fs::remove_file(path).unwrap();
    assert_ne!(ready & 0x20, 0);
    server.set_nonblocking(true).unwrap();
    let (mut serial, _) = server.accept().unwrap();
    serial
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let controller = std::thread::spawn(move || {
        let mut reset = [0; 4];
        serial.read_exact(&mut reset).unwrap();
        assert_eq!(reset, [1, 3, 12, 0]);
        serial.write_all(&[4, 14, 4, 1, 3, 12, 0]).unwrap();
        serial
    });
    let mut aux = Aux::new(|offset: usize, value| Ok(pi.reg(0xfe21_5000 + offset as u32, value)));
    aux.configure(250_000_000, 115_200).unwrap();
    let mut event = [0; 258];
    let deadline = Instant::now() + Duration::from_secs(3);
    let n = aux
        .exchange(&[1, 3, 12, 0], &mut event, || {
            if Instant::now() >= deadline {
                Err(Error::Transport)
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert_eq!(&event[..n], &[4, 14, 4, 1, 3, 12, 0]);
    let mut serial = controller.join().unwrap();
    let mut rx = aux.receive_irq().unwrap();
    let mut buf = [0; 3];
    assert_eq!(rx.drain(&mut buf), Ok(0));
    let disconnected = [4, 5, 4, 0, 9, 0, 19];
    serial.write_all(&disconnected).unwrap();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while received.len() < disconnected.len() {
        assert!(Instant::now() < deadline);
        let count = rx.drain(&mut buf).unwrap();
        received.extend_from_slice(&buf[..count]);
    }
    assert_eq!(received, disconnected);
    assert_eq!(rx.drain(&mut buf), Ok(0));
    let read_buffers = [1, 5, 16, 0];
    assert_eq!(rx.queue_tx(&read_buffers), Ok(true));
    assert_eq!(rx.drain_tx(2), Ok(2));
    assert_eq!(rx.drain_tx(2), Ok(2));
    let mut command = [0; 4];
    serial.read_exact(&mut command).unwrap();
    assert_eq!(command, read_buffers);
    rx.stop().unwrap();
    drop(rx);
    assert_eq!(pi.reg(0xfe21_5044, None) & 3, 0);
}
