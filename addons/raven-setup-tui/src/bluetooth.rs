// SPDX-License-Identifier: BSD-3-Clause
use std::io::{self, Read, Write};
use std::time::Duration;

pub fn run(args: &[String]) -> io::Result<()> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let op: u32 = match words.as_slice() {
        ["status" | "stats" | "devices"] => 0,
        ["scan"] => 1,
        ["scan", "--classic"] => 2,
        ["scan", "--ble"] => 3,
        ["scan", "--ble", "--active"] => 4,
        ["bench"] => 5,
        ["bench", "--both"] => 10,
        ["bench", "--tx"] => 11,
        ["reset"] => 9,
        ["reset", "--test-recovery"] => 12,
        ["cancel"] => 6,
        [
            "baud",
            rate @ ("115200" | "230400" | "460800" | "921600" | "1500000"),
        ] => rate.parse().unwrap(),
        _ => return Err(io::Error::other(crate::dispatch::usage())),
    };
    let mut device = std::fs::OpenOptions::new()
        .read(true)
        .write(op != 0)
        .open("/dev/bluetooth")?;
    if op != 0 {
        device.write_all(&op.to_le_bytes())?;
    }
    let mut buf = vec![0; 65536];
    for _ in 0..1800 {
        let n = device.read(&mut buf)?;
        let text = String::from_utf8_lossy(&buf[..n]);
        if op == 0 || text.starts_with("ready\n") || text.starts_with("offline\n") {
            let (summary, devices) = text.split_once("Devices: ").unwrap_or((&text, ""));
            match words[0] {
                "status" | "stats" => print!("{summary}"),
                "devices" if !devices.is_empty() => print!("Devices: {devices}"),
                _ => print!("{text}"),
            }
            if text.starts_with("offline\n") {
                return Err(io::Error::other("controller offline"));
            }
            if op >= 115200 && !text.contains(&format!("requested={op} ")) {
                return Err(io::Error::other(
                    "requested rate failed; check recovery counters",
                ));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other("controller operation timed out"))
}
