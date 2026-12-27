// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#[cfg(feature = "firmware")]
mod firmware;
use crate::scheme::WlanScheme;
use crate::wlan::{Decision, Supplicant, Wlan};
use raven_abi::types::{Handle, Rights};
use raven_pi4::{
    bcdc::Association,
    sdio::{Error, Sdpcm},
};
use raven_proto_fs::OpenFlags;
use raven_proto_net::ring::*;
use raven_scheme::{Handler, Opened};
use virtio_net::{RING_REGION_LEN, RING_RX_BUFFERS, frame_desc, ring_layout};

const MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
const AP: [u8; 6] = [2, 1, 2, 3, 4, 5];

// Even effective root and a visible scheme do not prove a direct launcher grant.
fn ungranted() -> raven_scheme::Ctx {
    raven_scheme::Ctx {
        request: Handle::NONE,
        token: 1,
        buffer_len: 1,
        response_len: 0,
        credentials: raven_proto_fs::Credentials::ROOT,
        root_len: 0,
        base_proxy: 0,
        root_proxy: 0,
        trace_id: 0,
    }
}
#[cfg(feature = "protected-bonds")]
mod persistence;
struct Auth(u8);
impl Supplicant for Auth {
    fn eapol(&mut self, peer: Association, frame: &[u8]) -> Result<Decision, Error> {
        assert_eq!(peer.bssid, AP);
        assert_eq!(&frame[12..], &[0x88, 0x8e, 2, 3, 0, 1, 7]);
        self.0 += 1;
        Ok(if self.0 == 1 {
            Decision::Pending
        } else {
            Decision::Installed(peer)
        })
    }
    fn revoke(&mut self) {
        self.0 = 0;
    }
}

fn wire(seq: u8, ty: u16) -> [u8; 88] {
    let mut p = [0; 88];
    let event = ty == 0x886c;
    let n: u16 = if event { 88 } else { 35 };
    p[..2].copy_from_slice(&n.to_le_bytes());
    p[2..4].copy_from_slice(&(!n).to_le_bytes());
    p[4] = seq;
    p[5] = if event { 1 } else { 2 };
    p[7] = 12;
    p[9] = 8;
    p[12] = 0x20;
    p[16..22].copy_from_slice(&MAC);
    p[22..28].copy_from_slice(&AP);
    p[28..30].copy_from_slice(&ty.to_be_bytes());
    p[30..35].copy_from_slice(&[2, 3, 0, 1, 7]);
    p[35..40].copy_from_slice(&[0, 16, 24, 0, 1]);
    p[43] = 1;
    p[47] = 16;
    p[64..70].copy_from_slice(&AP);
    p
}

fn post(region: &mut [u8], ty: u16) {
    let l = ring_layout().unwrap();
    let off = l.buffer_offset(RING_RX_BUFFERS).unwrap();
    region[off..off + 19].copy_from_slice(&wire(0, ty)[16..35]);
    region[off + 6..off + 12].copy_from_slice(&MAC);
    RingProducer::new(region, l, Ring::Tx)
        .unwrap()
        .push(Desc::new(off as u64, 19, DESC_FIRST | DESC_LAST))
        .unwrap();
}

#[test]
fn sdpcm_credit_update_unblocks_tx_without_revoking_or_delivering_data() {
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Auth(0), &mut region).unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    wlan.receive(&wire(1, 0x888e)).unwrap();
    let mut installed = wire(2, 0x888e);
    installed[9] = 0;
    wlan.receive(&installed).unwrap();
    assert!(wlan.info().link);
    post(wlan.region(), 0x800);
    assert_eq!(wlan.transmit(|_| panic!()), Err(Error::NoCredit));
    assert_eq!(wlan.tx_credits(), 0);
    let mut update = [12, 0, 243, 255, 3, 1, 0, 12, 0, 1, 0, 0];
    wlan.receive(&update).unwrap();
    assert_eq!(wlan.tx_credits(), 1);
    assert!(wlan.info().link);
    assert_eq!(wlan.supplicant().0, 2);
    assert_eq!(RingHeader::read_from(wlan.region()).unwrap().rx_prod, 0);
    assert!(
        wlan.transmit(|frame| {
            assert_eq!(frame[4], 0);
            Ok(())
        })
        .unwrap()
    );
    assert!(!wlan.transmit(|_| panic!()).unwrap());
    update[4] += 1;
    update[7] = 11;
    assert_eq!(wlan.receive(&update), Err(Error::Protocol));
    assert!(!wlan.info().link);
}

#[test]
#[ignore = "uses tests/rump-host/check-bwfm.sh with pinned NetBSD headers"]
fn donor_sdpcm_event_and_credit_wire() {
    extern crate std;
    let bytes = std::process::Command::new(std::env::var_os("RAVEN_BWFM_WIRE").unwrap())
        .output()
        .unwrap();
    assert!(bytes.status.success());
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Auth(0), &mut region).unwrap();
    let (link, credits) = bytes.stdout.split_at(wire(0, 0x886c).len());
    wlan.receive(link).unwrap();
    assert!(!wlan.info().link);
    wlan.receive(&wire(1, 0x888e)).unwrap();
    wlan.receive(&wire(2, 0x888e)).unwrap();
    assert!(wlan.info().link);
    assert_eq!(credits.len(), 12);
    wlan.receive(credits).unwrap();
    assert!(wlan.info().link);
    assert_eq!(RingHeader::read_from(wlan.region()).unwrap().rx_prod, 0);
}

#[test]
fn idle_authentication_timeout_discards_pending_reply_and_keys() {
    struct Timeout(Option<Association>);
    impl Supplicant for Timeout {
        fn eapol(&mut self, peer: Association, _: &[u8]) -> Result<Decision, Error> {
            self.0 = Some(peer);
            Ok(Decision::Installed(peer))
        }
        fn poll(&mut self) -> Result<(), Error> {
            Err(Error::Timeout)
        }
        fn revoke(&mut self) {
            self.0 = None;
        }
    }
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Timeout(None), &mut region).unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    wlan.receive(&wire(1, 0x888e)).unwrap();
    assert!(wlan.info().link);
    assert_eq!(wlan.poll_auth(), Err(Error::Timeout));
    assert!(!wlan.info().link);
    assert!(wlan.supplicant().0.is_none());
    assert!(wlan.receive(&wire(2, 0x800)).is_err());
}

#[test]
fn private_eapol_reply_must_reach_firmware_before_carrier() {
    struct Reply(Option<Association>, [u8; 19]);
    impl Supplicant for Reply {
        fn eapol(&mut self, peer: Association, _: &[u8]) -> Result<Decision, Error> {
            self.0 = Some(peer);
            Ok(Decision::Pending)
        }
        fn reply(&self) -> Option<(Association, &[u8])> {
            Some((self.0?, &self.1))
        }
        fn sent(&mut self) -> Result<Decision, Error> {
            Ok(Decision::Installed(self.0.take().unwrap()))
        }
        fn revoke(&mut self) {
            self.0 = None;
        }
    }
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut reply: [u8; 19] = wire(0, 0x888e)[16..35].try_into().unwrap();
    reply[..12].rotate_left(6);
    let mut wlan = Wlan::new(MAC, bus, Reply(None, reply), &mut region).unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    wlan.receive(&wire(1, 0x888e)).unwrap();
    assert_eq!(
        wlan.flush_eapol(|_| Err(Error::NoCredit)),
        Err(Error::NoCredit)
    );
    assert!(!wlan.info().link);
    assert!(
        wlan.flush_eapol(|p| {
            assert_eq!(&p[16..35], &reply);
            Ok(())
        })
        .unwrap()
    );
    assert!(wlan.info().link);
    assert!(!wlan.flush_eapol(|_| panic!()).unwrap());
    wlan.receive(&wire(2, 0x888e)).unwrap();
    assert_eq!(
        wlan.flush_eapol(|_| Err(Error::Timeout)),
        Err(Error::Timeout)
    );
    assert!(!wlan.info().link);
    assert!(!wlan.flush_eapol(|_| panic!()).unwrap());
}

#[test]
fn controlled_ring_separates_eapol_discards_old_tx_and_revokes_link() {
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Auth(0), &mut region).unwrap();
    let l = ring_layout().unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    assert!(wlan.receive(&wire(1, 0x800)).is_err());
    wlan.receive(&wire(2, 0x888e)).unwrap();
    assert!(!wlan.info().link);
    post(wlan.region(), 0x800);
    wlan.receive(&wire(3, 0x888e)).unwrap();
    assert!(wlan.info().link);
    let h = RingHeader::read_from(wlan.region()).unwrap();
    assert_eq!((h.rx_prod, h.tx_cons), (0, 1));
    for ty in [0x888e, 0x886c, 0x8100, 0x88a8, 32] {
        post(wlan.region(), ty);
        assert!(!wlan.transmit(|_| panic!("private TX escaped")).unwrap());
    }
    post(wlan.region(), 0x800);
    assert_eq!(
        wlan.transmit(|_| Err(Error::NoCredit)),
        Err(Error::NoCredit)
    );
    assert!(
        wlan.transmit(|p| {
            assert_eq!(p[5], 2);
            assert_eq!(&p[28..30], &[8, 0]);
            Ok(())
        })
        .unwrap()
    );
    let data = wire(4, 0x800);
    wlan.receive(&data).unwrap();
    let desc = RingConsumer::new(wlan.region(), l, Ring::Rx)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(frame_desc(wlan.region(), &l, desc), Some(&data[16..35]));
    let mut down = wire(5, 0x886c);
    down[43] = 0;
    wlan.receive(&down).unwrap();
    assert!(!wlan.info().link);
    post(wlan.region(), 0x800);
    assert!(!wlan.transmit(|_| panic!()).unwrap());
    wlan.receive(&wire(6, 0x886c)).unwrap();
    wlan.receive(&wire(7, 0x888e)).unwrap();
    assert!(!wlan.info().link);
    let mut foreign = wire(8, 0x888e);
    foreign[23] ^= 1;
    assert!(wlan.receive(&foreign).is_err());
    assert!(!wlan.info().link);
}

mod hid {
    use super::AP;
    use crate::keyboard::{Bonds, KeyboardService};
    use raven_pi4::bluetooth::Error;
    #[derive(Default)]
    struct Vault(bool);
    impl Bonds for Vault {
        fn with_link_key(
            &mut self,
            peer: [u8; 6],
            send: impl FnOnce(&[u8; 16]) -> Result<(), Error>,
        ) -> Result<(), Error> {
            self.reply(peer)?;
            send(&[37; 16])
        }
        fn contains(&self, _: [u8; 6]) -> Result<bool, Error> {
            Ok(self.0)
        }
        fn store(&mut self, addr: [u8; 6], key: &[u8; 16]) -> Result<(), Error> {
            assert_eq!(addr, AP);
            assert_eq!(key, &[37; 16]);
            self.0 = true;
            Ok(())
        }
        fn reply(&mut self, addr: [u8; 6]) -> Result<(), Error> {
            if self.0 && addr == AP {
                Ok(())
            } else {
                Err(Error::Identity)
            }
        }
        fn remove(&mut self, _: [u8; 6]) -> Result<(), Error> {
            self.0 = false;
            Ok(())
        }
    }
    const OPEN: [u8; 14] = [4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0];
    const REQUEST: [u8; 13] = [4, 4, 10, 2, 1, 2, 3, 4, 5, 0, 0, 0, 1];
    const ACCEPTED: [u8; 7] = [4, 0x0f, 4, 0, 1, 9, 4];
    const CLOSE: [u8; 7] = [4, 5, 4, 0, 9, 0, 19];
    const AUTH: [u8; 6] = [4, 6, 3, 0, 9, 0];
    const ENCRYPT: [u8; 7] = [4, 8, 4, 0, 9, 0, 1];
    const REPLY: [u8; 9] = [4, 0x17, 6, 2, 1, 2, 3, 4, 5];
    fn report(cid: u8) -> [u8; 19] {
        [
            2, 9, 0x20, 14, 0, 10, 0, cid, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
        ]
    }
    // Independent wire vectors: one BR/EDR signalling command per H4 packet.
    fn signal<const N: usize>(code: u8, id: u8, body: [u8; N]) -> [u8; 25] {
        let mut p = [0; 25];
        p[..13].copy_from_slice(&[
            2,
            9,
            0x20,
            N as u8 + 8,
            0,
            N as u8 + 4,
            0,
            1,
            0,
            code,
            id,
            N as u8,
            0,
        ]);
        p[13..13 + N].copy_from_slice(&body);
        p
    }
    fn rx<const N: usize>(
        k: &mut KeyboardService<Vault>,
        code: u8,
        id: u8,
        body: [u8; N],
    ) -> Result<usb_hid::KeyEvents, Error> {
        k.packet(&signal(code, id, body)[..13 + N])
    }
    fn tx<const N: usize>(k: &mut KeyboardService<Vault>, code: u8, id: u8, body: [u8; N]) {
        let mut want = signal(code, id, body);
        want[2] = 0; // host to controller: non-flushable
        assert!(
            k.flush_signal(|p| {
                assert_eq!(p, &want[..13 + N]);
                Ok(())
            })
            .unwrap()
        );
    }
    fn secure() -> KeyboardService<Vault> {
        let mut k = KeyboardService::new(Vault(true));
        k.approve(AP).unwrap();
        k.connect(&OPEN).unwrap();
        k.packet(&REPLY).unwrap();
        k.packet(&AUTH).unwrap();
        k.packet(&ENCRYPT).unwrap();
        k
    }
    fn negotiate(k: &mut KeyboardService<Vault>, base: u8, first: u8) {
        k.start_hid().unwrap();
        for (i, psm) in [(0, 0x11), (1, 0x13)] {
            let local = base + i;
            let peer = 0x70 + i;
            let id = first + 2 * i;
            tx(k, 2, id, [psm, 0, local, 0]);
            rx(k, 3, id, [peer, 0, local, 0, 0, 0, 0, 0]).unwrap();
            tx(k, 4, id + 1, [peer, 0, 0, 0]);
            rx(k, 5, id + 1, [local, 0, 0, 0, 0, 0]).unwrap();
            assert!(k.packet(&report(base + 1)).is_err());
            rx(k, 4, 23, [local, 0, 0, 0, 1, 2, 0xa0, 2]).unwrap();
            assert!(k.packet(&report(base + 1)).is_err());
            assert!(matches!(
                k.flush_signal(|_| Err(Error::Transport)),
                Err(Error::Transport)
            ));
            assert!(k.packet(&report(base + 1)).is_err());
            tx(k, 5, 23, [peer, 0, 0, 0, 0, 0]);
        }
        assert!(!k.flush_signal(|_| panic!("extra signalling")).unwrap());
        assert!(k.packet(&report(base)).is_err());
    }

    #[test]
    fn hci_credits_are_per_connection_and_le_is_observation_only() {
        use crate::keyboard::ControllerInput;
        let mut keys = secure();
        let mut input = ControllerInput::open(&mut |cmd, reply, limit| {
            assert_eq!(cmd, &[1, 5, 16, 0]);
            assert!(limit > 0);
            reply[..14].copy_from_slice(&[4, 14, 11, 1, 5, 16, 0, 27, 0, 0, 1, 0, 0, 0]);
            Ok(14)
        })
        .unwrap();
        keys.start_hid().unwrap();
        assert_eq!(input.flush(&mut keys, |_| Ok(())), Ok(true));
        rx(&mut keys, 3, 1, [0x70, 0, 0x40, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(input.flush(&mut keys, |_| panic!()), Ok(false));
        let mut reports = 0;
        input
            .receive_with_discovery(
                &mut keys,
                Ok(&[4, 0x3e, 12, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0xc0]),
                |_| panic!(),
                |r| {
                    assert_eq!(r.rssi, -64);
                    reports += 1;
                },
            )
            .unwrap();
        assert_eq!(reports, 1);
        assert_eq!(input.flush(&mut keys, |_| panic!()), Ok(false));
        let done = [4, 0x13, 5, 1, 9, 0, 1, 0];
        input.receive(&mut keys, Ok(&done), |_| panic!()).unwrap();
        assert_eq!(
            input.flush(&mut keys, |p| {
                assert_eq!(p[9], 4);
                Ok(())
            }),
            Ok(true)
        );
        input.receive(&mut keys, Ok(&done), |_| panic!()).unwrap();
        assert_eq!(
            input.receive(&mut keys, Ok(&done), |_| {}),
            Err(Error::Completion)
        );
        assert!(keys.start_hid().is_err());
    }

    fn private_input() -> crate::keyboard::ControllerInput {
        use crate::keyboard::ControllerInput;
        ControllerInput::open_private(&mut |command, resp, _| {
            let event: &[u8] = match command {
                [1, 5, 16, 0] => &[4, 14, 11, 1, 5, 16, 0, 64, 0, 0, 1, 0, 0, 0],
                [1, 0x15, 0x0c, 0] => &[4, 14, 6, 1, 0x15, 0x0c, 0, 0xa0, 0x1f],
                _ => panic!("unexpected bootstrap command"),
            };
            resp[..event.len()].copy_from_slice(event);
            Ok(event.len())
        })
        .unwrap()
    }

    #[test]
    fn private_hci_unanswered_security_status_has_absolute_deadline() {
        let mut keys = KeyboardService::new(Vault(true));
        keys.approve(AP).unwrap();
        let mut input = private_input();
        assert_eq!(input.wait_budget(0, u32::MAX), Ok(u32::MAX));
        input.receive(&mut keys, Ok(&REQUEST), |_| {}).unwrap();
        assert!(input.flush(&mut keys, |_| Ok(())).unwrap());
        for frame in [&ACCEPTED[..], &OPEN] {
            input.receive(&mut keys, Ok(frame), |_| {}).unwrap();
        }
        assert!(input.flush(&mut keys, |_| Ok(())).unwrap());
        let start = 10;
        let limit = input.wait_budget(start, u32::MAX).unwrap();
        assert!(limit > 1 && limit < u32::MAX);
        input
            .receive(
                &mut keys,
                Ok(&[4, 0x3e, 12, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0xc0]),
                |_| panic!("unexpected HID input"),
            )
            .unwrap();
        let expire = start + u64::from(limit);
        assert_eq!(input.wait_budget(expire - 1, u32::MAX), Ok(1));
        assert_eq!(input.wait_budget(expire, u32::MAX), Err(Error::Timeout));
    }

    #[test]
    fn private_hci_declines_unapproved_or_unbonded_peers() {
        for bonded in [false, true] {
            let mut keys = KeyboardService::new(Vault(bonded));
            keys.approve(AP).unwrap();
            let mut input = private_input();
            let mut request = REQUEST;
            if bonded {
                request[8] ^= 1;
            }
            input.receive(&mut keys, Ok(&request), |_| {}).unwrap();
            assert_eq!(
                input.flush(&mut keys, |cmd| {
                    assert_eq!(&cmd[..4], &[1, 10, 4, 7]);
                    assert_eq!(&cmd[4..10], &request[3..9]);
                    assert_eq!(cmd[10], 0x0f);
                    Ok(())
                }),
                Ok(true)
            );
            input
                .receive(&mut keys, Ok(&[4, 0x0f, 4, 0, 1, 10, 4]), |_| {})
                .unwrap();
            let mut rejected = OPEN;
            rejected[3..6].copy_from_slice(&[0x0f, 0, 0]);
            rejected[6..12].copy_from_slice(&request[3..9]);
            input.receive(&mut keys, Ok(&rejected), |_| {}).unwrap();
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            assert_eq!(input.flush(&mut keys, |_| panic!()), Ok(false));
        }
    }

    #[test]
    fn private_hci_requires_accept_status_before_connection_complete() {
        for request in [false, true] {
            let mut keys = KeyboardService::new(Vault(true));
            keys.approve(AP).unwrap();
            let mut input = private_input();
            if request {
                input.receive(&mut keys, Ok(&REQUEST), |_| {}).unwrap();
                assert!(input.flush(&mut keys, |_| Ok(())).unwrap());
            }
            assert!(input.receive(&mut keys, Ok(&OPEN), |_| {}).is_err());
            assert_eq!(keys.start_hid(), Err(Error::Identity));
        }
    }

    #[test]
    fn private_hci_requires_host_authentication_and_verified_encryption() {
        const ACK: [u8; 13] = [4, 14, 10, 1, 11, 4, 0, 2, 1, 2, 3, 4, 5];
        const KEY_SIZE: [u8; 10] = [4, 14, 7, 1, 8, 0x14, 0, 9, 0, 16];
        for fault in 0..=4 {
            let mut keys = KeyboardService::new(Vault(true));
            keys.approve(AP).unwrap();
            let mut input = private_input();
            input.receive(&mut keys, Ok(&REQUEST), |_| {}).unwrap();
            assert_eq!(
                input.flush(&mut keys, |cmd| {
                    assert_eq!(cmd, &[1, 9, 4, 7, 2, 1, 2, 3, 4, 5, 1]);
                    Ok(())
                }),
                Ok(true)
            );
            for frame in [&ACCEPTED[..], &OPEN] {
                input.receive(&mut keys, Ok(frame), |_| {}).unwrap();
            }
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            assert_eq!(
                input.flush(&mut keys, |_| Err(Error::Transport)),
                Err(Error::Transport)
            );
            assert_eq!(
                input.flush(&mut keys, |cmd| {
                    assert_eq!(cmd, &[1, 0x11, 4, 2, 9, 0]);
                    Ok(())
                }),
                Ok(true)
            );
            input
                .receive(&mut keys, Ok(&[4, 0x0f, 4, 0, 1, 0x11, 4]), |_| {})
                .unwrap();
            input.receive(&mut keys, Ok(&REPLY), |_| {}).unwrap();
            assert!(
                input
                    .flush(&mut keys, |cmd| {
                        assert_eq!(&cmd[..10], &[1, 11, 4, 22, 2, 1, 2, 3, 4, 5]);
                        assert_eq!(&cmd[10..], &[37; 16]);
                        Ok(())
                    })
                    .unwrap()
            );
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            let mut ack = ACK;
            if fault == 1 {
                ack[12] ^= 1;
                assert!(input.receive(&mut keys, Ok(&ack), |_| {}).is_err());
                assert_eq!(keys.start_hid(), Err(Error::Identity));
                continue;
            }
            for frame in [&ack[..], &AUTH] {
                input.receive(&mut keys, Ok(frame), |_| {}).unwrap();
            }
            if fault == 2 {
                assert!(input.receive(&mut keys, Ok(&ENCRYPT), |_| {}).is_err());
                assert_eq!(keys.start_hid(), Err(Error::Identity));
                continue;
            }
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            assert_eq!(
                input.flush(&mut keys, |cmd| {
                    assert_eq!(cmd, &[1, 0x13, 4, 3, 9, 0, 1]);
                    Ok(())
                }),
                Ok(true)
            );
            for frame in [&[4, 0x0f, 4, 0, 1, 0x13, 4][..], &ENCRYPT] {
                input.receive(&mut keys, Ok(frame), |_| {}).unwrap();
            }
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            assert_eq!(
                input.flush(&mut keys, |cmd| {
                    assert_eq!(cmd, &[1, 8, 0x14, 2, 9, 0]);
                    Ok(())
                }),
                Ok(true)
            );
            let mut size = KEY_SIZE;
            if fault == 3 {
                size[9] = 6;
            } else if fault == 4 {
                size[7] ^= 1;
            }
            let result = input.receive(&mut keys, Ok(&size), |_| {});
            if fault == 0 {
                result.unwrap();
                keys.start_hid().unwrap();
                assert_eq!(
                    input.receive(&mut keys, Err(Error::Overrun), |_| {}),
                    Err(Error::Overrun)
                );
            } else {
                assert!(result.is_err());
            }
            assert_eq!(keys.start_hid(), Err(Error::Identity));
            assert_eq!(keys.read(&mut [0; 1]), 0);
        }
    }

    #[test]
    fn uart_loss_releases_keys_and_never_resyncs_on_payload() {
        extern crate std;
        let mut keys = secure();
        negotiate(&mut keys, 0x40, 1);
        let mut input = crate::keyboard::ControllerInput::default();
        let mut events = std::vec::Vec::new();
        let mut emit = |keys: usb_hid::KeyEvents| events.extend(keys.iter().map(|k| k.pressed));
        let report = report(0x41);
        for bytes in report.chunks(3) {
            input.receive(&mut keys, Ok(bytes), &mut emit).unwrap();
        }
        input
            .receive(&mut keys, Ok(&report[..6]), &mut emit)
            .unwrap();
        assert_eq!(
            input.receive(&mut keys, Err(Error::Overrun), &mut emit),
            Err(Error::Overrun)
        );
        assert_eq!(
            input.receive(&mut keys, Ok(&OPEN), &mut emit),
            Err(Error::Transport)
        );
        assert_eq!(events, [true, false]);
        assert_eq!(keys.read(&mut [0; 1]), 0);
        assert!(keys.packet(&report).is_err());
        let mut fresh = crate::keyboard::ControllerInput::default();
        for p in [&OPEN[..], &REPLY, &AUTH, &ENCRYPT] {
            fresh.receive(&mut keys, Ok(p), |_| {}).unwrap();
        }
        keys.start_hid().unwrap();
        assert_eq!(
            fresh.receive(&mut keys, Ok(&[0xff]), |_| {}),
            Err(Error::Completion)
        );
        assert!(keys.start_hid().is_err());
    }

    #[test]
    fn fragmented_signal_and_report_dispatch_only_at_the_declared_length() {
        let mut k = secure();
        k.start_hid().unwrap();
        tx(&mut k, 2, 1, [0x11, 0, 0x40, 0]);
        let first = [2, 9, 0x20, 6, 0, 12, 0, 1, 0, 3, 1];
        let last = [2, 9, 0x10, 10, 0, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0];
        assert_eq!(k.packet(&first).unwrap().count, 0);
        assert!(!k.flush_signal(|_| panic!("partial command")).unwrap());
        k.packet(&last).unwrap();
        tx(&mut k, 4, 2, [0x70, 0, 0, 0]);
        assert!(k.packet(&last).is_err());

        for split in 9..19 {
            let mut k = secure();
            negotiate(&mut k, 0x40, 1);
            let mut data = report(0x41);
            data[3] = (split - 5) as u8;
            assert_eq!(k.packet(&data[..split]).unwrap().count, 0);
            for (i, &byte) in data[split..].iter().enumerate() {
                assert_eq!(k.read(&mut [0; 1]), 0);
                let keys = k.packet(&[2, 9, 0x10, 1, 0, byte]).unwrap();
                assert_eq!(keys.count, usize::from(i + split == 18));
            }
            let mut out = [0; 2];
            assert_eq!(k.read(&mut out), 1);
            assert_eq!(out[0], b'a');
            assert!(k.packet(&[2, 9, 0x10, 1, 0, 0]).is_err());
        }
    }

    #[test]
    fn acl_reassembly_rejects_splices_oversize_and_retired_links() {
        let mut k = secure();
        let first = [2, 9, 0x20, 4, 0, 10, 0, 0x41, 0];
        let last = [2, 9, 0x10, 10, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0];
        // A report started before the channel is ready cannot be completed later.
        assert!(k.packet(&first).is_err());
        negotiate(&mut k, 0x40, 1);
        assert!(k.packet(&last).is_err());
        for bad in [
            &[2, 10, 0x10, 1, 0, 0][..], // other handle
            &[2, 9, 0x50, 1, 0, 0],      // broadcast
            &[2, 9, 0x10, 0, 0],         // no progress
            &[2, 9, 0x10, 2, 0, 0],      // truncated HCI
            &[2, 9, 0x10, 11, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0, 0],
            &[2, 9, 0x20, 4, 0, 0xa1, 2, 1, 0], // 673 > Basic Mode MTU
        ] {
            k.packet(&first).unwrap();
            assert!(k.packet(bad).is_err());
            assert!(k.packet(&last).is_err());
            assert_eq!(k.read(&mut [0; 1]), 0);
        }
        k.packet(&first).unwrap();
        k.packet(&CLOSE).unwrap();
        k.connect(&OPEN).unwrap();
        k.packet(&REPLY).unwrap();
        k.packet(&AUTH).unwrap();
        k.packet(&ENCRYPT).unwrap();
        assert!(k.packet(&last).is_err());
        assert_eq!(k.read(&mut [0; 1]), 0);
    }

    #[test]
    fn authenticated_acl_alone_cannot_deliver_a_report() {
        let mut k = secure();
        assert!(k.packet(&report(0x41)).is_err());
        negotiate(&mut k, 0x40, 1);
        assert_eq!(k.packet(&report(0x41)).unwrap().count, 1);
        assert!(rx(&mut k, 6, 12, [0x41, 0, 0x70, 0]).is_err());
        let releases = rx(&mut k, 6, 12, [0x41, 0, 0x71, 0]).unwrap();
        assert!(releases.iter().any(|e| !e.pressed && e.usage == 4));
        assert_eq!(k.read(&mut [0; 8]), 0);
        assert!(k.packet(&report(0x41)).is_err());
        tx(&mut k, 7, 12, [0x41, 0, 0x71, 0]);
        assert!(k.start_hid().is_err());
        k.packet(&CLOSE).unwrap();
    }

    #[test]
    fn application_modes_change_bluetooth_key_encoding() {
        let mut k = secure();
        negotiate(&mut k, 0x40, 1);
        let mut arrow = report(0x41);
        arrow[13] = 0x52; // Up arrow
        let mut release = report(0x41);
        release[13] = 0;
        let mut out = [0u8; 8];
        assert_eq!(k.packet(&arrow).unwrap().count, 1);
        assert_eq!(k.read(&mut out), 3);
        assert_eq!(&out[..3], b"\x1b[A");
        k.packet(&release).unwrap();

        assert_eq!(k.apply_terminal_modes(&[1]), Some(1));
        assert!(k.terminal_modes().application_cursor);
        k.packet(&arrow).unwrap();
        assert_eq!(k.read(&mut out), 3);
        assert_eq!(&out[..3], b"\x1bOA");
        k.packet(&release).unwrap();

        assert_eq!(k.apply_terminal_modes(&[2]), Some(1));
        let mut keypad = report(0x41);
        keypad[13] = 0x59; // keypad 1
        k.packet(&keypad).unwrap();
        assert_eq!(k.read(&mut out), 3);
        assert_eq!(&out[..3], b"\x1bOq");

        assert_eq!(k.apply_terminal_modes(&[]), None);
        assert_eq!(k.apply_terminal_modes(&[4]), None);
        assert!(k.terminal_modes().application_keypad);
        assert!(!k.terminal_modes().application_cursor);
        k.packet(&CLOSE).unwrap();
    }

    #[test]
    fn reject_malformed_signalling_stale_ids_and_invalid_channel_pairs() {
        let mut k = secure();
        k.start_hid().unwrap();
        tx(&mut k, 2, 1, [0x11, 0, 0x40, 0]);
        for (pos, value) in [
            (1, 10),
            (2, 0x10),
            (2, 0x60),
            (3, 15),
            (5, 11),
            (7, 2),
            (10, 0),
            (10, 2),
            (11, 6),
            (13, 1),
            (15, 0x41),
        ] {
            let mut bad = signal(3, 1, [0x70, 0, 0x40, 0, 0, 0, 0, 0]);
            bad[pos] = value;
            assert!(k.packet(&bad[..21]).is_err());
            assert!(!k.flush_signal(|_| panic!()).unwrap());
        }
        rx(&mut k, 3, 1, [0, 0, 0x40, 0, 1, 0, 1, 0]).unwrap(); // pending
        assert!(!k.flush_signal(|_| panic!()).unwrap());
        rx(&mut k, 3, 1, [0x70, 0, 0x40, 0, 0, 0, 0, 0]).unwrap();
        tx(&mut k, 4, 2, [0x70, 0, 0, 0]);
        assert!(rx(&mut k, 5, 2, [0x70, 0, 0, 0, 0, 0]).is_err());
        for opt in [[1, 2, 47, 0], [1, 3, 64, 0], [0x37, 2, 64, 0]] {
            assert!(
                rx(
                    &mut k,
                    4,
                    8,
                    [0x40, 0, 0, 0, opt[0], opt[1], opt[2], opt[3]]
                )
                .is_err()
            );
        }
        rx(&mut k, 4, 8, [0x40, 0, 0, 0]).unwrap();
        tx(&mut k, 5, 8, [0x70, 0, 0, 0, 0, 0]);
        assert!(!k.flush_signal(|_| panic!()).unwrap());
        rx(&mut k, 5, 2, [0x40, 0, 0, 0, 0, 0]).unwrap();
        tx(&mut k, 2, 3, [0x13, 0, 0x41, 0]);
        assert!(rx(&mut k, 3, 3, [0x70, 0, 0x41, 0, 0, 0, 0, 0]).is_err());
        assert!(rx(&mut k, 3, 3, [0, 0, 0x41, 0, 2, 0, 0, 0]).is_err());
        assert!(rx(&mut k, 3, 3, [0x71, 0, 0x41, 0, 0, 0, 0, 0]).is_err());
        assert!(k.packet(&report(0x41)).is_err());
    }

    #[test]
    fn peer_can_open_control_then_interrupt_and_loss_cancels_pending_tx() {
        let mut k = secure();
        assert!(rx(&mut k, 2, 1, [0x13, 0, 0x70, 0]).is_err());
        for i in 0..2 {
            let local = 0x40 + i;
            let remote = 0x80 + i;
            rx(&mut k, 2, 7, [0x11 + 2 * i, 0, remote, 1]).unwrap();
            tx(&mut k, 3, 7, [local, 0, remote, 1, 0, 0, 0, 0]);
            tx(&mut k, 4, 1 + i, [remote, 1, 0, 0]);
            rx(&mut k, 4, 8, [local, 0, 0, 0]).unwrap();
            rx(&mut k, 5, 1 + i, [local, 0, 0, 0, 0, 0]).unwrap();
            tx(&mut k, 5, 8, [remote, 1, 0, 0, 0, 0]);
        }
        assert_eq!(k.packet(&report(0x41)).unwrap().count, 1);
        k.packet(&CLOSE).unwrap();
        k.connect(&OPEN).unwrap();
        k.packet(&REPLY).unwrap();
        k.packet(&AUTH).unwrap();
        k.packet(&ENCRYPT).unwrap();
        k.start_hid().unwrap();
        k.packet(&[4, 8, 4, 0, 9, 0, 0]).unwrap();
        assert!(!k.flush_signal(|_| panic!()).unwrap());
        assert!(k.start_hid().is_err());
    }

    #[test]
    fn ungranted_console_event_cannot_observe_keystrokes() {
        use raven_abi::errno::Errno;
        use raven_proto_fs::OpenFlags;
        use raven_scheme::{Handler, Opened};
        let mut keys = secure();
        let ctx = super::ungranted();
        let mut reply = [0x55; 8];
        assert!(matches!(
            keys.call_with(2, b"input-event-v1", &mut reply, &ctx),
            Err(raven_scheme::HandlerError::Errno(Errno::EACCES))
        ));
        assert_eq!(reply, [0x55; 8]);
        let Ok(Opened::File(a)) = keys.open_with("", OpenFlags::READ, 0, &ctx) else {
            panic!()
        };
        let Ok(Opened::File(b)) = keys.open_with("/", OpenFlags::READ, 0, &ctx) else {
            panic!()
        };
        assert_ne!(a, b);
        keys.close(a).unwrap();
        assert_eq!(keys.close(a), Err(Errno::EBADF.into()));
        keys.close(b).unwrap();
    }

    #[test]
    fn ungranted_console_read_does_not_consume_a_key() {
        use raven_abi::errno::Errno;
        use raven_proto_fs::OpenFlags;
        use raven_scheme::{Handler, Opened};
        let mut keys = secure();
        negotiate(&mut keys, 0x40, 1);
        keys.packet(&report(0x41)).unwrap();
        let ctx = super::ungranted();
        let mut data = [0x55; 1];
        assert_eq!(
            keys.open_with("", OpenFlags::READ, 0, &ctx),
            Ok(Opened::File(1))
        );
        assert_eq!(
            keys.read_with(2, 0, &mut data, &ctx),
            Err(Errno::EACCES.into())
        );
        assert_eq!(data, [0x55]);
        for path in ["console", "/console"] {
            assert_eq!(
                keys.open_with(path, OpenFlags::READ, 0, &ctx),
                Err(Errno::EACCES.into())
            );
        }
        assert_eq!(keys.read(&mut data), 1);
        assert_eq!(&data, b"a");
    }

    #[test]
    fn pairing_requires_authenticated_key_and_fresh_reply_even_on_reused_handle() {
        let mut k = KeyboardService::new(Vault::default());
        let open = [4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0];
        let report = [
            2, 9, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
        ];
        let auth = [4, 6, 3, 0, 9, 0];
        let encrypted = [4, 8, 4, 0, 9, 0, 1];
        let mut key = [37; 26];
        key[..9].copy_from_slice(&[4, 0x18, 23, 2, 1, 2, 3, 4, 5]);
        key[25] = 4;
        assert!(k.connect(&open).is_err());
        k.approve(AP).unwrap();
        k.connect(&open).unwrap();
        assert!(k.start_hid().is_err());
        assert!(k.packet(&key).is_err());
        key[25] = 8;
        assert!(k.packet(&key).is_err());
        k.packet(&[4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5]).unwrap();
        key[25] = 4;
        assert!(k.packet(&key).is_err());
        key[25] = 8;
        k.packet(&key).unwrap();
        k.packet(&auth).unwrap();
        assert!(k.start_hid().is_err());
        assert!(k.packet(&report).is_err());
        k.packet(&encrypted).unwrap();
        negotiate(&mut k, 0x40, 1);
        k.packet(&report).unwrap();
        k.packet(&report).unwrap();
        let mut buf = [0; 8];
        assert_eq!(k.read(&mut buf), 1);
        assert_eq!(buf[0], b'a');
        let close = [4, 5, 4, 0, 9, 0, 19];
        assert!(k.packet(&close).unwrap().iter().any(|e| !e.pressed));
        k.connect(&open).unwrap();
        // Reusing the address never authorizes replacement of the stored key.
        assert!(k.packet(&[4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5]).is_err());
        assert!(k.packet(&key).is_err());
        k.packet(&auth).unwrap();
        k.packet(&encrypted).unwrap();
        assert!(k.start_hid().is_err());
        assert!(rx(&mut k, 2, 1, [0x11, 0, 0x70, 0]).is_err());
        assert!(k.packet(&report).is_err());
        k.packet(&close).unwrap();
        k.connect(&open).unwrap();
        k.packet(&[4, 0x17, 6, 2, 1, 2, 3, 4, 5]).unwrap();
        k.packet(&auth).unwrap();
        k.packet(&encrypted).unwrap();
        negotiate(&mut k, 0x44, 5);
        assert!(k.packet(&report).is_err());
        k.packet(&self::report(0x45)).unwrap();
        let lost = k.packet(&[4, 8, 4, 0, 9, 0, 0]).unwrap();
        assert!(lost.iter().any(|e| !e.pressed));
        assert_eq!(k.read(&mut buf), 0);
        k.packet(&auth).unwrap();
        k.packet(&encrypted).unwrap();
        assert!(k.packet(&report).is_err());
        k.packet(&close).unwrap();
        k.connect(&open).unwrap();
        k.packet(&[4, 0x17, 6, 2, 1, 2, 3, 4, 5]).unwrap();
        k.packet(&auth).unwrap();
        k.packet(&encrypted).unwrap();
        negotiate(&mut k, 0x46, 9);
        k.packet(&self::report(0x47)).unwrap();
        let (releases, removed) = k.forget();
        removed.unwrap();
        assert!(releases.iter().any(|e| !e.pressed));
        assert_eq!(k.read(&mut buf), 0);
        assert!(k.connect(&open).is_err());
    }
}

#[test]
fn rejected_rekey_and_full_rx_never_publish_private_frames() {
    struct RejectRekey(bool);
    impl Supplicant for RejectRekey {
        fn eapol(&mut self, peer: Association, _: &[u8]) -> Result<Decision, Error> {
            if self.0 {
                return Err(Error::Firmware);
            }
            self.0 = true;
            Ok(Decision::Installed(peer))
        }
        fn revoke(&mut self) {
            self.0 = false;
        }
    }
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, RejectRekey(false), &mut region).unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    wlan.receive(&wire(1, 0x888e)).unwrap();
    for seq in 2..10 {
        wlan.receive(&wire(seq, 0x800)).unwrap();
    }
    assert_eq!(wlan.receive(&wire(10, 0x800)), Err(Error::NoCredit));
    assert_eq!(wlan.receive(&wire(11, 0x888e)), Err(Error::Firmware));
    assert!(!wlan.info().link);
    assert!(wlan.receive(&wire(12, 0x800)).is_err());
    assert_eq!(RingHeader::read_from(wlan.region()).unwrap().rx_prod, 8);
}

#[test]
fn stale_key_confirmation_cannot_reopen_reassociated_port() {
    struct Delayed(Option<Association>);
    impl Supplicant for Delayed {
        fn eapol(&mut self, peer: Association, _: &[u8]) -> Result<Decision, Error> {
            Ok(Decision::Installed(*self.0.get_or_insert(peer)))
        }
        fn revoke(&mut self) {}
    }
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Delayed(None), &mut region).unwrap();
    wlan.receive(&wire(0, 0x886c)).unwrap();
    wlan.receive(&wire(1, 0x888e)).unwrap();
    assert!(wlan.info().link);
    wlan.receive(&wire(2, 0x886c)).unwrap();
    assert!(wlan.receive(&wire(3, 0x888e)).is_err());
    assert!(!wlan.info().link);
    assert!(wlan.receive(&wire(4, 0x800)).is_err());
}

#[test]
fn ungranted_wlan_attachment_preserves_the_single_use_ring() {
    use raven_abi::errno::Errno;
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wlan = Wlan::new(MAC, bus, Auth(0), &mut region).unwrap();
    for (n, ty) in [(0, 0x886c), (1, 0x888e), (2, 0x888e)] {
        wlan.receive(&wire(n, ty)).unwrap();
    }
    let mut scheme = WlanScheme::new(wlan, Handle(123));
    let ctx = ungranted();
    assert!(scheme.open_with("/", OpenFlags::READ, 0, &ctx).is_ok());
    for (path, flags) in [
        ("ring", OpenFlags::READ),
        ("start", OpenFlags::WRITE),
        ("info", OpenFlags::READ),
    ] {
        assert_eq!(
            scheme.open_with(path, flags, 0, &ctx),
            Err(Errno::EACCES.into())
        );
    }
    assert_eq!(
        scheme.open_path("ring", OpenFlags::READ).unwrap(),
        Opened::attach_with_rights(
            Handle(123),
            Rights::READ.union(Rights::WRITE).union(Rights::MAP)
        )
        .unwrap()
    );
    let Opened::File(start) = scheme.open_path("start", OpenFlags::WRITE).unwrap() else {
        panic!()
    };
    assert_eq!(
        scheme.write_with(start, 0, b"1", &ctx),
        Err(Errno::EACCES.into())
    );
    assert!(!scheme.started());
}

#[test]
fn frame_client_cannot_install_keys_or_get_a_second_ring() {
    let mut region = [0; RING_REGION_LEN];
    let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let wlan = Wlan::new(MAC, bus, Auth(0), &mut region).unwrap();
    let mut scheme = WlanScheme::new(wlan, Handle(123));
    for path in ["keys", "eapol", "approve", "info", "ring", "start"] {
        assert!(scheme.open_path(path, OpenFlags::READ_WRITE).is_err());
    }
    assert!(scheme.open_path("ring", OpenFlags::READ).is_err());
    let Opened::File(start) = scheme.open_path("start", OpenFlags::WRITE).unwrap() else {
        panic!()
    };
    assert!(scheme.write(start, 0, b"1").is_err());
    for (n, ty) in [(0, 0x886c), (1, 0x888e), (2, 0x888e)] {
        scheme.wlan.receive(&wire(n, ty)).unwrap();
    }
    assert_eq!(
        scheme.open_path("ring", OpenFlags::READ).unwrap(),
        Opened::attach_with_rights(
            Handle(123),
            Rights::READ.union(Rights::WRITE).union(Rights::MAP)
        )
        .unwrap()
    );
    assert!(scheme.open_path("ring", OpenFlags::READ).is_err());
    assert!(scheme.write(start, 0, b"keys").is_err());
    assert_eq!(scheme.write(start, 0, b"1").unwrap(), 1);
    assert!(scheme.started());
    scheme.wlan.disconnect();
    assert!(!scheme.started());
}
