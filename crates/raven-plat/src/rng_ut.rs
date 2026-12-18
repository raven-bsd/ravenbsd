// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the RNG200 state machine and the fake source.

use alloc::vec::Vec;

use super::*;

struct TestRegisters {
    control: u32,
    status: u32,
    count: u32,
    data: [u32; 4],
    next: usize,
    writes: Vec<(usize, u32)>,
}

impl TestRegisters {
    fn new(count: u32) -> Self {
        Self {
            control: CONTROL_RBG_MASK,
            status: 0,
            count,
            data: [0x0403_0201, 0x0807_0605, 0x0c0b_0a09, 0],
            next: 0,
            writes: Vec::new(),
        }
    }
}

impl Registers for TestRegisters {
    fn read32(&mut self, offset: usize) -> Result<u32, Errno> {
        match offset {
            RNG_CONTROL => Ok(self.control),
            RNG_STATUS => Ok(self.status),
            RNG_COUNT => Ok(self.count),
            RNG_DATA => {
                let value = self.data.get(self.next).copied().unwrap_or(0);
                self.next = self.next.saturating_add(1);
                self.count = self.count.saturating_sub(1);
                Ok(value)
            }
            RNG_RBG_RESET | RNG_RNG_RESET => Ok(0),
            _ => Err(Errno::EINVAL),
        }
    }

    fn write32(&mut self, offset: usize, value: u32) -> Result<(), Errno> {
        self.writes.push((offset, value));
        if offset == RNG_CONTROL {
            self.control = value;
        }
        Ok(())
    }
}

#[test]
fn init_clears_the_mask_and_enables_the_rbg() {
    let mut rng = Rng200::new(TestRegisters::new(0));
    rng.init().expect("init");
    let registers = rng.registers;
    assert_eq!(registers.control & CONTROL_RBG_ENABLE, CONTROL_RBG_ENABLE);
    assert_eq!(
        registers.control & (CONTROL_RBG_MASK & !CONTROL_RBG_ENABLE),
        0
    );
    assert!(
        registers
            .writes
            .iter()
            .any(|(offset, value)| *offset == RNG_STATUS && *value == u32::MAX)
    );
}

// S790-R02: NetBSD `rng200_reset` (rng200.c) disables the RBG, clears the status, pulses both
// reset lines and enables the RBG, in that order. Mutation: drop the write-back pulses and this
// row fails.
#[test]
fn init_follows_the_donor_reset_pulse() {
    let mut rng = Rng200::new(TestRegisters::new(0));
    rng.init().expect("init");
    assert_eq!(
        rng.registers.writes,
        alloc::vec![
            (RNG_CONTROL, 0),
            (RNG_STATUS, u32::MAX),
            (RNG_RBG_RESET, 1),
            (RNG_RNG_RESET, 1),
            (RNG_RNG_RESET, 0),
            (RNG_RBG_RESET, 0),
            (RNG_CONTROL, CONTROL_RBG_ENABLE),
        ]
    );
}

// S790-R02: FreeBSD `bcm2835_rng_stop` clears only the enable bit.
#[test]
fn stop_disables_the_rbg_and_preserves_the_rest_of_control() {
    let mut rng = Rng200::new(TestRegisters::new(0));
    rng.init().expect("init");
    rng.registers.control = 0x1234 | CONTROL_RBG_ENABLE;
    rng.registers.writes.clear();
    rng.stop().expect("stop");
    assert_eq!(rng.registers.writes, alloc::vec![(RNG_CONTROL, 0x1234)]);
}

#[test]
fn a_health_failure_reads_no_data() {
    let mut registers = TestRegisters::new(4);
    registers.status = STATUS_NIST_FAIL;
    let mut rng = Rng200::new(registers);
    let mut bytes = [0xa5u8; 4];
    assert_eq!(rng.fill(&mut bytes), Err(Errno::EIO));
    assert_eq!(bytes, [0xa5u8; 4]);
    assert_eq!(rng.registers.next, 0, "health failure must not emit a word");
}

#[test]
fn fill_reads_the_fifo_in_little_endian_order() {
    let mut rng = Rng200::new(TestRegisters::new(2));
    let mut bytes = [0u8; 8];
    let written = rng.fill(&mut bytes).expect("fill");
    assert_eq!(written, 8);
    assert_eq!(bytes, [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn an_empty_fifo_returns_eagain() {
    let mut rng = Rng200::new(TestRegisters::new(0));
    let mut bytes = [0u8; 8];
    assert_eq!(rng.fill(&mut bytes), Err(Errno::EAGAIN));
}

#[test]
fn complete_seeds_can_be_collected_repeatedly_from_one_controller() {
    let mut source = Rng200Seed::<_, 8>::new(Rng200::new(TestRegisters::new(1)));
    source.rng.registers.data[3] = 0x100f_0e0d;
    assert_eq!(source.poll(), Ok(None));
    assert_eq!(source.poll(), Ok(None));
    source.rng.registers.count = 1;
    assert_eq!(source.poll(), Ok(Some([1, 2, 3, 4, 5, 6, 7, 8])));
    source.rng.registers.count = 2;
    assert_eq!(source.poll(), Ok(Some([9, 10, 11, 12, 13, 14, 15, 16])));
    assert_eq!(source.bytes, [0; 8]);
}

#[test]
fn a_health_fault_discards_an_incomplete_seed() {
    let mut source = Rng200Seed::<_, 8>::new(Rng200::new(TestRegisters::new(1)));
    assert_eq!(source.poll(), Ok(None));
    source.rng.registers.status = STATUS_MASTER_FAIL;
    assert_eq!(source.poll(), Err(Errno::EIO));
    assert_eq!(source.bytes, [0; 8]);

    source.rng.registers.status = 0;
    source.rng.registers.count = 2;
    assert_eq!(source.poll(), Ok(Some([5, 6, 7, 8, 9, 10, 11, 12])));
}

#[test]
fn a_health_failure_returns_eio() {
    let mut registers = TestRegisters::new(1);
    registers.status = STATUS_MASTER_FAIL;
    let mut rng = Rng200::new(registers);
    let mut bytes = [0u8; 4];
    assert_eq!(rng.fill(&mut bytes), Err(Errno::EIO));
}

#[test]
fn a_request_larger_than_the_bound_is_rejected() {
    let mut rng = Rng200::new(TestRegisters::new(1));
    let mut bytes = [0u8; MAX_RNG_BYTES + 1];
    assert_eq!(rng.fill(&mut bytes), Err(Errno::E2BIG));
    assert_eq!(rng.fill(&mut []), Ok(0));
}

#[test]
fn the_fake_source_is_deterministic_and_bounded() {
    let mut first = FakeRng::new();
    let mut second = FakeRng::new();
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    assert_eq!(first.fill(&mut a), Ok(32));
    assert_eq!(second.fill(&mut b), Ok(32));
    assert_eq!(a, b);
    assert!(a.iter().any(|byte| *byte != 0));
    let mut too_much = [0u8; MAX_RNG_BYTES + 1];
    assert_eq!(first.fill(&mut too_much), Err(Errno::E2BIG));
}
