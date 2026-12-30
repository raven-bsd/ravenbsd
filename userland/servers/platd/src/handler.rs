// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `plat:` scheme handler.

use alloc::collections::BTreeMap;

use raven_abi::errno::Errno;
use raven_plat::gpio::{Function, PinConfig, Pull};
use raven_plat::protocol::{
    GPIO_LEVEL, GPIO_SET_FUNCTION, GPIO_SET_LEVEL, GPIO_SET_PULL, Resource, parse_resource,
};
use raven_plat::{BoardInfo, GpioArbiter, MAX_RNG_BYTES, Platform};
use raven_proto_fs::{S_IFCHR, Stat};
use raven_rt::console_println;
use raven_scheme::{Ctx, Handler, HandlerResult, Opened};

// RECV dequeues from the whole process. Keep a single dispatcher, including
// during PCI startup.
#[cfg(feature = "bluetooth-service")]
use raven_platd::BT_CONTROL;
#[cfg(feature = "bluetooth-service")]
use raven_platd::aux::endpoint;
#[cfg(feature = "bluetooth-service")]
use raven_scheme::{CallReply, namespace::require_exact};
const HOST_BIT: u64 = 1 << 63;

struct OpenFile {
    resource: Resource,
}

/// One `platd` handler over a backend.
pub struct PlatHandler<P: Platform> {
    pub(crate) backend: P,
    board: Option<BoardInfo>,
    arbiter: GpioArbiter,
    files: BTreeMap<u64, OpenFile>,
    next_file: u64,
}

impl<P: Platform> PlatHandler<P> {
    /// Create a handler for `backend`.
    pub fn new(backend: P) -> Self {
        Self {
            backend,
            board: None,
            arbiter: GpioArbiter::new(),
            files: BTreeMap::new(),
            next_file: raven_platd::FIRST_RESOURCE,
        }
    }

    fn board_info(&mut self) -> Result<BoardInfo, Errno> {
        if let Some(board) = self.board {
            return Ok(board);
        }
        let board = self.backend.board_info()?;
        self.board = Some(board);
        Ok(board)
    }

    fn configure(
        &mut self,
        file: u64,
        pin: u8,
        change: impl FnOnce(&mut PinConfig),
    ) -> Result<(), Errno> {
        let Some(mut config) = self.arbiter.config(pin) else {
            return Err(Errno::EINVAL);
        };
        change(&mut config);
        self.arbiter.configure(pin, file, config)?;
        self.backend.gpio_apply(pin, config)
    }
}

impl<P: Platform> Handler for PlatHandler<P> {
    fn open(&mut self, path: &str, _flags: u32, _mode: u32, _ctx: &Ctx) -> HandlerResult<Opened> {
        #[cfg(feature = "bluetooth-service")]
        if path == "bluetooth" {
            if _ctx.credentials.euid != 0 {
                return Err(Errno::EACCES.into());
            }
            return Ok(Opened::File(BT_CONTROL));
        }
        let file = self.next_file;
        if file >= HOST_BIT {
            return Err(Errno::EMFILE.into());
        }
        self.next_file += 1;
        #[cfg(feature = "bluetooth-service")]
        if path == "hci/0" {
            require_exact(_ctx.request, "plat")?;
            if _flags != u32::from(raven_proto_fs::OpenFlags::READ_WRITE.to_wire()) {
                return Err(Errno::EINVAL.into());
            }
            let cookie = file | HOST_BIT;
            endpoint::open(cookie)?;
            return Ok(Opened::File(cookie));
        }
        let resource = parse_resource(path)?;
        if let Resource::Gpio(pin) = resource {
            match self.arbiter.claim(pin, file) {
                Ok(()) => console_println!("platd: claim pin={pin}"),
                Err(Errno::EBUSY) => {
                    console_println!("platd: conflict pin={pin}");
                    return Err(Errno::EBUSY.into());
                }
                Err(error) => return Err(error.into()),
            }
            if let Err(error) = self.backend.gpio_apply(pin, PinConfig::default()) {
                let _ = self.arbiter.release(pin, file);
                return Err(error.into());
            }
        }
        self.files.insert(file, OpenFile { resource });
        Ok(Opened::File(file))
    }

    #[cfg(feature = "bluetooth-service")]
    fn read_with(
        &mut self,
        file: u64,
        offset: u64,
        out: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        if file & HOST_BIT == 0 {
            return self.read(file, offset, out);
        }
        require_exact(ctx.request, "plat")?;
        Ok(endpoint::read(file, out)?)
    }

    #[cfg(feature = "bluetooth-service")]
    fn write_with(
        &mut self,
        file: u64,
        offset: u64,
        data: &[u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        if file & HOST_BIT == 0 {
            return self.write(file, offset, data);
        }
        require_exact(ctx.request, "plat")?;
        Ok(endpoint::write(file, data)?)
    }

    #[cfg(feature = "bluetooth-service")]
    fn call_with(
        &mut self,
        file: u64,
        req: &[u8],
        reply: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        if file & HOST_BIT == 0 {
            return self.call_attach(file, req, reply);
        }
        require_exact(ctx.request, "plat")?;
        if req != raven_rt::input::INPUT_EVENT {
            return Err(Errno::ENOSYS.into());
        }
        endpoint::subscribe(file, reply.len())
    }

    fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        #[cfg(feature = "bluetooth-service")]
        if file == BT_CONTROL {
            return Ok(raven_platd::aux::service::read(buffer));
        }
        let resource = self
            .files
            .get(&file)
            .map(|open| open.resource)
            .ok_or(Errno::EBADF)?;
        match resource {
            Resource::Model => copy_u32(self.board_info()?.model, buffer),
            Resource::Revision => copy_u32(self.board_info()?.revision, buffer),
            Resource::Serial => copy_u64(self.board_info()?.serial, buffer),
            Resource::Mac => copy_bytes(&self.board_info()?.mac, buffer),
            Resource::RadioClock { sdio } => copy_u32(self.backend.radio_clock(sdio)?, buffer),
            Resource::Clock(id) => {
                let rate = self.backend.clock_rate(id)?;
                copy_u32(rate, buffer)
            }
            Resource::Power(id) => {
                let state = self.backend.power_state(id)?;
                copy_u32(state, buffer)
            }
            Resource::Rng => {
                let length = buffer.len().min(MAX_RNG_BYTES);
                let destination = buffer.get_mut(..length).ok_or(Errno::E2BIG)?;
                Ok(self.backend.rng_fill(destination)?)
            }
            Resource::Gpio(pin) => {
                let level = self.backend.gpio_level(pin)?;
                let slot = buffer.first_mut().ok_or(Errno::E2BIG)?;
                *slot = u8::from(level);
                Ok(1)
            }
            Resource::XhciReset(address) => {
                self.backend.notify_xhci_reset(address)?;
                copy_u32(address, buffer)
            }
        }
    }

    #[cfg(feature = "bluetooth-service")]
    fn write(&mut self, file: u64, _: u64, data: &[u8]) -> HandlerResult<usize> {
        if file != BT_CONTROL {
            return Err(Errno::EBADF.into());
        }
        raven_platd::aux::service::request(data)?;
        Ok(data.len())
    }

    fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        let resource = self
            .files
            .get(&file)
            .map(|open| open.resource)
            .ok_or(Errno::EBADF)?;
        let Resource::Gpio(pin) = resource else {
            return Err(Errno::ENOSYS.into());
        };
        let command = request.first().copied().ok_or(Errno::EINVAL)?;
        let argument = request.get(1).copied().unwrap_or(0);
        match command {
            GPIO_SET_FUNCTION => {
                let function = Function::from_bits(u32::from(argument))?;
                self.configure(file, pin, |config| config.function = function)?;
                Ok(0)
            }
            GPIO_SET_PULL => {
                let pull = Pull::from_bits(u32::from(argument))?;
                self.configure(file, pin, |config| config.pull = pull)?;
                Ok(0)
            }
            GPIO_LEVEL => {
                let level = self.backend.gpio_level(pin)?;
                let slot = response.first_mut().ok_or(Errno::E2BIG)?;
                *slot = u8::from(level);
                Ok(1)
            }
            GPIO_SET_LEVEL => {
                let level = argument != 0;
                self.configure(file, pin, |config| config.level = level)?;
                Ok(0)
            }
            _ => Err(Errno::EINVAL.into()),
        }
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        #[cfg(feature = "bluetooth-service")]
        if file & HOST_BIT != 0 {
            endpoint::close(file);
            return Ok(());
        }
        if let Some(open) = self.files.remove(&file)
            && let Resource::Gpio(pin) = open.resource
        {
            let _ = self.arbiter.release(pin, file);
            console_println!("platd: release pin={pin}");
        }
        Ok(())
    }

    fn fstat(&mut self, _file: u64) -> HandlerResult<Stat> {
        #[cfg(feature = "bluetooth-service")]
        if _file == BT_CONTROL || _file & HOST_BIT != 0 {
            return Ok(Stat {
                mode: S_IFCHR | 0o600,
                nlink: 1,
                ..Stat::default()
            });
        }
        Ok(Stat {
            mode: S_IFCHR | 0o666,
            nlink: 1,
            ..Stat::default()
        })
    }
}

fn copy_u32(value: u32, buffer: &mut [u8]) -> HandlerResult<usize> {
    let destination = buffer.get_mut(..4).ok_or(Errno::E2BIG)?;
    destination.copy_from_slice(&value.to_le_bytes());
    Ok(4)
}

fn copy_u64(value: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
    let destination = buffer.get_mut(..8).ok_or(Errno::E2BIG)?;
    destination.copy_from_slice(&value.to_le_bytes());
    Ok(8)
}

fn copy_bytes(value: &[u8], buffer: &mut [u8]) -> HandlerResult<usize> {
    let destination = buffer.get_mut(..value.len()).ok_or(Errno::E2BIG)?;
    destination.copy_from_slice(value);
    Ok(value.len())
}
