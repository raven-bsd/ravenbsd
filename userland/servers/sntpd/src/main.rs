// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pi wall-clock service using the existing resolver, UDP transport and clock setter.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use core::net::Ipv4Addr;
    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, Timespec, clock};
    use raven_proto_net::{Call, Endpoint, Response, SocketRequest};
    use raven_scheme::Client;
    use raven_sntpd::{
        Action, Discipline, HEADER_LEN, Measurement, add_ns, measure, offset_ns, request,
    };
    use resolvd::proto::{Address, QTYPE_A, Query, Reply, STATUS_OK};
    use resolvd::udp::{monotonic_ns, receive};

    raven_rt::entry!(main);

    const PORT: u16 = 123;
    const NS: u64 = 1_000_000_000;
    const RESPONSE_NS: u64 = 2 * NS;
    const UDP_HEADER: usize = 17;
    const SYNC_INTERVAL_SECONDS: u64 = 600;

    struct Candidate {
        measurement: Measurement,
        measured_monotonic_ns: u64,
    }

    fn main(args: raven_rt::Args) -> i32 {
        let client = Client::new();
        let mut discipline = Discipline::new();
        let mut previously_synchronized = false;
        let mut retry = 2;
        loop {
            let mut best: Option<Candidate> = None;
            let mut last_error = Errno::EINVAL;
            for name in args.iter().skip(1) {
                match query_server(&client, name) {
                    Ok(candidate) => {
                        let replace = best.as_ref().is_none_or(|current| {
                            (
                                candidate.measurement.stratum,
                                candidate.measurement.delay_ns,
                            ) < (current.measurement.stratum, current.measurement.delay_ns)
                        });
                        if replace {
                            best = Some(candidate);
                        }
                    }
                    Err(error) => last_error = error,
                }
            }
            let result = match best {
                Some(candidate) => apply(&mut discipline, candidate),
                None => Err(last_error),
            };
            let delay = match result {
                Ok(()) => {
                    if !previously_synchronized {
                        let _ = raven_rt::sys::log_write(b"sntpd: wall clock synchronized");
                        previously_synchronized = true;
                    }
                    retry = 2;
                    SYNC_INTERVAL_SECONDS
                }
                Err(error) => {
                    let text = format!("sntpd: time unavailable: {}", error.description());
                    let _ = raven_rt::sys::log_write(text.as_bytes());
                    let delay = retry;
                    retry = (retry * 2).min(60);
                    delay
                }
            };
            let _ = raven_rt::nanosleep(delay * NS);
        }
    }

    fn query_server(client: &Client, name: &str) -> Result<Candidate, Errno> {
        let (measurement, measured_monotonic_ns) = synchronize(client, name)?;
        Ok(Candidate {
            measurement,
            measured_monotonic_ns,
        })
    }

    fn apply(discipline: &mut Discipline, candidate: Candidate) -> Result<(), Errno> {
        let now_ns = monotonic_ns()?;
        let elapsed = now_ns.saturating_sub(candidate.measured_monotonic_ns);
        let target = add_ns(candidate.measurement.time, elapsed).ok_or(Errno::EINVAL)?;
        let local = raven_rt::sys::clock_get(clock::REALTIME)?;
        let offset_ns = offset_ns(target, local).ok_or(Errno::EINVAL)?;
        let mut adjust = clock::Adjust::default();
        raven_rt::sys::clock_adjust(&mut adjust)?;
        let (action, next) = discipline.plan(
            target,
            offset_ns,
            now_ns,
            adjust.old_offset_ns,
            adjust.old_frequency_ppb,
        );
        match action {
            Action::Step { target } => set_clock(target)?,
            Action::Slew {
                offset_ns,
                frequency_ppb,
            } => {
                adjust.flags = clock::ADJUST_OFFSET | clock::ADJUST_FREQUENCY;
                adjust.offset_ns = offset_ns;
                adjust.frequency_ppb = frequency_ppb;
                raven_rt::sys::clock_adjust(&mut adjust)?;
            }
        }
        *discipline = next;
        Ok(())
    }

    fn set_clock(time: Timespec) -> Result<(), Errno> {
        // SAFETY: CLOCK_SET copies the live native timespec; the kernel checks effective uid.
        let raw = unsafe {
            raven_rt::sys::syscall2(0x09, clock::REALTIME as usize, &raw const time as usize)
        };
        Errno::from_ret(raw).map(|_| ())
    }

    fn synchronize(client: &Client, name: &str) -> Result<(Measurement, u64), Errno> {
        let ip = resolve(client, name)?.octets();
        let peer = Endpoint { ip, port: PORT };
        let path = format!("net:udp/{}:{PORT}", Ipv4Addr::from(ip));
        let socket = client.open(&path, 3)?;
        let result = exchange(client, socket, peer);
        let _ = client.close(socket);
        result
    }

    fn resolve(client: &Client, name: &str) -> Result<Ipv4Addr, Errno> {
        if let Ok(ip) = name.parse() {
            return Ok(ip);
        }
        let mut request = [0; 258];
        let len = Query {
            qtype: QTYPE_A,
            name,
        }
        .encode(&mut request)
        .map_err(|_| Errno::EINVAL)?;
        let handle = client.open("resolv:", 1)?;
        let mut response = [0; 256];
        let result = client.call(handle, &request[..len], &mut response);
        let _ = client.close(handle);
        let reply = Reply::decode(&response[..result?]).map_err(|_| Errno::EPROTO)?;
        if reply.status != STATUS_OK || reply.qtype != QTYPE_A {
            return Err(Errno::ENOENT);
        }
        reply
            .records
            .iter()
            .find_map(|record| match record.address {
                Address::V4(ip) => Some(Ipv4Addr::from(ip)),
                _ => None,
            })
            .ok_or(Errno::ENOENT)
    }

    fn exchange(
        client: &Client,
        socket: Handle,
        peer: Endpoint,
    ) -> Result<(Measurement, u64), Errno> {
        let mut origin = [0; 8];
        if raven_rt::sys::getrandom_nonblock(&mut origin)? != origin.len() || origin == [0; 8] {
            return Err(Errno::EIO);
        }
        let mut response = [0; 256];
        // net: requires an explicit UDP source port. Select one from the dynamic range.
        let port = 49_152 | (u16::from_be_bytes([origin[0], origin[1]]) & 0x3fff);
        let bound = control(
            client,
            socket,
            SocketRequest::Call(Call::Bind(Endpoint { ip: [0; 4], port })),
            &mut response,
        )?;
        if Response::decode(bound) != Ok(Response::Ok) {
            return Err(Errno::EIO);
        }
        let header = request(origin);
        let start = monotonic_ns()?;
        let sent = control(
            client,
            socket,
            SocketRequest::Write {
                data: &header,
                to: Some(peer),
            },
            &mut response,
        )?;
        if !matches!(Response::decode(sent), Ok(Response::Write { len }) if len as usize == HEADER_LEN)
        {
            return Err(Errno::EIO);
        }
        receive(client, socket, start.saturating_add(RESPONSE_NS), || {
            let reply = control(
                client,
                socket,
                SocketRequest::Read {
                    len: (response.len() - UDP_HEADER) as u32,
                },
                &mut response,
            )?;
            let received_ns = monotonic_ns()?;
            let elapsed = received_ns.saturating_sub(start);
            if elapsed >= RESPONSE_NS {
                return Err(Errno::ETIMEDOUT);
            }
            if let Some((head, body)) = reply.split_at_checked(UDP_HEADER) {
                if matches!(Response::decode(head), Ok(Response::Read { len, from: Some(from) }) if len as usize == body.len() && from == peer)
                    && let Some(measurement) = measure(body, origin, elapsed)
                {
                    return Ok(Some((measurement, received_ns)));
                }
                Ok(None)
            } else {
                match Response::decode(reply) {
                    Ok(Response::Err(error)) => Err(error),
                    _ => Err(Errno::EPROTO),
                }
            }
        })
    }

    fn control<'a>(
        client: &Client,
        socket: Handle,
        request: SocketRequest<'_>,
        response: &'a mut [u8],
    ) -> Result<&'a [u8], Errno> {
        let mut buffer = [0; 96];
        let len = request.encode(&mut buffer).map_err(|_| Errno::EPROTO)?;
        let count = client.call(socket, &buffer[..len], response)?;
        response.get(..count).ok_or(Errno::EPROTO)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
