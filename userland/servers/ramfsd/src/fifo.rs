// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! FIFO pipe endpoints for `ramfsd`.
//!
//! A FIFO node opens as a kernel pipe end, not as a regular file description: the client's
//! `read`/`write` then reach the kernel pipe directly and the libc blocking emulation applies.
//! The server keeps the write template; the read template is dropped once the first reader has
//! its duplicate so the pipe's read-end count measures client readers (HUP means no reader).
//! One live reader per FIFO is the supported shape; a second concurrent reader is `EBUSY`.

use alloc::collections::BTreeMap;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};

/// Client read right plus the transfer right vfsd needs to pass the handle on.
const CLIENT_READ: Rights = Rights(Rights::READ.0 | Rights::TRANSFER.0);
/// Client write right plus the transfer right vfsd needs to pass the handle on.
const CLIENT_WRITE: Rights = Rights(Rights::WRITE.0 | Rights::TRANSFER.0);

/// The kernel operations the FIFO state needs. The target implementation uses `raven_rt`; the
/// host tests use a fake.
pub trait FifoBackend {
    /// Create a non-blocking pipe and return `(read, write)`.
    fn pipe(&mut self) -> Result<(Handle, Handle), Errno>;
    /// Duplicate `handle` with the requested rights for the client.
    fn dup(&mut self, handle: Handle, rights: Rights) -> Result<Handle, Errno>;
    /// Close a server-side handle.
    fn close(&mut self, handle: Handle);
    /// Whether the write end still has a reader (the pipe's `read_ends != 0`).
    fn readers_present(&mut self, write: Handle) -> Result<bool, Errno>;
}

/// A backend that has no pipe primitive; host tests that do not exercise FIFOs use it.
pub struct NoFifo;

impl FifoBackend for NoFifo {
    fn pipe(&mut self) -> Result<(Handle, Handle), Errno> {
        Err(Errno::ENOSYS)
    }

    fn dup(&mut self, _handle: Handle, _rights: Rights) -> Result<Handle, Errno> {
        Err(Errno::ENOSYS)
    }

    fn close(&mut self, _handle: Handle) {}

    fn readers_present(&mut self, _write: Handle) -> Result<bool, Errno> {
        Err(Errno::ENOSYS)
    }
}

struct FifoPipe {
    /// Held only while a blocking writer is waiting for its first reader.
    read: Option<Handle>,
    write: Handle,
}

/// FIFO pipe state keyed by inode.
pub struct Fifos<B: FifoBackend> {
    pipes: BTreeMap<u64, FifoPipe>,
    backend: B,
}

impl<B: FifoBackend> Fifos<B> {
    /// Create an empty FIFO table around `backend`.
    pub fn new(backend: B) -> Self {
        Self {
            pipes: BTreeMap::new(),
            backend,
        }
    }

    /// Release only templates. Already transferred endpoints belong to clients.
    pub fn release(&mut self, ino: u64) {
        if let Some(pipe) = self.pipes.remove(&ino) {
            if let Some(read) = pipe.read {
                self.backend.close(read);
            }
            self.backend.close(pipe.write);
        }
    }

    #[cfg(test)]
    /// The test backend, for handler tests that need to change reader liveness.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Open one FIFO side and return the handle to attach to the client.
    ///
    /// `O_RDWR` is not a FIFO open shape here: the server can attach one end, and a read end
    /// cannot write. It returns `EOPNOTSUPP` instead of pretending the end is bidirectional.
    pub fn open(
        &mut self,
        ino: u64,
        readable: bool,
        writable: bool,
        nonblock: bool,
    ) -> Result<Handle, Errno> {
        if readable && writable {
            return Err(Errno::EOPNOTSUPP);
        }
        if let Some(pipe) = self.pipes.get_mut(&ino) {
            if let Some(read) = pipe.read {
                if readable {
                    let client = self.backend.dup(read, CLIENT_READ)?;
                    pipe.read = None;
                    self.backend.close(read);
                    return Ok(client);
                }
                if nonblock {
                    return Err(Errno::ENXIO);
                }
                return self.backend.dup(pipe.write, CLIENT_WRITE);
            }
            if self.backend.readers_present(pipe.write)? {
                if readable {
                    return Err(Errno::EBUSY);
                }
                return self.backend.dup(pipe.write, CLIENT_WRITE);
            }
            // HUP is permanent for this generation. Never leave a stale
            // handle in the table if allocation of the next pipe fails.
            self.release(ino);
        }
        if !readable && nonblock {
            return Err(Errno::ENXIO);
        }
        let (read, write) = self.backend.pipe()?;
        let client = if readable {
            self.backend.dup(read, CLIENT_READ)
        } else {
            self.backend.dup(write, CLIENT_WRITE)
        };
        let client = client.inspect_err(|_| {
            self.backend.close(read);
            self.backend.close(write);
        })?;
        if readable {
            self.backend.close(read);
        }
        self.pipes.insert(
            ino,
            FifoPipe {
                read: (!readable).then_some(read),
                write,
            },
        );
        Ok(client)
    }
}

#[cfg(target_os = "none")]
mod real {
    use super::{FifoBackend, Handle, Rights};
    use raven_abi::errno::Errno;
    use raven_rt::event::{EventQueue, EvqEvent, HUP, WRITABLE};
    use raven_rt::pipe::{O_NONBLOCK, pipe2};
    use raven_rt::{handle_close, handle_dup};

    /// Single-threaded handler: one lazily created queue, one watch at a time.
    #[derive(Default)]
    pub struct RealFifo {
        queue: Option<EventQueue>,
    }

    impl Drop for RealFifo {
        fn drop(&mut self) {
            if let Some(queue) = self.queue.take() {
                let _ = handle_close(queue.handle());
            }
        }
    }

    impl FifoBackend for RealFifo {
        fn pipe(&mut self) -> Result<(Handle, Handle), Errno> {
            pipe2(O_NONBLOCK)
        }

        fn dup(&mut self, handle: Handle, rights: Rights) -> Result<Handle, Errno> {
            handle_dup(handle, rights)
        }

        fn close(&mut self, handle: Handle) {
            let _ = handle_close(handle);
        }

        fn readers_present(&mut self, write: Handle) -> Result<bool, Errno> {
            let queue = match self.queue {
                Some(queue) => queue,
                None => *self.queue.insert(EventQueue::create()?),
            };
            // A live reader normally means WRITABLE immediately. Only a
            // full ring can lack both levels; retain the bounded wait there.
            queue.add(write, HUP | WRITABLE, 1)?;
            let mut events = [EvqEvent::default()];
            let result = queue.wait(&mut events, 1_000_000);
            if let Err(error) = queue.delete(write) {
                self.queue = None;
                let _ = handle_close(queue.handle());
                return Err(error);
            }
            Ok(result? == 0 || events[0].events & HUP == 0)
        }
    }
}

#[cfg(target_os = "none")]
pub use real::RealFifo;

#[cfg(test)]
#[path = "fifo_ut.rs"]
mod tests;
