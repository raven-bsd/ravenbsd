// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Guest-only hostapd BSS and simulated controllers. All credentials are synthetic.
use pi4_radio::{
    bonds::{ProtectedBonds, Record},
    keyboard::{ControllerInput, KeyboardService},
    scheme::WlanScheme,
    storage::Slot,
    wlan::Wlan,
};
use raven_abi::{
    errno::Errno,
    types::{Handle, Rights},
};
use raven_pi4::{bluetooth::Error as BtError, radio::H4, sdio::Error};
use raven_proto_net::ring::{
    DESC_FIRST, DESC_LAST, Desc, Ring, RingConsumer, RingHeader, RingProducer,
};
use raven_rt::event::{EventQueue, EvqEvent, HUP, READABLE};
use raven_scheme::{Client, Server};
use raven_wpa::{
    Wpa,
    credentials::{Network, RECORD_LEN},
    simulation::{AP, FirmwareKeys, MAC, PASS, SSID, Scenario, Wire},
};
use virtio_net::{ControlInfo, RING_REGION_LEN, RING_RX_BUFFERS, frame_desc, ring_layout};
use zeroize::Zeroizing;

const PEER: [u8; 6] = [2, 1, 2, 3, 4, 5];

// Private fixture vault. The simulated controller accepts exactly the key
// issued at pairing; no keys or HCI commands travel over btkbd:console.
struct TestSlot<const N: usize>(Option<[u8; N]>);
impl<const N: usize> Slot<N> for TestSlot<N> {
    fn read(&self) -> Result<Option<[u8; N]>, BtError> {
        Ok(self.0)
    }
    fn insert(&mut self, record: &[u8; N]) -> Result<(), BtError> {
        if self.0.is_some() || record.windows(16).any(|s| s == [37; 16]) {
            return Err(BtError::Identity);
        }
        self.0 = Some(*record);
        Ok(())
    }
    fn erase(&mut self) -> Result<(), BtError> {
        self.0 = None;
        Ok(())
    }
}

type Reply = fn([u8; 6], &[u8; 16]) -> Result<(), BtError>;
type Keys = KeyboardService<ProtectedBonds<TestSlot<{ size_of::<Record>() }>, Reply>>;

fn reply(addr: [u8; 6], key: &[u8; 16]) -> Result<(), BtError> {
    if addr != PEER || key != &[37; 16] {
        return Err(BtError::Identity);
    }
    raven_rt::console_println!("pi4-radio: HID sealed bond reply verified");
    Ok(())
}

// Independent keyboard-side H4 peer. Learn the local CIDs and transaction
// identifiers from the service's actual transmitted signalling commands.
fn outgoing(input: &mut ControllerInput, keys: &mut Keys, code: u8, n: usize) -> Option<[u8; 21]> {
    let mut p = [0; 21];
    let sent = input
        .flush(keys, |data| {
            if data.len() != 13 + n
                || data[..10] != [2, 9, 0, 8 + n as u8, 0, 4 + n as u8, 0, 1, 0, code]
                || data[10] == 0
                || data[11..13] != [n as u8, 0]
            {
                return Err(BtError::Completion);
            }
            p[..data.len()].copy_from_slice(data);
            Ok(())
        })
        .ok()?;
    if !sent || input.flush(keys, |_| panic!()).ok()? {
        return None;
    }
    let mut reports = 0;
    input
        .receive_with_discovery(
            keys,
            Ok(&[
                4, 0x3e, 12, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0xc0, 4, 0x13, 5, 1, 9, 0, 1, 0,
            ]),
            |_| panic!(),
            |r| {
                assert_eq!(r.rssi, -64);
                reports += 1;
            },
        )
        .ok()?;
    (reports == 1).then_some(p)
}

fn incoming(keys: &mut Keys, code: u8, id: u8, words: &[u16]) -> Option<()> {
    let n = 2 * words.len();
    let mut p = [0; 25];
    p[..13].copy_from_slice(&[
        2,
        9,
        0x20,
        8 + n as u8,
        0,
        4 + n as u8,
        0,
        1,
        0,
        code,
        id,
        n as u8,
        0,
    ]);
    for (dst, word) in p[13..].chunks_exact_mut(2).zip(words) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    // Split a signalling PDU across ACL packets, then deliver both H4
    // frames byte by byte. The continuation has no L2CAP header of its own.
    let mut h4 = H4::<32>::default();
    p[3] = 6;
    let continuation = [2, 9, 0x10, 2 + n as u8, 0];
    let mut count = 0;
    for &byte in p[..11]
        .iter()
        .chain(&continuation)
        .chain(p.get(11..13 + n)?)
    {
        if let Some(frame) = h4.push(byte).ok()? {
            keys.packet(frame).ok()?;
            count += 1;
        }
    }
    (count == 2).then_some(())
}

fn report(cid: u16) -> [u8; 19] {
    let [a, b] = cid.to_le_bytes();
    [
        2, 9, 0x20, 14, 0, 10, 0, a, b, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ]
}

fn hid_channels(input: &mut ControllerInput, keys: &mut Keys, reconnect: bool) -> Option<u16> {
    if !reconnect {
        keys.start_hid().ok()?;
    }
    let mut control = None;
    for (psm, remote) in [(0x11u16, 0x170u16), (0x13, 0x171)] {
        let local = if reconnect {
            // Device-initiated channel setup after fresh link authentication.
            incoming(keys, 2, 7, &[psm, remote])?;
            let reply = outgoing(input, keys, 3, 8)?;
            if reply[10] != 7 || reply[15..17] != remote.to_le_bytes() || reply[17..] != [0; 4] {
                return None;
            }
            u16::from_le_bytes([reply[13], reply[14]])
        } else {
            let req = outgoing(input, keys, 2, 4)?;
            if req[13..15] != psm.to_le_bytes() {
                return None;
            }
            let local = u16::from_le_bytes([req[15], req[16]]);
            incoming(keys, 3, req[10], &[remote, local, 0, 0])?;
            local
        };
        if local < 0x40 || control == Some(local) {
            return None;
        }
        let config = outgoing(input, keys, 4, 4)?;
        if config[13..15] != remote.to_le_bytes() || config[15..17] != [0, 0] {
            return None;
        }
        incoming(keys, 5, config[10], &[local, 0, 0])?;
        // Peer requests a 672-byte receive MTU. No report may arrive
        // before the service commits its response, even on reconnect.
        incoming(keys, 4, 8, &[local, 0, 0x0201, 672])?;
        keys.packet(&report(local)).err()?;
        let reply = outgoing(input, keys, 5, 6)?;
        if reply[10] != 8 || reply[13..15] != remote.to_le_bytes() || reply[15..19] != [0; 4] {
            return None;
        }
        if let Some(cid) = control {
            keys.packet(&report(cid)).err()?;
            return Some(local);
        }
        control = Some(local);
    }
    None
}

fn keyboard_session() -> Option<(Keys, u16)> {
    let mut wrapping = Zeroizing::new([0; 32]);
    if raven_rt::sys::getrandom_nonblock(&mut wrapping[..]) != Ok(32) {
        return None;
    }
    let mut keys: Keys = KeyboardService::new(ProtectedBonds::new(TestSlot(None), wrapping, reply));
    keys.approve(PEER).ok()?;
    let close = [4, 5, 4, 0, 9, 0, 19];
    let mut old = 0;
    let mut input = ControllerInput::open(&mut |command, reply, _| {
        assert_eq!(command, &[1, 5, 16, 0]);
        reply[..14].copy_from_slice(&[4, 14, 11, 1, 5, 16, 0, 27, 0, 0, 1, 0, 0, 0]);
        Ok(14)
    })
    .ok()?;
    for round in 0..3 {
        input
            .receive(
                &mut keys,
                Ok(&[4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0]),
                |_| {},
            )
            .ok()?;
        if round == 2 {
            keys.packet(&[4, 0x17, 6, 2, 1, 2, 3, 4, 5]).ok()?;
        } else if round == 0 {
            keys.packet(&[4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5]).ok()?;
            let mut key = [37; 26];
            key[..9].copy_from_slice(&[4, 0x18, 23, 2, 1, 2, 3, 4, 5]);
            key[25] = 8;
            keys.packet(&key).ok()?;
        }
        keys.packet(&[4, 6, 3, 0, 9, 0]).ok()?;
        keys.start_hid().err()?;
        keys.packet(&[4, 8, 4, 0, 9, 0, 1]).ok()?;
        keys.packet(&report(old)).err()?;
        if round == 1 {
            keys.start_hid().err()?;
            if incoming(&mut keys, 2, 7, &[0x11, 0x170]).is_some() || keys.read(&mut [0; 8]) != 0 {
                return None;
            }
            keys.packet(&close).ok()?;
            raven_rt::console_println!("pi4-radio: HID unverified reconnect blocked");
            continue;
        }
        let cid = hid_channels(&mut input, &mut keys, round == 2)?;
        raven_rt::console_println!("pi4-radio: ACL completions and concurrent LE reports verified");
        if old == cid {
            return None;
        }
        keys.packet(&report(old)).err()?;
        let mut first = report(cid);
        first[3] = 9;
        let continuation = [2, 9, 0x10, 5, 0, 0, 0, 0, 0, 0];
        let mut fifo = first[..14].iter().chain(&continuation).peekable();
        let mut rx = raven_pi4::bluetooth::Aux::new(|offset, write| match (offset, write) {
            (0x44, Some(0 | 1)) => Ok(0),
            (0 | 0x54, None) => Ok(u32::from(fifo.peek().is_some())),
            (0x40, None) => fifo
                .next()
                .copied()
                .map(u32::from)
                .ok_or(BtError::Transport),
            _ => Err(BtError::Transport),
        })
        .receive_irq()
        .ok()?;
        let mut buf = [0; 7];
        let mut pressed = 0;
        let mut total = 0;
        loop {
            let count = rx.drain(&mut buf).ok()?;
            if count == 0 {
                break;
            }
            total += count;
            input
                .receive(&mut keys, Ok(&buf[..count]), |events| {
                    pressed += events.iter().filter(|k| k.usage == 4 && k.pressed).count();
                })
                .ok()?;
            if total <= 14 && (pressed != 0 || keys.read(&mut [0; 1]) != 0) {
                return None;
            }
        }
        rx.stop().ok()?;
        if total != 14 + continuation.len() || pressed != 1 {
            return None;
        }
        raven_rt::console_println!("pi4-radio: AUX IRQ fragmented HID press verified");
        if keys.packet(&report(cid)).ok()?.count != 0 {
            return None;
        }
        if round == 0 {
            old = cid;
            let releases = keys.packet(&close).ok()?;
            releases.iter().find(|k| k.usage == 4 && !k.pressed)?;
            if keys.read(&mut [0; 8]) != 0 {
                return None;
            }
            raven_rt::console_println!("pi4-radio: HID L2CAP control and interrupt configured");
        } else {
            raven_rt::console_println!(
                "pi4-radio: HID authenticated reconnect on fresh CIDs passed"
            );
            return Some((keys, cid));
        }
    }
    None
}

pub fn keyboard() -> Option<()> {
    let (mut keys, _) = keyboard_session()?;
    Server::register("btkbd").ok()?.run(&mut keys)
}

// consd subscribes, drains the queued 'a', then reads an empty queue.
// Inject Enter only after returning EAGAIN so delivery needs a fresh wake.
pub fn keyboard_events() -> Option<()> {
    use raven_ipc::protocol::Opcode;
    let (mut keys, cid) = keyboard_session()?;
    let mut server = Server::register("btkbd").ok()?;
    let mut subscribed = None;
    let mut reads = 0;
    let mut sent = 0;
    loop {
        let packet = server.poll(None)?;
        let read = packet.packet.opcode == Opcode::Read.as_u16();
        // Client CALL arguments live in a capture. The service validates
        // INPUT_EVENT; only count subsequent reads of that same open file.
        if packet.packet.opcode == Opcode::Call.as_u16() {
            subscribed = Some(packet.packet.file_id);
        }
        let console = subscribed == Some(packet.packet.file_id);
        server.dispatch(packet, &mut keys).ok()?;
        if !console || !read {
            continue;
        }
        reads += 1;
        if reads == 2 {
            let mut enter = report(cid);
            enter[13] = 0;
            keys.packet(&enter).ok()?;
            enter[13] = 0x28;
            sent = raven_rt::observe::system().ok()?.uptime_ns;
            keys.packet(&enter).ok()?;
        } else if reads == 3 {
            if raven_rt::observe::system()
                .ok()?
                .uptime_ns
                .saturating_sub(sent)
                >= 200_000_000
            {
                return None;
            }
            raven_rt::console_println!("pi4-radio: HID input event after empty read");
            server.run(&mut keys);
        }
    }
}

// At most one outstanding virtio TX. The transport owns its own
// buffers and cannot write descriptors or EAPOL in the public ring.
fn pump(wire: &mut Wire, wlan: &mut Wlan<'_, Wpa<FirmwareKeys>>, air: &mut [u8]) -> Option<()> {
    let layout = ring_layout().ok()?;
    for _ in 0..layout.rx_count() {
        let Some(d) = RingConsumer::new(air, layout, Ring::Rx).ok()?.peek() else {
            break;
        };
        let data = frame_desc(air, &layout, d)?;
        if matches!(data.get(12..14), Some([8, 0 | 6] | [0x86, 0xdd])) {
            wire.receive(wlan, 2, data).ok()?;
        }
        RingConsumer::new(air, layout, Ring::Rx).ok()?.pop()?;
    }
    let h = RingHeader::read_from(air).ok()?;
    if h.tx_prod == h.tx_cons {
        wire.complete(wlan).ok()?;
        wlan.transmit(|p| {
            wire.send(p, |data| {
                let offset = layout.buffer_offset(RING_RX_BUFFERS).ok_or(Error::Range)?;
                air[offset..offset + data.len()].copy_from_slice(data);
                let d = Desc::new(offset as u64, data.len() as u32, DESC_FIRST | DESC_LAST);
                RingProducer::new(air, layout, Ring::Tx)
                    .map_err(|_| Error::Range)?
                    .push(d)
                    .map_err(|_| Error::NoCredit)?;
                Ok(())
            })
        })
        .ok()?;
    }
    Some(())
}

type Session = Wlan<'static, Wpa<FirmwareKeys>>;

pub fn authenticate() -> Option<(Handle, Wire, Session)> {
    let mem = raven_rt::sys::memobj_create(RING_REGION_LEN).ok()?;
    let region = raven_rt::sys::map_shared_ring(mem, RING_REGION_LEN).ok()?;
    let mut fw = Wire::default();
    for case in [
        Scenario::WrongPassphrase,
        Scenario::RejectPairwise,
        Scenario::RejectGroup,
        Scenario::RekeyFailure,
        Scenario::RekeyTimeout,
    ] {
        let station = fw.exercise(case, region).ok()?;
        if station.info().link {
            return None;
        }
        raven_rt::console_println!("pi4-radio: WPA2 {:?} port closed", case);
    }
    let mut secret = Zeroizing::new([0; 32]);
    if raven_rt::sys::getrandom_nonblock(&mut secret[..]) != Ok(32) {
        return None;
    }
    let mut profile = Network::new(TestSlot::<RECORD_LEN>(None), secret);
    profile.provision(SSID, AP, PASS).ok()?;
    let wlan = fw.exercise_protected(&profile, region).ok()?;
    if !wlan.info().link {
        return None;
    }
    raven_rt::console_println!("pi4-radio: WPA2 protected profile restored");
    raven_rt::console_println!("pi4-radio: WPA2 hostapd CCMP rekey and reconnect passed");
    raven_rt::console_println!("pi4-radio: private EAPOL and key confirmation passed");
    Some((mem, fw, wlan))
}

pub fn wlan() -> Option<()> {
    let (mem, mut fw, wlan) = authenticate()?;
    let grant = raven_rt::handle_dup(
        mem,
        Rights::READ
            .union(Rights::WRITE)
            .union(Rights::MAP)
            .union(Rights::TRANSFER),
    )
    .ok()?;
    let mut handler = WlanScheme::new(wlan, grant);
    let client = Client::new();
    let monitor = client.open("air:info", 1).ok()?;
    let mut buf = [0; 256];
    let n = client.read(monitor, 0, &mut buf).ok()?;
    let info = ControlInfo::decode(core::str::from_utf8(&buf[..n]).ok()?)?;
    if info.mac.0 != MAC || !info.link || info.ring_len != RING_REGION_LEN {
        return None;
    }
    let dma = client.open("air:ring", 1).ok()?;
    let window = raven_rt::map_mmio_mut(dma, info.dma_len).ok()?;
    let air = window
        .get_mut(info.ring_offset..)?
        .get_mut(..info.ring_len)?;
    let start = client.open("air:start", 2).ok()?;
    client.write(start, 0, b"1").ok()?;
    client.close(start).ok()?;
    let queue = EventQueue::create().ok()?;
    let mut server = Server::register("wlan").ok()?;
    queue.add(server.provider_handle(), READABLE, 1).ok()?;
    queue.add(monitor, HUP, 2).ok()?;
    let mut events = [EvqEvent::default(); 2];
    loop {
        let n = queue.wait(&mut events, 1_000_000).ok()?;
        for e in &events[..n] {
            if e.cookie == 2 {
                return None;
            }
            if e.events & READABLE != 0
                && let Some(p) = server.poll(None)
            {
                server.dispatch(p, &mut handler).ok()?;
            }
        }
        handler.wlan.poll_auth().ok()?;
        if handler.started() {
            pump(&mut fw, &mut handler.wlan, air)?;
        }
    }
}

pub fn ungranted() -> Option<()> {
    let c = Client::new();
    for (scheme, name) in [("wlan", "wlan:"), ("btkbd", "btkbd:"), ("air", "air:")] {
        // A visible scheme and a readable readiness root never suffice.
        c.close(c.open(name, 1).ok()?).ok()?;
        if raven_scheme::namespace::allow_exact(Handle::SELF_PROC, scheme) != Err(Errno::EPERM) {
            return None;
        }
    }
    for (path, flags) in [
        ("wlan:ring", 1),
        ("wlan:start", 2),
        ("wlan:info", 1),
        ("btkbd:console", 1),
        ("btkbd:/console", 1),
        ("air:ring", 1),
        ("air:start", 2),
    ] {
        if c.open(path, flags) != Err(Errno::EACCES) {
            raven_rt::console_println!("pi4-radio: missing denial {path}");
            return None;
        }
    }
    raven_rt::console_println!("pi4-radio: ungranted WLAN ring and HID console denied");
    Some(())
}

// Verify the read itself, using a real file opened by the approved consumer.
pub fn transferred() -> Option<()> {
    let input = raven_rt::stdio::inherited_fd(3).ok()??.handle;
    let c = Client::new();
    let mut data = [0x55; 8];
    if c.call(input, raven_rt::input::INPUT_EVENT, &mut data) != Err(Errno::EACCES)
        || c.read(input, 0, &mut data) != Err(Errno::EACCES)
        || data != [0x55; 8]
        || c.open("btkbd:console", 1) != Err(Errno::EACCES)
    {
        return None;
    }
    c.close(input).ok()?;
    raven_rt::console_println!("pi4-radio: transferred console read denied");
    Some(())
}

fn transfer_console(input: Handle) -> Option<()> {
    use raven_rt::spawn::{RtSys, SpawnFd, SpawnOptions, spawn_verified_with};
    let initfs = raven_rt::sys::map_initfs_metadata().ok()?;
    let child = spawn_verified_with(
        &initfs,
        "/sbin/radio-probe",
        &SpawnOptions {
            args: &["radio-probe", "transferred"],
            env: &[],
        },
        b"/",
        &[SpawnFd {
            fd: 3,
            handle: input.0,
            kind: 0,
            status: 0,
            event: 0,
        }],
        &mut RtSys,
    )
    .ok()?;
    let status = raven_rt::sys::proc_wait(child);
    raven_rt::handle_close(child).ok()?;
    (status == Ok(0)).then_some(())
}

pub fn check() -> Option<()> {
    let c = Client::new();
    for path in ["wlan:keys", "wlan:eapol", "btkbd:pair", "btkbd:console"] {
        c.open(path, 2).err()?;
    }
    let input = c.open("btkbd:console", 1).ok()?;
    if c.open("wlan:ring", 1) != Err(Errno::EACCES) {
        return None;
    }
    transfer_console(input)?;
    let mut data = [0; 8];
    if c.read(input, 0, &mut data).ok()? != 1
        || data[0] != b'a'
        || c.read(input, 0, &mut data) != Err(Errno::EAGAIN)
    {
        return None;
    }
    c.close(input).ok()?;
    raven_rt::console_println!("pi4-radio: bonded HID reconnect and console passed");
    for _ in 0..200 {
        if super::automatic_dns(3).is_some() {
            super::echo_gateway(3)?;
            raven_rt::console_println!("pi4-radio: hosted WLAN DHCP DNS and ICMP passed");
            return Some(());
        }
        let _ = raven_rt::nanosleep(100_000_000);
    }
    None
}
