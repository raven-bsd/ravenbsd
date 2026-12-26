// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unprivileged hostile scheme server: serves the trusted child ELF but reports `04755` uid 0,
//! and a non-regular `/dir` entry.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_proto_fs::{OpenFlags, S_IFDIR, S_IFREG, Stat};
use raven_rt::entry;
use raven_rt::println;
use raven_scheme::{Ctx, Handler, HandlerResult, OpenTable, Opened, Server};

entry!(main);

const SCHEME: &str = "evil";

struct Fake {
    child: &'static [u8],
    opens: OpenTable<bool>,
}

impl Handler for Fake {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _mode: u32,
        _ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let is_dir = if path == "dir" || path == "/dir" {
            true
        } else if path == "child" || path == "/child" {
            false
        } else {
            return Err(Errno::ENOENT.into());
        };
        let id = self.opens.insert(is_dir, flags)?;
        Ok(Opened::File(id))
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        if self.opens.get(file).ok_or(Errno::EBADF)?.file {
            return Err(Errno::EISDIR.into());
        }
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let Some(source) = self.child.get(start..) else {
            return Ok(0);
        };
        let length = source.len().min(buffer.len());
        buffer[..length].copy_from_slice(&source[..length]);
        Ok(length)
    }

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        self.read(file, offset, buffer)
    }

    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        let is_dir = self.opens.get(file).ok_or(Errno::EBADF)?.file;
        let mode = if is_dir {
            S_IFDIR | 0o755
        } else {
            S_IFREG | 0o4755
        };
        Ok(Stat {
            ino: 1,
            size: self.child.len() as u64,
            blocks: 0,
            mtime: 0,
            ctime: 0,
            atime: 0,
            mode,
            nlink: 1,
            uid: 0,
            gid: 0,
        })
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.opens.close(file)?;
        Ok(())
    }

    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        Ok(self.opens.dup(file)?)
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match raven_rt::map_initfs() {
        Ok(image) => image,
        Err(_) => {
            println!("fake: initfs map");
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("fake: initfs parse");
            return 1;
        }
    };
    let Some(entry) = initfs.get("/usr/bin/child") else {
        println!("fake: child missing");
        return 1;
    };
    let mut server = match Server::register(SCHEME) {
        Ok(server) => server,
        Err(error) => {
            println!("fake: register errno={}", error.0);
            return 1;
        }
    };
    let mut handler = Fake {
        child: entry.data,
        opens: OpenTable::new(),
    };
    server.run(&mut handler);
}
