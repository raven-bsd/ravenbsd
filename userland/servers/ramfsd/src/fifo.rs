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
    fn readers_present(&mut self, write: Handle) -> bool;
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

    fn readers_present(&mut self, _write: Handle) -> bool {
        false
    }
}

struct FifoPipe {
    read: Option<Handle>,
    write: Handle,
    /// A reader has opened at least once; distinguishes "no reader yet" from "client reader
    /// closed" when the server still holds the read template.
    reader_seen: bool,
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

    fn ensure(&mut self, ino: u64) -> Result<(), Errno> {
        if self.pipes.contains_key(&ino) {
            return Ok(());
        }
        let (read, write) = self.backend.pipe()?;
        self.pipes.insert(
            ino,
            FifoPipe {
                read: Some(read),
                write,
                reader_seen: false,
            },
        );
        Ok(())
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
        self.ensure(ino)?;
        #[cfg(target_os = "none")]
        {
            let (seen, read, write) = self
                .pipes
                .get(&ino)
                .map(|pipe| (pipe.reader_seen, pipe.read, Some(pipe.write)))
                .unwrap_or((false, None, None));
            let present = write.is_some_and(|write| self.backend.readers_present(write));
            raven_rt::println!(
                "ramfsd: fifo-open ino={ino} r={readable} w={writable} nb={nonblock} seen={seen} read={read:?} write={write:?} present={present}"
            );
        }
        if readable {
            let (read, write, _) = {
                let pipe = self.pipes.get_mut(&ino).ok_or(Errno::EBADF)?;
                (pipe.read, pipe.write, pipe.reader_seen)
            };
            if let Some(read) = read {
                let client = self.backend.dup(read, CLIENT_READ)?;
                self.backend.close(read);
                let pipe = self.pipes.get_mut(&ino).ok_or(Errno::EBADF)?;
                pipe.read = None;
                pipe.reader_seen = true;
                return Ok(client);
            }
            let reader_seen = self
                .pipes
                .get(&ino)
                .map(|pipe| pipe.reader_seen)
                .ok_or(Errno::EBADF)?;
            if reader_seen && self.backend.readers_present(write) {
                return Err(Errno::EBUSY);
            }
            self.backend.close(write);
            let (read, write) = self.backend.pipe()?;
            {
                let pipe = self.pipes.get_mut(&ino).ok_or(Errno::EBADF)?;
                pipe.write = write;
                pipe.read = Some(read);
                pipe.reader_seen = true;
            }
            let client = self.backend.dup(read, CLIENT_READ)?;
            self.backend.close(read);
            let pipe = self.pipes.get_mut(&ino).ok_or(Errno::EBADF)?;
            pipe.read = None;
            return Ok(client);
        }
        let (write, reader_seen) = {
            let pipe = self.pipes.get_mut(&ino).ok_or(Errno::EBADF)?;
            (pipe.write, pipe.reader_seen)
        };
        if nonblock && !(reader_seen && self.backend.readers_present(write)) {
            return Err(Errno::ENXIO);
        }
        self.backend.dup(write, CLIENT_WRITE)
    }
}

#[cfg(target_os = "none")]
mod real {
    use super::{FifoBackend, Handle, Rights};
    use raven_abi::errno::Errno;
    use raven_rt::event::{EventQueue, EvqEvent, HUP};
    use raven_rt::pipe::{O_NONBLOCK, pipe2};
    use raven_rt::{handle_close, handle_dup};

    /// The target backend: kernel pipe ends plus the pipe event source.
    pub struct RealFifo {
        queue: EventQueue,
    }

    impl RealFifo {
        /// Create the FIFO backend and its pipe readiness queue.
        pub fn new() -> Result<Self, Errno> {
            Ok(Self {
                queue: EventQueue::create()?,
            })
        }
    }

    impl FifoBackend for RealFifo {
        fn pipe(&mut self) -> Result<(Handle, Handle), Errno> {
            let (read, write) = pipe2(O_NONBLOCK)?;
            if let Err(error) = self.queue.add(write, HUP, u64::from(write.0)) {
                let _ = handle_close(read);
                let _ = handle_close(write);
                return Err(error);
            }
            Ok((read, write))
        }

        fn dup(&mut self, handle: Handle, rights: Rights) -> Result<Handle, Errno> {
            handle_dup(handle, rights)
        }

        fn close(&mut self, handle: Handle) {
            let _ = self.queue.delete(handle);
            let _ = handle_close(handle);
        }

        fn readers_present(&mut self, write: Handle) -> bool {
            let mut events = [EvqEvent::default(); 8];
            let count = self.queue.wait(&mut events, 1_000_000).unwrap_or(0);
            for event in &events[..count] {
                if event.cookie == u64::from(write.0) && event.events & HUP != 0 {
                    return false;
                }
            }
            true
        }
    }
}

#[cfg(target_os = "none")]
pub use real::RealFifo;

#[cfg(test)]
#[path = "fifo_ut.rs"]
mod tests;
