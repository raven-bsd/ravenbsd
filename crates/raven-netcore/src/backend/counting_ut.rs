// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::{ChecksumOffload, Medium};

struct TestDevice(Result<(), TxError>);

impl Device for TestDevice {
    fn capabilities(&self) -> DeviceCaps {
        DeviceCaps {
            medium: Medium::Ethernet,
            mtu: 1514,
            hardware_addr: None,
            checksum_offload: ChecksumOffload::None,
        }
    }

    fn receive(&mut self, _now: Instant, _consume: &mut dyn FnMut(&[u8])) -> bool {
        false
    }

    fn transmit(
        &mut self,
        _now: Instant,
        len: usize,
        fill: &mut dyn FnMut(&mut [u8]),
    ) -> Result<(), TxError> {
        self.0?;
        fill(&mut [0; 64][..len]);
        Ok(())
    }
}

#[test]
fn temporary_tx_backpressure_does_not_count_as_an_interface_error() {
    let counters = Rc::new(Cell::new(InterfaceCounters::default()));
    let mut device = CountingDevice::new(TestDevice(Err(TxError::Busy)), Rc::clone(&counters));
    let now = Instant::from_millis(100);

    assert_eq!(
        device.transmit(now, 64, &mut |_| panic!("no buffer was reserved")),
        Err(TxError::Busy)
    );
    assert_eq!(counters.get(), InterfaceCounters::default());

    device.inner.0 = Ok(());
    assert_eq!(device.transmit(now, 64, &mut |frame| frame.fill(1)), Ok(()));
    assert_eq!(
        counters.get(),
        InterfaceCounters {
            tx_packets: 1,
            tx_bytes: 64,
            ..InterfaceCounters::default()
        }
    );

    for error in [TxError::TooLong, TxError::Down] {
        device.inner.0 = Err(error);
        assert_eq!(device.transmit(now, 64, &mut |_| {}), Err(error));
    }
    assert_eq!(
        counters.get(),
        InterfaceCounters {
            tx_packets: 1,
            tx_bytes: 64,
            tx_errors: 2,
            ..InterfaceCounters::default()
        }
    );
}
