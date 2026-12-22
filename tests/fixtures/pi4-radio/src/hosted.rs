// SPDX-License-Identifier: BSD-3-Clause
//! Guest-only hostapd BSS and simulated controllers. All credentials are synthetic.
use pi4_radio::{
    keyboard::{Bonds, KeyboardService},
    scheme::WlanScheme,
    wlan::Wlan,
};
use raven_abi::types::{Handle, Rights};
use raven_pi4::{bluetooth::Error as BtError, sdio::Error};
use raven_proto_net::ring::{
    DESC_FIRST, DESC_LAST, Desc, Ring, RingConsumer, RingHeader, RingProducer,
};
use raven_rt::event::{EventQueue, EvqEvent, HUP, READABLE};
use raven_scheme::{Client, Server};
use raven_wpa::{
    Wpa,
    simulation::{FirmwareKeys, MAC, Scenario, Wire},
};
use virtio_net::{ControlInfo, RING_REGION_LEN, RING_RX_BUFFERS, frame_desc, ring_layout};

const PEER: [u8; 6] = [2, 1, 2, 3, 4, 5];

struct TestBond(bool);
impl Bonds for TestBond {
    fn contains(&self, addr: [u8; 6]) -> Result<bool, BtError> {
        Ok(self.0 && addr == PEER)
    }
    fn store(&mut self, addr: [u8; 6], key: &[u8; 16]) -> Result<(), BtError> {
        if self.0 || addr != PEER || key != &[37; 16] {
            return Err(BtError::Identity);
        }
        self.0 = true;
        Ok(())
    }
    fn reply(&mut self, addr: [u8; 6]) -> Result<(), BtError> {
        if self.contains(addr)? {
            Ok(())
        } else {
            Err(BtError::Identity)
        }
    }
    fn remove(&mut self, _: [u8; 6]) {
        self.0 = false;
    }
}

pub fn keyboard() -> Option<()> {
    let mut keys = KeyboardService::new(TestBond(false));
    keys.approve(PEER).ok()?;
    let report = [
        2, 9, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ];
    for reconnect in [false, true] {
        keys.connect(&[4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0], 0x41)
            .ok()?;
        if reconnect {
            keys.packet(&[4, 0x17, 6, 2, 1, 2, 3, 4, 5]).ok()?;
        } else {
            keys.packet(&[4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5]).ok()?;
            let mut key = [37; 26];
            key[..9].copy_from_slice(&[4, 0x18, 23, 2, 1, 2, 3, 4, 5]);
            key[25] = 8;
            keys.packet(&key).ok()?;
        }
        keys.packet(&[4, 6, 3, 0, 9, 0]).ok()?;
        keys.packet(&report).err()?;
        keys.packet(&[4, 8, 4, 0, 9, 0, 1]).ok()?;
        keys.packet(&report).ok()?;
        keys.packet(&report).ok()?;
        if !reconnect {
            let releases = keys.packet(&[4, 5, 4, 0, 9, 0, 19]).ok()?;
            releases.iter().find(|k| k.usage == 4 && !k.pressed)?;
        }
    }
    Server::register("btkbd").ok()?.run(&mut keys)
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
    let wlan = fw.exercise(Scenario::Reconnect, region).ok()?;
    if !wlan.info().link {
        return None;
    }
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

pub fn check() -> Option<()> {
    let c = Client::new();
    for path in ["wlan:keys", "wlan:eapol", "btkbd:pair", "btkbd:console"] {
        c.open(path, 2).err()?;
    }
    let input = c.open("btkbd:console", 1).ok()?;
    let mut data = [0; 8];
    if c.read(input, 0, &mut data).ok()? != 1 || data[0] != b'a' {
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
