// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Receive one valid UDP response under an absolute monotonic deadline.
use raven_abi::errno::Errno;

fn until<T>(
    deadline: u64,
    mut now: impl FnMut() -> Result<u64, Errno>,
    mut read: impl FnMut() -> Result<Option<T>, Errno>,
    mut wait: impl FnMut(u64) -> Result<(), Errno>,
) -> Result<T, Errno> {
    while now()? < deadline {
        match read() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => continue,
            Err(Errno::EAGAIN) => {
                let remaining = deadline.saturating_sub(now()?);
                if remaining == 0 {
                    break;
                }
                wait(remaining)?;
            }
            Err(e) => return Err(e),
        }
    }
    Err(Errno::ETIMEDOUT)
}

#[cfg(target_os = "none")]
pub use target::{monotonic_ns, receive};

#[cfg(target_os = "none")]
mod target {
    use super::*;
    use raven_abi::types::{Handle, clock};
    use raven_proto_net::{Call, Response, SocketRequest};
    use raven_rt::event::{EventQueue, EvqEvent, SIGNALED};
    use raven_rt::handle_close;
    use raven_scheme::Client;

    /// Time base for the entire exchange, independent of wall-clock changes.
    pub fn monotonic_ns() -> Result<u64, Errno> {
        let time = raven_rt::clock_get(clock::MONOTONIC)?;
        Ok((time.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(time.tv_nsec as u64))
    }

    struct Subscription {
        queue: EventQueue,
        event: Handle,
    }

    impl Subscription {
        fn new(client: &Client, socket: Handle) -> Result<Self, Errno> {
            let mut request = [0; 16];
            let len = SocketRequest::Call(Call::Event)
                .encode(&mut request)
                .map_err(|_| Errno::EPROTO)?;
            // Response::Ok followed by one installed (handle, rights) pair.
            let mut reply = [0; 14];
            let count = client.call(socket, &request[..len], &mut reply)?;
            if count != reply.len() || Response::decode(&reply[..6]) != Ok(Response::Ok) {
                return Err(Errno::EPROTO);
            }
            let event = Handle(u32::from_le_bytes(
                reply[6..10].try_into().map_err(|_| Errno::EPROTO)?,
            ));
            let queue = EventQueue::create().inspect_err(|_| {
                let _ = handle_close(event);
            })?;
            let subscription = Self { queue, event };
            queue.add(event, SIGNALED, 1)?;
            Ok(subscription)
        }
    }

    impl Drop for Subscription {
        fn drop(&mut self) {
            let _ = handle_close(self.queue.handle());
            let _ = handle_close(self.event);
        }
    }

    /// Drain invalid datagrams (`Ok(None)`) and block only on EAGAIN.
    /// A fast response needs no event handles. The first empty read arms
    /// the subscription and retries, closing the read-to-register race.
    pub fn receive<T>(
        client: &Client,
        socket: Handle,
        deadline: u64,
        read: impl FnMut() -> Result<Option<T>, Errno>,
    ) -> Result<T, Errno> {
        let mut subscription: Option<Subscription> = None;
        until(deadline, monotonic_ns, read, |ns| {
            if let Some(sub) = &subscription {
                sub.queue.wait(&mut [EvqEvent::default()], ns)?;
            } else {
                subscription = Some(Subscription::new(client, socket)?);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "udp_ut.rs"]
mod tests;
