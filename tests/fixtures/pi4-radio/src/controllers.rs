// SPDX-License-Identifier: BSD-3-Clause
//! Script the firmware and trusted service responses. No keys or RF traffic.
use raven_pi4::{
    bcdc::{Control, Frame, Station},
    bluetooth::{self, KeyboardBond},
    radio::H4,
    sdio::{Error, Sdpcm},
};

pub fn keyboard() -> Result<(), bluetooth::Error> {
    let address = [1, 2, 3, 4, 5, 6];
    let connect = [4, 3, 11, 0, 9, 0, 1, 2, 3, 4, 5, 6, 1, 0];
    let report = [
        2, 9, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ];
    let mut bond = KeyboardBond::default();
    assert!(bond.connect(&connect, 0x41).is_err());
    bond.approve(address)?;
    let mut h4 = H4::<64>::default();
    for reconnect in [false, true] {
        bond.connect(&connect, 0x41)?;
        bond.event(&[4, 6, 3, 0, 9, 0])?;
        bond.event(&[4, 8, 4, 0, 9, 0, 1])?;
        assert!(bond.input(&report).is_err());
        bond.verified(address, 9)?;
        let mut presses = 0;
        for &byte in report.iter().chain(&report) {
            if let Some(packet) = h4.push(byte).map_err(|_| bluetooth::Error::Transport)? {
                presses += bond
                    .input(packet)?
                    .iter()
                    .filter(|k| k.ascii == Some(b'a'))
                    .count();
            }
        }
        assert_eq!(presses, 1);
        let released = if reconnect {
            bond.forget()
        } else {
            bond.event(&[4, 5, 4, 0, 9, 0, 19])?
        };
        assert!(released.iter().any(|k| k.usage == 4 && !k.pressed));
    }
    assert!(bond.connect(&connect, 0x41).is_err());
    Ok(())
}

pub fn station(bus: &mut Sdpcm) -> Result<(), Error> {
    let mut ctl = Control::default();
    let mut request = [0; 64];
    let mut wire = [0; 128];
    let get = ctl.get("cur_etheraddr", 6, &mut request)?;
    bus.send_control(get, &mut wire, |frame| {
        assert_eq!(&frame[28..42], b"cur_etheraddr\0");
        Ok(())
    })?;
    wire[9] = 10;
    wire[16] = 6;
    wire[28..34].copy_from_slice(&[2, 0, 0, 0, 0, 2]);
    let (channel, reply) = bus.receive(&wire)?;
    assert_eq!(channel, 0);
    let mut stale = [0; 36];
    stale.copy_from_slice(reply);
    assert!(ctl.complete(&reply[..20]).is_err());
    assert_eq!(ctl.complete(reply)?, [2, 0, 0, 0, 0, 2]);
    let set = ctl.set("mpc", &1u32.to_le_bytes(), &mut request)?;
    bus.send_control(set, &mut wire, |_| Ok(()))?;
    assert!(ctl.complete(&stale).is_err());
    wire[9] = 10;
    wire[16] = 0;
    assert!(ctl.complete(bus.receive(&wire)?.1)?.is_empty());

    // Synthetic two-part regulatory transfer through the real SDPCM credit
    // and sequence checks. The simulated peer returns one DCMD per part.
    let mut blob = [0x55; 2676];
    blob[1400..].fill(0xaa);
    let mut part = 0;
    ctl.load_clm(&blob, &mut [0; 1436], |buf, n| {
        let mut frame = [0; 1536];
        let (size, flags, byte) = match part {
            0 => (1400, 2, 0x55),
            1 => (1276, 4, 0xaa),
            _ => return Err(Error::Protocol),
        };
        bus.send_control(&buf[..n], &mut frame, |wire| {
            assert_eq!(wire.len(), 1536);
            assert_eq!(wire[4], part + 3);
            assert_eq!(&wire[28..36], b"clmload\0");
            assert_eq!(&wire[36..40], &[flags, 0x10, 2, 0]);
            assert_eq!(n, 36 + size);
            assert!(wire[48..48 + size].iter().all(|b| *b == byte));
            assert!(wire[48 + size..].iter().all(|b| *b == 0));
            Ok(())
        })?;
        frame[..4].copy_from_slice(&[28, 0, 227, 255]);
        frame[9] = 12;
        frame[16..20].fill(0);
        let (channel, response) = bus.receive(&frame[..28])?;
        assert_eq!(channel, 0);
        buf[..response.len()].copy_from_slice(response);
        part += 1;
        Ok(response.len())
    })?;
    assert_eq!(part, 2);

    let mut link = Station::default();
    let mut event = [0; 88];
    event[..12].copy_from_slice(&[88, 0, 167, 255, 3, 1, 0, 12, 0, 10, 0, 0]);
    event[12] = 0x20;
    event[28..30].copy_from_slice(&[0x88, 0x6c]);
    event[35..40].copy_from_slice(&[0, 16, 24, 0, 1]);
    event[47] = 16;
    event[64..70].copy_from_slice(&[2, 1, 2, 3, 4, 5]);
    let mut data = [0; 22];
    data[0] = 0x20;
    data[4..10].copy_from_slice(&event[64..70]);
    let mut old = None;
    for seq in [5, 8] {
        event[4] = seq;
        event[43] = 1;
        let (ch, body) = bus.receive(&event)?;
        let Frame::Associated(now) = link.receive(ch, body)? else {
            return Err(Error::Protocol);
        };
        if let Some(last) = old {
            assert!(link.keys_installed(last).is_err());
        }
        data[16..].copy_from_slice(&[0x88, 0x8e, 2, 1, 0, 0]);
        assert!(matches!(link.receive(2, &data)?, Frame::Eapol(_)));
        link.send_eapol(now, bus, &data[4..], &mut wire, |_| Ok(()))?;
        data[16..18].copy_from_slice(&[8, 0]);
        assert!(link.receive(2, &data).is_err());
        link.keys_installed(now)?;
        link.transmit(bus, &data[4..], &mut wire, |_| Ok(()))?;
        wire[4] = seq + 1;
        wire[9] = 10;
        let (ch, body) = bus.receive(&wire)?;
        assert_eq!(link.receive(ch, body)?, Frame::Ethernet(&data[4..]));
        event[4] = seq + 2;
        event[43] = 0;
        let (ch, body) = bus.receive(&event)?;
        assert_eq!(link.receive(ch, body)?, Frame::Disconnected);
        assert!(link.receive(2, &data).is_err());
        old = Some(now);
    }
    Ok(())
}
