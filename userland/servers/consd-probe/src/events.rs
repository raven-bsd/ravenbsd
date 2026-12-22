// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Exercise the real keyboard, console and login reader in an isolated guest.

use login::tty::Console;
use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_proto_svc::Op;
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED, event_signal};
use raven_rt::input::{INPUT_EVENT, InputWait};
use raven_rt::{nanosleep, observe, println, thread};
use raven_scheme::Client;
use raven_scheme::service::{service_generation, service_running};

fn read_login(_: usize) {
    let console = Console::open().expect("open tty");
    let line = console.read_line().expect("read tty");
    assert_eq!(line, "typed");
}

fn input_ready_at_subscribe_and_provider_exit(
    keyboard: Handle,
    queue: &EventQueue,
    files: [(Handle, Handle); 2],
) {
    let client = Client::new();
    let [(cancelled, old_event), (tty, tty_event)] = files;
    let mut records = [EvqEvent::default(); 2];
    // Keep the event capability after cancelling its file. It must not
    // receive later input, even while the tty subscription stays active.
    client.close(cancelled).unwrap();
    assert_eq!(client.write(keyboard, 0, b"queued\n"), Ok(7));
    assert_eq!(queue.wait(&mut records, 200_000_000), Ok(1));
    assert_eq!(records[0].cookie, 2);
    // The line already exists when read_line subscribes. It cannot rely
    // on a second edge to make those bytes visible.
    assert_eq!(Console::open().unwrap().read_line().unwrap(), "queued");
    assert_eq!(client.read(tty, 0, &mut [0; 8]), Err(Errno::EAGAIN));
    assert_eq!(queue.wait(&mut records, 5_000_000), Ok(0));
    queue.delete(old_event).unwrap();
    raven_rt::handle_close(old_event).unwrap();

    // An event raised between CALL and EVQ_ADD must remain observable.
    let late = client.open("kbd:console", 1).unwrap();
    let mut reply = [0; 8];
    client.call(late, INPUT_EVENT, &mut reply).unwrap();
    let event = Handle(u32::from_le_bytes(reply[..4].try_into().unwrap()));
    assert_eq!(client.write(keyboard, 0, b"edge\n"), Ok(5));
    assert_eq!(Console::open().unwrap().read_line().unwrap(), "edge");
    queue.add(event, SIGNALED, 4).unwrap();
    assert_eq!(queue.wait(&mut records, 50_000_000), Ok(2));
    assert_eq!(records[0].cookie | records[1].cookie, 6);
    assert_eq!(queue.wait(&mut records, 5_000_000), Ok(0));
    println!("console-events: queued and cancelled ok");

    // The status file deliberately implements no input subscription.
    let legacy = client.open("kbd:status", 1).unwrap();
    assert_eq!(
        client.call(legacy, INPUT_EVENT, &mut reply),
        Err(Errno::ENOSYS)
    );
    let wait = InputWait::subscribe(legacy);
    let start = observe::system().unwrap().uptime_ns;
    wait.wait();
    let elapsed = observe::system().unwrap().uptime_ns - start;
    assert!((10_000_000..200_000_000).contains(&elapsed));
    assert!(client.read(legacy, 0, &mut [0; 32]).unwrap() > 0);
    drop(wait);
    client.close(legacy).unwrap();

    let old = service_generation(&client, "usb-hid").unwrap();
    let svc = client.open("svc:/usb-hid", 1).unwrap();
    client.call(svc, &[Op::Restart.as_u8()], &mut [0]).unwrap();
    client.close(svc).unwrap();
    let start = observe::system().unwrap().uptime_ns;
    while service_generation(&client, "usb-hid").unwrap() == old
        || !service_running(&client, "usb-hid").unwrap()
    {
        assert!(observe::system().unwrap().uptime_ns - start < 3_000_000_000);
        nanosleep(10_000_000).unwrap();
    }
    assert_eq!(client.read(late, 0, &mut [0; 8]), Err(Errno::EIO));
    let _ = client.close(late);
    let _ = client.close(keyboard);
    let fresh = client.open("kbd:console", 2).unwrap();
    Console::open()
        .unwrap()
        .write(b"replacement-output\n")
        .unwrap();
    for (line, budget) in [("again\n", 1_500_000_000), ("next\n", 200_000_000)] {
        assert_eq!(client.write(fresh, 0, line.as_bytes()), Ok(line.len()));
        assert_eq!(queue.wait(&mut records, budget), Ok(1), "replacement input");
        assert_eq!(records[0].cookie, 2);
        let mut bytes = [0; 16];
        let count = client.read(tty, 0, &mut bytes).unwrap();
        assert_eq!(&bytes[..count], line.as_bytes());
        assert_eq!(client.read(tty, 0, &mut bytes), Err(Errno::EAGAIN));
        assert_eq!(queue.wait(&mut records, 5_000_000), Ok(0));
    }
    client.close(fresh).unwrap();
    client.close(tty).unwrap();
    raven_rt::handle_close(tty_event).unwrap();
    raven_rt::handle_close(event).unwrap();
    println!("console-events: legacy and replacement ok");
}

pub(crate) fn run(bluetooth: bool) -> i32 {
    let client = Client::new();
    if bluetooth {
        assert_eq!(client.open("btkbd:console", 1), Err(Errno::EACCES));
        assert_eq!(Console::open().unwrap().read_line().unwrap(), "a");
        println!("console-events: Bluetooth line through consd and raw access denied");
    }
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
    // Include the optional Bluetooth provider in the same idle budget.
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
    input_ready_at_subscribe_and_provider_exit(keyboard, &queue, files);
    raven_rt::handle_close(queue.handle()).unwrap();
    println!("console-events: ok");
    0
}
