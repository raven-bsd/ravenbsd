// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! ARM64 interoperability probe for the production C and Rust NIC ring adapters.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod guest {
    use raven_abi::types::Handle;
    use raven_proto_net::ring::{Desc, Ring, RingConsumer, RingHeader, RingLayout, RingProducer};
    use raven_rt::{entry, println};

    #[link(name = "rump_ring_fixture", kind = "static")]
    unsafe extern "C" {
        fn fixture_init(memory: *mut u8);
        fn fixture_receive(frame: *const u8, len: usize) -> i32;
        fn fixture_transmit(frame: *const u8) -> i32;
    }

    entry!(main);

    fn main(_: raven_rt::Args) -> i32 {
        raven_rt::sys::log_finish_boot().expect("console handoff");
        const DMA_LEN: usize = 9 * 4096;
        let dma = raven_rt::sys::dma_alloc(Handle::ROOT_DEVICE, DMA_LEN, 4096, 32, 0)
            .expect("DMA allocation");
        let memory = raven_rt::map_mmio_mut(dma, DMA_LEN).expect("DMA mapping");
        // SAFETY: this live, aligned DMA mapping is at least RUMP_NIC_RING_LEN.
        // C retains its address; Rust and C use it sequentially, never concurrently.
        unsafe { fixture_init(memory.as_mut_ptr()) };
        let header = RingHeader::read_from(memory).expect("C ring header");
        let layout = RingLayout::from_header(&header, memory.len()).expect("layout");
        assert_eq!(layout.buffer_count(), 16, "eight RX plus eight TX buffers");
        for sequence in 0..1024u32 {
            let frame = [sequence as u8; 64];
            // SAFETY: C copies exactly frame.len() initialized bytes before returning.
            assert_eq!(unsafe { fixture_receive(frame.as_ptr(), frame.len()) }, 0);
            let mut consumer = RingConsumer::new(memory, layout, Ring::Rx).expect("RX");
            let desc = consumer.pop().expect("C-produced RX");
            let offset = usize::try_from(desc.addr).expect("offset");
            assert_eq!(desc.len, 64);
            assert_eq!(&memory[offset..offset + 64], &frame);
            let offset = layout
                .buffer_offset(8 + sequence as usize % 8)
                .expect("TX buffer");
            memory[offset..offset + 64].copy_from_slice(&frame);
            let mut producer = RingProducer::new(memory, layout, Ring::Tx).expect("TX");
            producer
                .push(Desc::new(offset as u64, 64, 3))
                .expect("publish");
            // SAFETY: C consumes the published descriptor synchronously, comparing
            // against 64 initialized frame bytes. No Rust borrow is live in C.
            assert_eq!(unsafe { fixture_transmit(frame.as_ptr()) }, 0);
        }
        println!("rump-ring: ARM64 C/Rust DMA ring 1024 RX/TX exchanges passed");
        0
    }
}
