// SPDX-License-Identifier: BSD-3-Clause
//! Optional separate-process smoke test. No device grants or host protocols.
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_fs::OpenFlags;
use raven_rt::{console_println, input::InputWait, nanosleep};
use raven_scheme::Client;

const PATH: &str = "plat:hci/0";

fn receive(client: &Client, fd: Handle, wait: &InputWait, out: &mut [u8]) -> Result<usize, Errno> {
    for _ in 0..10 {
        match client.read(fd, 0, out) {
            Err(Errno::EAGAIN) => wait.wait(),
            result => return result,
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn check(client: &Client, fd: Handle) -> Result<(), Errno> {
    if client.open_flags(PATH, OpenFlags::READ_WRITE) != Err(Errno::EBUSY) {
        return Err(Errno::EPROTO);
    }
    let control = client.open_flags("plat:bluetooth", OpenFlags::READ_WRITE)?;
    for op in [1u32, 6, 9, 921600] {
        if client.write(control, 0, &op.to_le_bytes()) != Err(Errno::EBUSY) {
            return Err(Errno::EPROTO);
        }
    }
    client.close(control)?;
    let wait = InputWait::subscribe(fd);
    let mut packet = [0; 258];
    for attempt in 0..10 {
        match client.write(fd, 0, &[1, 3, 12, 0]) {
            Err(Errno::EAGAIN) if attempt < 9 => wait.wait(),
            Ok(4) => break,
            Ok(_) => return Err(Errno::EIO),
            Err(e) => return Err(e),
        }
    }
    if receive(client, fd, &wait, &mut packet[..3]) != Err(Errno::EMSGSIZE) {
        return Err(Errno::EPROTO);
    }
    let n = receive(client, fd, &wait, &mut packet)?;
    if !matches!(&packet[..n], [4, 14, 4, 1..=255, 3, 12, 0]) {
        return Err(Errno::EPROTO);
    }
    if client.write(fd, 0, &[1, 1, 16, 0])? != 4 {
        return Err(Errno::EIO);
    }
    let n = receive(client, fd, &wait, &mut packet)?;
    if !matches!(&packet[..n], [4, 14, 12, 1..=255, 1, 16, 0, ..]) {
        return Err(Errno::EPROTO);
    }
    console_println!(
        "bthost: exclusive open, management exclusion, Reset and Read Local Version passed"
    );
    Ok(())
}

pub fn run() -> Result<(), Errno> {
    let client = Client::new();
    let first = client.open_flags(PATH, OpenFlags::READ_WRITE)?;
    check(&client, first)?;
    client.close(first)?;
    for _ in 0..240 {
        match client.open_flags(PATH, OpenFlags::READ_WRITE) {
            Err(Errno::EBUSY) => nanosleep(250_000_000)?,
            result => {
                let second = result?;
                check(&client, second)?;
                console_println!("bthost: reacquired after close; exiting with lease open");
                // Exercise kernel last-close on process termination.
                return Ok(());
            }
        }
    }
    Err(Errno::ETIMEDOUT)
}
