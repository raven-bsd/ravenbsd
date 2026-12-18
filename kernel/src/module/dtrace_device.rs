// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded transport for the signed C DTrace engine's BSD ioctl ABI.

use alloc::{sync::Arc, vec::Vec};
use core::{
    ffi::{c_int, c_void},
    ptr, slice,
    sync::atomic::Ordering,
};

use raven_abi::errno::Errno;
use raven_module::{ModuleDtraceClose, ModuleDtraceIoctl, ModuleDtraceOpen};
use raven_usercopy::UserSlice;

use crate::{
    process,
    sync::IrqSpinLock,
    syscall::SyscallFrame,
    usercopy::{copy_from_user, copy_to_user},
};

const IOC_VOID: u32 = 0x2000_0000;
const IOC_OUT: u32 = 0x4000_0000;
const IOC_IN: u32 = 0x8000_0000;
const IOC_SIZE_MASK: u32 = 0x1fff;
const MAX_SESSIONS: usize = 32;

struct Device {
    open: ModuleDtraceOpen,
    ioctl: ModuleDtraceIoctl,
    close: ModuleDtraceClose,
}

struct Description {
    device: Arc<Device>,
    data: *mut c_void,
    group: u32,
}

// SAFETY: the module's cdev methods synchronize concurrent requests. The Arc
// delays destruction until all requests and the process token are released.
unsafe impl Send for Description {}
// SAFETY: callers never directly dereference the module-owned opaque object.
unsafe impl Sync for Description {}

impl Drop for Description {
    fn drop(&mut self) {
        // SAFETY: this is the last reference to the open device and pins the module.
        unsafe { (self.device.close)(self.data) };
    }
}

struct Session {
    owner: u64,
    token: usize,
    description: Arc<Description>,
}

struct Registry {
    device: Option<Arc<Device>>,
    sessions: [Option<Session>; MAX_SESSIONS],
    next_token: usize,
}

static REGISTRY: IrqSpinLock<Registry> = IrqSpinLock::new(Registry {
    device: None,
    sessions: [const { None }; MAX_SESSIONS],
    next_token: 1,
});

pub(super) extern "C" fn publish(
    open: Option<ModuleDtraceOpen>,
    ioctl: Option<ModuleDtraceIoctl>,
    close: Option<ModuleDtraceClose>,
) -> c_int {
    match (open, ioctl, close) {
        (Some(open), Some(ioctl), Some(close)) => {
            let device = Arc::new(Device { open, ioctl, close });
            let mut registry = REGISTRY.lock();
            if registry.device.is_some() {
                return c_int::from(Errno::EBUSY.0);
            }
            registry.device = Some(device);
            0
        }
        (None, None, None) => {
            let mut registry = REGISTRY.lock();
            if registry
                .device
                .as_ref()
                .is_some_and(|device| Arc::strong_count(device) != 1)
            {
                return c_int::from(Errno::EBUSY.0);
            }
            let device = registry.device.take();
            drop(registry);
            drop(device);
            0
        }
        _ => c_int::from(Errno::EINVAL.0),
    }
}

pub(crate) fn retire(owner: u64) {
    let mut retired = [const { None }; MAX_SESSIONS];
    {
        let mut registry = REGISTRY.lock();
        for (entry, destination) in registry.sessions.iter_mut().zip(&mut retired) {
            if entry.as_ref().is_some_and(|session| session.owner == owner) {
                *destination = entry.take();
            }
        }
    }
    drop(retired);
}

pub(super) fn has_sessions(owner: u64) -> bool {
    REGISTRY
        .lock()
        .sessions
        .iter()
        .flatten()
        .any(|session| session.owner == owner)
}

pub(crate) fn control(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    if frame.rdi != 2 && caller.ids.lock().euid != 0 {
        return Err(Errno::EACCES);
    }
    match frame.rdi {
        0 => open(&caller, frame.rsi),
        1 => {
            let description = {
                let mut registry = REGISTRY.lock();
                let entry = find(&mut registry.sessions, caller.id, frame.rsi)?;
                Arc::clone(&entry.as_ref().ok_or(Errno::EBADF)?.description)
            };
            ioctl(&description, frame.rdx, frame.r10)?;
            Ok(0)
        }
        2 => {
            let session = {
                let mut registry = REGISTRY.lock();
                find(&mut registry.sessions, caller.id, frame.rsi)?.take()
            };
            drop(session);
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

fn find(
    sessions: &mut [Option<Session>],
    owner: u64,
    token: u64,
) -> Result<&mut Option<Session>, Errno> {
    sessions
        .iter_mut()
        .find(|entry| {
            entry
                .as_ref()
                .is_some_and(|s| s.owner == owner && s.token as u64 == token)
        })
        .ok_or(Errno::EBADF)
}

fn open(caller: &process::Process, endpoint: u64) -> Result<usize, Errno> {
    let group = match endpoint {
        0 => b'x',
        1 => b'z',
        _ => return Err(Errno::ENXIO),
    };
    let device = REGISTRY.lock().device.clone().ok_or(Errno::ENXIO)?;
    let mut data = ptr::null_mut();
    // SAFETY: the Arc pins open and the module writes one opaque pointer on success.
    unsafe { status((device.open)(endpoint as u32, &mut data))? };
    let description = Arc::new(Description {
        device,
        data,
        group: u32::from(group),
    });
    let mut registry = REGISTRY.lock();
    if caller.exiting.load(Ordering::Acquire) {
        return Err(Errno::ESRCH);
    }
    let token = registry.next_token;
    let next_token = token
        .checked_add(1)
        .filter(|n| *n <= i32::MAX as usize)
        .ok_or(Errno::EMFILE)?;
    let entry = registry
        .sessions
        .iter_mut()
        .find(|entry| entry.is_none())
        .ok_or(Errno::EMFILE)?;
    *entry = Some(Session {
        owner: caller.id,
        token,
        description,
    });
    registry.next_token = next_token;
    Ok(token)
}

fn ioctl(description: &Description, command: u64, address: u64) -> Result<(), Errno> {
    let command = u32::try_from(command).map_err(|_| Errno::ENOTTY)?;
    let size = ((command >> 16) & IOC_SIZE_MASK) as usize;
    if (command >> 8) & 0xff != description.group
        || command & (IOC_IN | IOC_OUT) == 0
        || command & IOC_VOID != 0
        || size == 0
    {
        return Err(Errno::ENOTTY);
    }
    let user = UserSlice::new(address, size as u64)?;
    let words = size.div_ceil(size_of::<u64>());
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(words)
        .map_err(|_| Errno::ENOMEM)?;
    storage.resize(words, 0u64);
    // SAFETY: storage covers the payload and supplies native u64 alignment.
    let buffer = unsafe { slice::from_raw_parts_mut(storage.as_mut_ptr().cast::<u8>(), size) };
    if command & IOC_IN != 0 {
        copy_from_user(buffer, user)?;
    }
    // SAFETY: description and buffer remain live through the synchronous request.
    unsafe {
        status((description.device.ioctl)(
            description.data,
            command,
            buffer.as_mut_ptr().cast(),
            size,
        ))?;
    }
    if command & IOC_OUT != 0 {
        copy_to_user(user, buffer)?;
    }
    Ok(())
}

fn status(code: c_int) -> Result<(), Errno> {
    match code {
        0 => Ok(()),
        1..=4095 => Err(Errno(code as u16)),
        _ => Err(Errno::EIO),
    }
}
