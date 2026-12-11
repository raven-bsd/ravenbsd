// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! A host-test fake kernel for `raven-scheme` consumers.
//!
//! Enabled by the `testing` feature. It records requests and returns scripted client data; it is
//! not a filesystem and does not model rights beyond handing out fresh handles.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_ipc::protocol::Attachment;

use crate::kernel::Kernel;
use crate::sync::SpinLock;

struct State {
    registered: Vec<String>,
    next_handle: u32,
    requests: VecDeque<Vec<u8>>,
    sent: Vec<(Handle, Vec<u8>)>,
    open_calls: Vec<(String, u32)>,
    read_data: Vec<u8>,
    write_data: Vec<u8>,
    call_response: Vec<u8>,
    fsnode_calls: Vec<(Handle, Handle, Vec<u8>)>,
    forward_calls: Vec<(Handle, Handle, Vec<u8>)>,
    open_node_calls: Vec<(u64, u32)>,
    open_bytes_calls: Vec<(Handle, Vec<u8>, u32, u32)>,
    fsnode_response: Vec<u8>,
    set_cwd_calls: Vec<Handle>,
    cwd_path: Vec<u8>,
    open_at_calls: Vec<(Handle, u32, u32, Vec<u8>)>,
    mount_controls: Vec<(Handle, u64)>,
    bind_calls: Vec<(Handle, Handle, Handle, u32)>,
    mount_closed: Vec<Handle>,
    mount_detached: Vec<Handle>,
    fstat_data: [u8; 64],
    sent_attachments: Vec<(Handle, Vec<u8>, Vec<Attachment>)>,
    transfers: Vec<(Handle, Handle, u32)>,
    closed: Vec<Handle>,
    fail_send: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            registered: Vec::new(),
            next_handle: 0,
            requests: VecDeque::new(),
            sent: Vec::new(),
            open_calls: Vec::new(),
            read_data: Vec::new(),
            write_data: Vec::new(),
            call_response: Vec::new(),
            fsnode_calls: Vec::new(),
            forward_calls: Vec::new(),
            open_node_calls: Vec::new(),
            open_bytes_calls: Vec::new(),
            fsnode_response: Vec::new(),
            set_cwd_calls: Vec::new(),
            cwd_path: Vec::new(),
            open_at_calls: Vec::new(),
            mount_controls: Vec::new(),
            bind_calls: Vec::new(),
            mount_closed: Vec::new(),
            mount_detached: Vec::new(),
            fstat_data: [0u8; 64],
            sent_attachments: Vec::new(),
            transfers: Vec::new(),
            closed: Vec::new(),
            fail_send: false,
        }
    }
}

/// A scriptable [`Kernel`] for host tests.
#[derive(Clone)]
pub struct FakeKernel {
    state: Arc<SpinLock<State>>,
}

impl Default for FakeKernel {
    fn default() -> Self {
        Self {
            state: Arc::new(SpinLock::new(State::default())),
        }
    }
}

impl FakeKernel {
    /// Create an empty fake kernel.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one encoded server request.
    pub fn push_request(&self, packet: &[u8]) {
        self.state.lock().requests.push_back(packet.to_vec());
    }

    /// Client-to-server transfers recorded through `transfer_to_server`.
    pub fn transfers(&self) -> Vec<(Handle, Handle, u32)> {
        self.state.lock().transfers.clone()
    }

    /// Names registered through `SCHEME_REGISTER`.
    pub fn registered(&self) -> Vec<String> {
        self.state.lock().registered.clone()
    }

    /// `(path, flags)` pairs passed to `OPEN`.
    pub fn open_calls(&self) -> Vec<(String, u32)> {
        self.state.lock().open_calls.clone()
    }

    /// Bytes written through `WRITE`.
    pub fn written(&self) -> Vec<u8> {
        self.state.lock().write_data.clone()
    }

    /// Encoded responses passed to `SEND`.
    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .sent
            .iter()
            .map(|(_, bytes)| bytes.clone())
            .collect()
    }

    /// Request handles recorded by `SEND`, in send order.
    pub fn sent_handles(&self) -> Vec<Handle> {
        self.state
            .lock()
            .sent
            .iter()
            .map(|(handle, _)| *handle)
            .collect()
    }

    /// Request handles closed through `CLOSE`.
    pub fn closed(&self) -> Vec<Handle> {
        self.state.lock().closed.clone()
    }

    /// Attachments recorded by `SEND_ATTACH`: request, encoded packet and pairs.
    pub fn sent_attachments(&self) -> Vec<(Handle, Vec<u8>, Vec<Attachment>)> {
        self.state.lock().sent_attachments.clone()
    }

    /// Make `SEND`/`SEND_ATTACH` fail with `EIO`, as a request cancelled by client death does.
    pub fn set_send_failure(&self, fail: bool) {
        self.state.lock().fail_send = fail;
    }

    /// Script the data returned by `READ`.
    pub fn set_read_data(&self, data: &[u8]) {
        self.state.lock().read_data = data.to_vec();
    }

    /// Script the data returned by `CALL`.
    pub fn set_call_response(&self, data: &[u8]) {
        self.state.lock().call_response = data.to_vec();
    }

    /// Script the data returned by `FSNODE`.
    pub fn set_fsnode_response(&self, data: &[u8]) {
        self.state.lock().fsnode_response = data.to_vec();
    }

    /// `(dir, flags, mode, path)` records from `OPEN_AT`.
    pub fn open_at_calls(&self) -> Vec<(Handle, u32, u32, Vec<u8>)> {
        self.state.lock().open_at_calls.clone()
    }

    /// `(handle, id)` pairs returned by `MOUNT_CTL` kind 1.
    pub fn mount_controls(&self) -> Vec<(Handle, u64)> {
        self.state.lock().mount_controls.clone()
    }

    /// `(parent, mount, target, node_type)` records from `BIND_OFD`.
    pub fn bind_calls(&self) -> Vec<(Handle, Handle, Handle, u32)> {
        self.state.lock().bind_calls.clone()
    }

    /// Handles closed by `MOUNT_CTL` kind 2.
    pub fn mount_closed(&self) -> Vec<Handle> {
        self.state.lock().mount_closed.clone()
    }

    /// Handles detached by `MOUNT_CTL` kind 3.
    pub fn mount_detached(&self) -> Vec<Handle> {
        self.state.lock().mount_detached.clone()
    }

    /// `(target, path, flags, mode)` records from `OPEN_BYTES`.
    pub fn open_bytes_calls(&self) -> Vec<(Handle, Vec<u8>, u32, u32)> {
        self.state.lock().open_bytes_calls.clone()
    }

    /// `(cookie, flags)` records from `OPEN_NODE`.
    pub fn open_node_calls(&self) -> Vec<(u64, u32)> {
        self.state.lock().open_node_calls.clone()
    }

    /// `(parent, target, request)` triples recorded by `FORWARD_CALL`.
    pub fn forward_calls(&self) -> Vec<(Handle, Handle, Vec<u8>)> {
        self.state.lock().forward_calls.clone()
    }

    /// Script the byte path returned by `GET_CWD`.
    pub fn set_cwd_path(&self, path: &[u8]) {
        self.state.lock().cwd_path = path.to_vec();
    }

    /// Handles recorded by `SET_CWD`.
    pub fn set_cwd_calls(&self) -> Vec<Handle> {
        self.state.lock().set_cwd_calls.clone()
    }

    /// `(parent, target, request)` triples recorded by `FSNODE`.
    pub fn fsnode_calls(&self) -> Vec<(Handle, Handle, Vec<u8>)> {
        self.state.lock().fsnode_calls.clone()
    }

    /// Script the `FSTAT` record.
    pub fn set_fstat(&self, data: [u8; 64]) {
        self.state.lock().fstat_data = data;
    }
}

impl Kernel for FakeKernel {
    fn scheme_register(&self, name: &str) -> Result<(), Errno> {
        self.state.lock().registered.push(name.to_string());
        Ok(())
    }

    fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        let mut state = self.state.lock();
        state.open_calls.push((path.to_string(), flags));
        state.next_handle = state.next_handle.wrapping_add(1).max(1);
        Ok(Handle(state.next_handle))
    }

    fn read(&self, _file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let state = self.state.lock();
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let available = state.read_data.get(start..).unwrap_or(&[]);
        let length = available.len().min(buffer.len());
        buffer[..length].copy_from_slice(&available[..length]);
        Ok(length)
    }

    fn write(&self, _file: Handle, _offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        self.state.lock().write_data.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn close(&self, file: Handle) -> Result<(), Errno> {
        self.state.lock().closed.push(file);
        Ok(())
    }

    fn dup(&self, _file: Handle, _rights: u32) -> Result<Handle, Errno> {
        let mut state = self.state.lock();
        state.next_handle = state.next_handle.wrapping_add(1).max(1);
        Ok(Handle(state.next_handle))
    }

    fn fstat(&self, _file: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        *out = self.state.lock().fstat_data;
        Ok(())
    }

    fn call(&self, _file: Handle, _request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        let state = self.state.lock();
        let length = state.call_response.len().min(response.len());
        response[..length].copy_from_slice(&state.call_response[..length]);
        Ok(length)
    }

    fn open_bytes(
        &self,
        target: Handle,
        path: &[u8],
        flags: u32,
        mode: u32,
    ) -> Result<Handle, Errno> {
        self.state
            .lock()
            .open_bytes_calls
            .push((target, path.to_vec(), flags, mode));
        Ok(Handle(400 + u32::try_from(path.len()).unwrap_or(0)))
    }

    fn open_node(&self, cookie: u64, flags: u32) -> Result<Handle, Errno> {
        self.state.lock().open_node_calls.push((cookie, flags));
        Ok(Handle(300 + u32::try_from(cookie).unwrap_or(0)))
    }

    fn forward_call(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut state = self.state.lock();
        state.forward_calls.push((parent, target, request.to_vec()));
        let length = state.call_response.len().min(response.len());
        response[..length].copy_from_slice(&state.call_response[..length]);
        Ok(length)
    }

    fn open_at(
        &self,
        dir: Handle,
        flags: u32,
        mode: u32,
        path: &[u8],
    ) -> Result<Handle, Errno> {
        self.state
            .lock()
            .open_at_calls
            .push((dir, flags, mode, path.to_vec()));
        Ok(Handle(200))
    }

    fn mount_ctl_create(&self, _target: Handle) -> Result<(Handle, u64), Errno> {
        let mut state = self.state.lock();
        let handle = Handle(100 + u32::try_from(state.mount_controls.len()).unwrap_or(0));
        let id = u64::try_from(state.mount_controls.len()).unwrap_or(0) + 1;
        state.mount_controls.push((handle, id));
        Ok((handle, id))
    }

    fn mount_ctl_close(&self, mount: Handle) -> Result<(), Errno> {
        self.state.lock().mount_closed.push(mount);
        Ok(())
    }

    fn mount_ctl_detach(&self, mount: Handle) -> Result<(), Errno> {
        self.state.lock().mount_detached.push(mount);
        Ok(())
    }

    fn bind_ofd(
        &self,
        active_request: Handle,
        mount_ctl: Handle,
        target_file: Handle,
        node_type: u32,
    ) -> Result<(), Errno> {
        self.state
            .lock()
            .bind_calls
            .push((active_request, mount_ctl, target_file, node_type));
        Ok(())
    }

    fn set_cwd(&self, dir: Handle) -> Result<(), Errno> {
        self.state.lock().set_cwd_calls.push(dir);
        Ok(())
    }

    fn get_cwd(&self, buffer: &mut [u8]) -> Result<usize, Errno> {
        let state = self.state.lock();
        if state.cwd_path.len() > buffer.len() {
            return Err(Errno::ERANGE);
        }
        buffer[..state.cwd_path.len()].copy_from_slice(&state.cwd_path);
        Ok(state.cwd_path.len())
    }

    fn fsnode(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut state = self.state.lock();
        state.fsnode_calls.push((parent, target, request.to_vec()));
        let length = state.fsnode_response.len().min(response.len());
        response[..length].copy_from_slice(&state.fsnode_response[..length]);
        Ok(length)
    }

    fn transfer_to_server(
        &self,
        file: Handle,
        source: Handle,
        rights: u32,
    ) -> Result<Handle, Errno> {
        let mut state = self.state.lock();
        state.transfers.push((file, source, rights));
        state.next_handle = state.next_handle.wrapping_add(1).max(1);
        Ok(Handle(state.next_handle))
    }

    fn recv_timeout(&self, packet: &mut [u8], _timeout_ms: u64) -> Result<Option<Handle>, Errno> {
        let mut state = self.state.lock();
        let Some(request) = state.requests.pop_front() else {
            return Ok(None);
        };
        let length = request.len().min(packet.len());
        packet[..length].copy_from_slice(&request[..length]);
        state.next_handle = state.next_handle.wrapping_add(1).max(1);
        Ok(Some(Handle(state.next_handle)))
    }

    fn send(&self, request: Handle, packet: &[u8]) -> Result<(), Errno> {
        let mut state = self.state.lock();
        if state.fail_send {
            return Err(Errno::EIO);
        }
        state.sent.push((request, packet.to_vec()));
        Ok(())
    }

    fn send_attach(
        &self,
        request: Handle,
        packet: &[u8],
        attachments: &[Attachment],
    ) -> Result<(), Errno> {
        let encoded = crate::kernel::apply_attachments(packet, attachments)?;
        let mut state = self.state.lock();
        if state.fail_send {
            return Err(Errno::EIO);
        }
        state
            .sent_attachments
            .push((request, encoded.to_vec(), attachments.to_vec()));
        Ok(())
    }
}
