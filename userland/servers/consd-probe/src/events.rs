// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Exercise the real keyboard, console and login reader in an isolated guest.

use login::tty::Console;
use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED, event_signal};
use raven_rt::{nanosleep, observe, println, thread};
use raven_scheme::Client;

fn read_login(_: usize) {
    let console = Console::open().expect("open tty");
    let line = console.read_line().expect("read tty");
    assert_eq!(line, "typed");
}

pub(crate) fn run() -> i32 {
    let client = Client::new();
    let keyboard = client.open("kbd:console", 2).expect("open kbd");
    // Independent subscriptions must survive the real readers draining both queues.
    let queue = EventQueue::create().unwrap();
    let files = ["kbd:console", "tty:console"].map(|path| {
        let writer = client.open(path, 2).unwrap();
        let mut reply = [0; 8];
        assert_eq!(
            client.call(writer, b"input-event-v1", &mut reply),
            Err(Errno::EACCES)
        );
        client.close(writer).unwrap();
        let file = client.open(path, 1).unwrap();
        client.call(file, b"input-event-v1", &mut reply).unwrap();
        let event = Handle(u32::from_le_bytes(reply[..4].try_into().unwrap()));
        assert_eq!(reply[4..], Rights::READ.bits().to_le_bytes());
        assert_eq!(event_signal(event, 1), Err(Errno::EACCES));
        queue
            .add(event, SIGNALED, if path == "kbd:console" { 1 } else { 2 })
            .unwrap();
        (file, event)
    });
    let reader = thread::spawn(read_login, 0, 64 * 1024).expect("reader");
    nanosleep(100_000_000).unwrap();
    assert!(!reader.is_finished());
    // This image contains only init, usb-hid, consd and this probe.
    let pids = observe::pids().expect("PIDs");
    assert!(pids.len() >= 4);
    let before: alloc::vec::Vec<_> = pids
        .iter()
        .map(|&pid| observe::process(pid).unwrap().voluntary_switches)
        .collect();
    nanosleep(550_000_000).unwrap();
    let mut total = 0;
    for (pid, start) in pids.into_iter().zip(before) {
        let switches = observe::process(pid).unwrap().voluntary_switches - start;
        println!("console-events: pid={pid} switches={switches}");
        total += switches;
    }
    // A sleeping reader must not hold up the server's output path.
    Console::open().unwrap().write(b"output-ok\n").unwrap();
    let start = observe::system().unwrap().uptime_ns;
    assert_eq!(client.write(keyboard, 0, b"typed\n").unwrap(), 6);
    reader.join().unwrap();
    let elapsed = observe::system().unwrap().uptime_ns - start;
    println!(
        "console-events: idle switches={total} delivery-us={}",
        elapsed / 1000
    );
    assert!(total < 40, "idle console polling");
    assert!(elapsed < 200_000_000, "input needed a fallback timeout");
    let mut records = [EvqEvent::default(); 2];
    assert_eq!(queue.wait(&mut records, 50_000_000).unwrap(), 2);
    assert_eq!(records[0].cookie | records[1].cookie, 3);
    assert_eq!(queue.wait(&mut records, 5_000_000).unwrap(), 0);
    for (file, event) in files {
        client.close(file).unwrap();
        raven_rt::handle_close(event).unwrap();
    }
    raven_rt::handle_close(queue.handle()).unwrap();
    client.close(keyboard).unwrap();
    println!("console-events: ok");
    0
}
