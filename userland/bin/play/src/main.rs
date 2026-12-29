// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD `play`: stream PCM16 WAV or MP3 to `audio:out0`.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::String;
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_audio::{
        Call, Format, SampleFormat, StreamRequest, StreamResponse, StreamState,
    };
    use raven_rt::entry;
    use raven_scheme::Client;

    use raven_play::{Options, parse_args, summary};

    entry!(main);

    fn call(client: &Client, handle: Handle, call: Call) -> Result<StreamResponse, Errno> {
        let mut request = [0u8; 64];
        let length = StreamRequest::Call(call)
            .encode(&mut request)
            .map_err(|_| Errno::EINVAL)?;
        let mut response = [0u8; 64];
        let length = client.call(handle, &request[..length], &mut response)?;
        StreamResponse::decode(&response[..length]).map_err(|_| Errno::EPROTO)
    }

    fn expect_ok(client: &Client, handle: Handle, call: Call) -> Result<(), Errno> {
        match self::call(client, handle, call)? {
            StreamResponse::Ok => Ok(()),
            StreamResponse::Err(error) => Err(error),
            _ => Err(Errno::EPROTO),
        }
    }

    fn write_all(client: &Client, handle: Handle, bytes: &[u8]) -> Result<(), Errno> {
        let mut offset = 0usize;
        let mut stalled = 0;
        while offset < bytes.len() {
            match client.write(handle, 0, &bytes[offset..]) {
                Ok(0) if stalled < 300 => {
                    stalled += 1;
                    raven_rt::nanosleep(10_000_000)?;
                }
                Ok(0) => return Err(Errno::EIO),
                Ok(count) => {
                    stalled = 0;
                    offset += count;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn wait_for_boot_route(client: &Client) -> Result<(), Errno> {
        let control = client.open("audio:master", 1)?;
        let mut status = [0; 21];
        // Allow two seconds for late enumeration, then use audiod's fallback.
        // Only this optional player waits; login and other services continue.
        for _ in 0..20 {
            if client.read(control, 0, &mut status) != Ok(status.len())
                || raven_play::boot_route_ready(&status)
            {
                break;
            }
            if raven_rt::nanosleep(100_000_000).is_err() {
                break;
            }
        }
        client.close(control)
    }

    fn run(options: &Options, boot: bool) -> Result<(), Errno> {
        let resolved = raven_rt::fs::resolve(&options.path);
        let full = if resolved.contains(':') {
            resolved
        } else {
            alloc::format!("file:{resolved}")
        };
        let mut file = raven_rt::fs::open(&full, 0)?;
        let client = Client::new();
        let mut clip = Vec::new();
        if boot {
            // UFS can take longer than a period per read during boot.
            let size = file.fstat()?.size;
            if size > 4 * 1024 * 1024 {
                return Err(Errno::EINVAL);
            }
            clip.try_reserve_exact(size as usize)
                .map_err(|_| Errno::ENOMEM)?;
            clip.resize(size as usize, 0);
            for block in clip.chunks_mut(4096) {
                let mut done = 0;
                while done < block.len() {
                    let n = file.read(&mut block[done..])?;
                    if n == 0 {
                        return Err(Errno::EIO);
                    }
                    done += n;
                }
            }
            wait_for_boot_route(&client)?;
        }
        let mut remaining = clip.as_slice();
        let handle = client.open("audio:out0", 3)?;
        let mut active = None;
        let mut started = false;
        let mut frames = 0;
        let result = raven_play::decode(
            |buf| {
                if !boot {
                    return file.read(buf);
                }
                let n = buf.len().min(remaining.len());
                buf[..n].copy_from_slice(&remaining[..n]);
                remaining = &remaining[n..];
                Ok(n)
            },
            |rate, channels, bytes| {
                if let Some(previous) = active {
                    if previous != (rate, channels) {
                        return Err(Errno::EOPNOTSUPP);
                    }
                } else {
                    let format = Format {
                        rate,
                        channels,
                        sample: SampleFormat::S16Le,
                    };
                    expect_ok(&client, handle, Call::SetFormat { format })?;
                    if !boot {
                        expect_ok(&client, handle, Call::Start)?;
                        started = true;
                    }
                    active = Some((rate, channels));
                }
                for chunk in bytes.chunks(1920) {
                    write_all(&client, handle, chunk)?;
                }
                frames += bytes.len() / (2 * usize::from(channels));
                // Start with one second queued in the two-second mixer buffer.
                if !started && frames >= rate as usize {
                    expect_ok(&client, handle, Call::Start)?;
                    started = true;
                }
                Ok(())
            },
        )
        .and_then(|()| {
            if !started {
                expect_ok(&client, handle, Call::Start)?;
            }
            expect_ok(&client, handle, Call::Drain)?;
            // audiod queues at most two seconds. Allow another second for scheduling.
            for _ in 0..300 {
                match call(&client, handle, Call::GetStatus)? {
                    StreamResponse::Status(status) if status.state == StreamState::Stopped => {
                        return Ok(());
                    }
                    StreamResponse::Status(_) => raven_rt::nanosleep(10_000_000)?,
                    StreamResponse::Err(error) => return Err(error),
                    _ => return Err(Errno::EPROTO),
                }
            }
            Err(Errno::EIO)
        });
        result.and(client.close(handle))?;
        let (rate, channels) = active.ok_or(Errno::EINVAL)?;
        if !boot {
            raven_rt::println!("{}", summary(frames, rate, u16::from(channels)));
        }
        Ok(())
    }

    fn main(args: raven_rt::Args) -> i32 {
        let operands: Vec<String> = args
            .iter()
            .skip(1)
            .map(alloc::string::ToString::to_string)
            .collect();
        let options = match parse_args(&operands) {
            Ok(options) => options,
            Err(message) => {
                raven_rt::eprintln!("{message}");
                return 2;
            }
        };
        let boot = args.env_get("RAVEN_BOOT_SOUND") == Some("1");
        match run(&options, boot) {
            Ok(()) => 0,
            Err(error) => {
                // The optional service shares the login console. Report its
                // failure to the supervisor without corrupting the prompt.
                if !boot {
                    raven_rt::eprintln!("play: {}: {}", options.path, error.description());
                }
                1
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
