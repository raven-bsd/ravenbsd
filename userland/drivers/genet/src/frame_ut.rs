// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the userspace GENET frame path and link updates.

use super::*;
use crate::tests::{FakeSeam, controller, ready_controller};
use raven_genet::filter::FilterError;
use raven_genet::frame::{FrameError, ReclaimBudget, SlotOwner};
use raven_genet::link::LinkEvent;
use raven_genet::mac::MacAddress;
use raven_genet::phy::{
    AUXSTS_RES_1000FD, BMSR_ACOMP, BMSR_LINK, BRGPHY_MII_AUXSTS, Duplex, LinkError, MII_BMSR, Speed,
};
use raven_genet::recovery::{ErrorRecovery, RecoveryAction};
use raven_genet::regs;
use raven_genet::ring::{
    RX_STATUS_BUFLEN_SHIFT, RX_STATUS_EOP, RX_STATUS_OWN, RX_STATUS_SOP, RxStatus, TX_STATUS_OWN,
    TxStatus,
};

fn backend() -> FrameBackend<FakeSeam> {
    FrameBackend::new(ready_controller()).expect("backend")
}

fn rx_frame(length: u32) -> RxStatus {
    RxStatus::from_raw((length << RX_STATUS_BUFLEN_SHIFT) | RX_STATUS_SOP | RX_STATUS_EOP)
}

fn up_1000() -> (u16, u16) {
    (BMSR_LINK | BMSR_ACOMP, AUXSTS_RES_1000FD)
}

#[test]
fn a_frame_backend_requires_the_ready_stage() {
    assert_eq!(
        FrameBackend::new(controller()),
        Err(DriverError::WrongStage {
            expected: Stage::Ready,
            actual: Stage::Attached,
        })
    );
}

#[test]
fn posting_rx_uses_the_first_seam_buffer() {
    let mut backend = backend();
    let post = backend.post_rx_next().expect("post");
    assert_eq!(post.index, 0);
    assert_eq!(post.descriptor.address, 0x1000);
    assert_eq!(backend.path().rx.slot_owner(0), Some(SlotOwner::Device));
    assert_eq!(backend.path().rx.posted(), Ok(1));
}

#[test]
fn rx_refill_reuses_the_next_slot() {
    let mut backend = backend();
    backend.post_rx_next().expect("post");
    backend
        .complete_rx(rx_frame(64))
        .expect("complete")
        .expect("entry");
    let refill = backend.refill_rx_next().expect("refill");
    assert_eq!(refill.index, 1);
    assert_eq!(refill.descriptor.address, 0x1800);
}

#[test]
fn a_ninth_rx_post_reports_the_missing_seam_buffer() {
    let mut backend = backend();
    for _ in 0..8 {
        backend.post_rx_next().expect("post");
    }
    assert_eq!(backend.post_rx_next(), Err(DriverError::MissingBuffer(8)));
}

#[test]
fn completing_a_frame_delivers_its_payload_length() {
    let mut backend = backend();
    backend.post_rx_next().expect("post");
    let completion = backend
        .complete_rx(rx_frame(64))
        .expect("complete")
        .expect("entry");
    assert_eq!(completion.frame.expect("frame").length, 62);
    assert_eq!(backend.path().rx.posted(), Ok(0));
    assert_eq!(backend.path().rx.slot_owner(0), Some(SlotOwner::Free));
}

#[test]
fn queueing_tx_uses_the_first_seam_buffer() {
    let mut backend = backend();
    let post = backend.queue_tx_next(64).expect("queue");
    assert_eq!(post.index, 0);
    assert_eq!(post.descriptor.address, 0x8000);
    assert_eq!(post.descriptor.status.length(), 64);
    assert_eq!(backend.path().tx.posted(), Ok(1));
}

#[test]
fn a_tx_frame_is_reclaimed_after_completion() {
    let mut backend = backend();
    let post = backend.queue_tx_next(64).expect("queue");
    let completed = TxStatus::from_raw(post.descriptor.status.raw() & !TX_STATUS_OWN);
    let completion = backend
        .reclaim_tx(completed)
        .expect("reclaim")
        .expect("entry");
    assert_eq!(completion.index, 0);
    assert_eq!(backend.path().tx.posted(), Ok(0));
}

#[test]
fn a_still_owned_tx_descriptor_is_not_reclaimed() {
    let mut backend = backend();
    let post = backend.queue_tx_next(64).expect("queue");
    assert_eq!(
        backend.reclaim_tx(post.descriptor.status),
        Err(DriverError::Frame(FrameError::StillOwned(0)))
    );
}

#[test]
fn a_tx_frame_longer_than_the_seam_buffer_is_rejected() {
    let mut backend = backend();
    assert_eq!(
        backend.queue_tx_next(BUFFER_LEN + 1),
        Err(DriverError::ShortBuffer {
            index: 0,
            len: BUFFER_LEN,
        })
    );
}

#[test]
fn link_up_sets_the_umac_speed_and_rgmii_link() {
    let mut backend = FrameBackend::with_debounce(ready_controller(), 2).expect("backend");
    let (bmsr, auxsts) = up_1000();
    assert_eq!(backend.observe_link(bmsr, auxsts), Ok(None));
    assert_eq!(
        backend.observe_link(bmsr, auxsts),
        Ok(Some(LinkEvent::Up {
            speed: Speed::Thousand,
            duplex: Duplex::Full,
        }))
    );
    assert_eq!(
        backend.controller().seam.register(regs::UMAC_CMD) & regs::UMAC_CMD_SPEED_MASK,
        regs::UMAC_CMD_SPEED_1000 << regs::UMAC_CMD_SPEED_SHIFT
    );
    assert_eq!(
        backend.controller().seam.register(regs::EXT_RGMII_OOB_CTRL)
            & regs::EXT_RGMII_OOB_RGMII_LINK,
        regs::EXT_RGMII_OOB_RGMII_LINK
    );
    assert_eq!(
        backend.link_state(),
        LinkState::Up {
            speed: Speed::Thousand,
            duplex: Duplex::Full,
        }
    );
}

#[test]
fn link_down_clears_the_rgmii_link_bit() {
    let mut backend = FrameBackend::with_debounce(ready_controller(), 1).expect("backend");
    let (bmsr, auxsts) = up_1000();
    backend.observe_link(bmsr, auxsts).expect("up");
    assert_eq!(backend.observe_link(0, 0), Ok(Some(LinkEvent::Down)));
    assert_eq!(
        backend.controller().seam.register(regs::EXT_RGMII_OOB_CTRL)
            & regs::EXT_RGMII_OOB_RGMII_LINK,
        0
    );
    assert_eq!(backend.link_state(), LinkState::Down);
}

#[test]
fn an_unknown_link_resolution_is_reported_without_a_register_change() {
    let mut backend = FrameBackend::with_debounce(ready_controller(), 1).expect("backend");
    let before = backend.controller().seam.register(regs::EXT_RGMII_OOB_CTRL);
    assert_eq!(
        backend.observe_link(BMSR_LINK, 0),
        Err(DriverError::Link(LinkError::UnknownResolution(0)))
    );
    assert_eq!(
        backend.controller().seam.register(regs::EXT_RGMII_OOB_CTRL),
        before
    );
    assert_eq!(backend.link_state(), LinkState::Unknown);
}

#[test]
fn a_debounce_of_one_applies_the_first_sample() {
    let mut backend = FrameBackend::with_debounce(ready_controller(), 1).expect("backend");
    let (bmsr, auxsts) = up_1000();
    assert_eq!(
        backend.observe_link(bmsr, auxsts),
        Ok(Some(LinkEvent::Up {
            speed: Speed::Thousand,
            duplex: Duplex::Full,
        }))
    );
}

#[test]
fn service_irq_completes_rx_and_tx_and_acknowledges() {
    let mut backend = backend();
    backend.post_rx_next().expect("rx post");
    let tx = backend.queue_tx_next(64).expect("tx queue");
    let tx_done = TxStatus::from_raw(tx.descriptor.status.raw() & !TX_STATUS_OWN);
    backend.controller.seam.set_register(
        regs::rx_desc_status(0).expect("rx offset"),
        rx_frame(64).raw(),
    );
    backend
        .controller
        .seam
        .set_register(regs::tx_desc_status(0).expect("tx offset"), tx_done.raw());
    let raw = regs::IRQ_RXDMA_DONE | regs::IRQ_TXDMA_DONE;
    backend
        .controller
        .seam
        .set_register(regs::INTRL2_CPU_STAT, raw);
    let report = backend
        .service_irq(ReclaimBudget::new(8, 8))
        .expect("service");
    assert_eq!(report.reclaim.rx_completed, 1);
    assert_eq!(report.reclaim.tx_completed, 1);
    assert_eq!(report.ack, raw);
    assert_eq!(
        backend.controller().seam.register(regs::INTRL2_CPU_CLEAR),
        raw
    );
    assert_eq!(backend.path().rx.posted(), Ok(0));
    assert_eq!(backend.path().tx.posted(), Ok(0));
    assert_eq!(report.recovery, RecoveryAction::None);
}

#[test]
fn service_irq_honours_the_reclaim_budget() {
    let mut backend = backend();
    backend.post_rx_next().expect("rx post 1");
    backend.post_rx_next().expect("rx post 2");
    backend.controller.seam.set_register(
        regs::rx_desc_status(0).expect("rx offset 0"),
        rx_frame(64).raw(),
    );
    backend.controller.seam.set_register(
        regs::rx_desc_status(1).expect("rx offset 1"),
        rx_frame(64).raw(),
    );
    backend
        .controller
        .seam
        .set_register(regs::INTRL2_CPU_STAT, regs::IRQ_RXDMA_DONE);
    let report = backend
        .service_irq(ReclaimBudget::new(1, 0))
        .expect("service");
    assert_eq!(report.reclaim.rx_completed, 1);
    assert!(report.reclaim.rx_truncated);
    assert_eq!(backend.path().rx.posted(), Ok(1));
}

#[test]
fn service_irq_counts_mdio_errors_and_applies_recovery() {
    let mut backend = backend();
    backend.recovery = ErrorRecovery::new(1, 1);
    let report = backend
        .service_interrupt(regs::IRQ_MDIO_ERROR, ReclaimBudget::new(0, 0))
        .expect("service");
    assert!(report.mdio_error);
    assert_eq!(report.reclaim.rx_completed, 0);
    assert_eq!(report.recovery, RecoveryAction::ResetRings);
}

#[test]
fn service_irq_preserves_unknown_bits() {
    let mut backend = backend();
    let raw = 1 << 30;
    let report = backend
        .service_interrupt(raw, ReclaimBudget::new(0, 0))
        .expect("service");
    assert_eq!(report.unknown, raw);
    assert_eq!(report.ack, raw);
    assert_eq!(report.recovery, RecoveryAction::None);
}

#[test]
fn program_filters_writes_the_broadcast_station_and_multicast_slots() {
    let mut backend = backend();
    let own = MacAddress::new([0x02, 0, 0, 0, 0, 0x42]);
    let multicast = MacAddress::new([0x01, 0, 0x5e, 0, 0, 1]);
    backend
        .program_filters(own, &[multicast], false)
        .expect("filters");
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::umac_mdf_addr0(0).expect("slot 0")),
        0xffff
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::umac_mdf_addr1(0).expect("slot 0")),
        0xffff_ffff
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::umac_mdf_addr0(1).expect("slot 1")),
        0x0200
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::umac_mdf_addr1(2).expect("slot 2")),
        0x5e00_0001
    );
    assert_eq!(
        backend.controller().seam.register(regs::UMAC_MDF_CTRL),
        0x1_c000
    );
    assert_eq!(
        backend.controller().seam.register(regs::UMAC_CMD) & regs::UMAC_CMD_PROMISC,
        0
    );
}

#[test]
fn program_filters_can_enable_promiscuous_mode() {
    let mut backend = backend();
    let own = MacAddress::new([0x02, 0, 0, 0, 0, 0x42]);
    backend.program_filters(own, &[], true).expect("filters");
    assert_eq!(
        backend.controller().seam.register(regs::UMAC_CMD) & regs::UMAC_CMD_PROMISC,
        regs::UMAC_CMD_PROMISC
    );
    assert_eq!(backend.controller().seam.register(regs::UMAC_MDF_CTRL), 0);
}

#[test]
fn program_filters_rejects_more_than_the_hardware_slots() {
    let mut backend = backend();
    let own = MacAddress::new([0x02, 0, 0, 0, 0, 0x42]);
    let multicast = [MacAddress::new([0x01, 0, 0x5e, 0, 0, 1]); 16];
    assert_eq!(
        backend.program_filters(own, &multicast, false),
        Err(DriverError::Filter(FilterError::TooManyMulticast {
            provided: 16,
            capacity: 15,
        }))
    );
}

#[test]
fn service_link_applies_a_debounced_transition() {
    let mut backend = FrameBackend::with_debounce(ready_controller(), 1).expect("backend");
    let (bmsr, auxsts) = up_1000();
    assert_eq!(
        backend.service_link(bmsr, auxsts),
        Ok(Some(LinkEvent::Up {
            speed: Speed::Thousand,
            duplex: Duplex::Full,
        }))
    );
}

#[test]
fn the_frame_path_has_the_full_descriptor_count() {
    let backend = backend();
    assert_eq!(backend.path().rx.count(), regs::DESC_COUNT);
    assert_eq!(backend.path().tx.count(), regs::DESC_COUNT);
    assert_eq!(
        backend.path().rx.free_slots(),
        Ok(regs::DESC_COUNT as usize)
    );
    assert_eq!(
        backend.path().tx.free_slots(),
        Ok(regs::DESC_COUNT as usize)
    );
}

#[test]
fn independent_rx_and_tx_counts_are_accepted() {
    let backend =
        FrameBackend::with_counts(ready_controller(), 8, 3, 2).expect("independent counts");
    assert_eq!(backend.path().rx.count(), 8);
    assert_eq!(backend.path().tx.count(), 3);
    assert_eq!(backend.path().rx.free_slots(), Ok(8));
    assert_eq!(backend.path().tx.free_slots(), Ok(3));
}

#[test]
fn descriptors_are_written_to_the_hardware_array() {
    let mut backend = backend();
    let rx = backend.post_rx_next().expect("rx post");
    backend.write_rx_descriptor(rx).expect("rx write");
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::rx_desc_status(0).expect("status")),
        RX_STATUS_OWN
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::rx_desc_address_lo(0).expect("address")),
        0x1000
    );

    let tx = backend.queue_tx_address(0x9000, 64).expect("tx post");
    backend.write_tx_descriptor(tx).expect("tx write");
    let status = backend
        .controller()
        .seam
        .register(regs::tx_desc_status(0).expect("status"));
    assert_ne!(status & TX_STATUS_OWN, 0);
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::tx_desc_address_lo(0).expect("address")),
        0x9000
    );
}

#[test]
fn consumer_status_reads_the_front_descriptor() {
    let mut backend = backend();
    let post = backend.post_rx_next().expect("post");
    backend.write_rx_descriptor(post).expect("write");
    assert!(backend.rx_consumer_status().expect("rx status").own());
    let tx = backend.queue_tx_address(0x9000, 64).expect("tx post");
    backend.write_tx_descriptor(tx).expect("tx write");
    assert!(backend.tx_consumer_status().expect("tx status").own());
}

#[test]
fn program_rings_writes_the_documented_pi4_setup() {
    let mut backend = backend();
    backend.program_rings().expect("rings");
    let setup = Controller::<FakeSeam>::ring_setup();
    let queue = regs::DEFAULT_QUEUE;
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::rx_dma_ring_buf_size(queue).expect("rx size")),
        setup.buf_size
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::rx_dma_end_addr_lo(queue).expect("rx end")),
        setup.end_address
    );
    assert_eq!(
        backend.controller().seam.register(regs::RX_DMA_CTRL),
        regs::RX_DMA_CTRL_EN | regs::rx_dma_ctrl_rbuf_en(queue)
    );
    assert_eq!(
        backend
            .controller()
            .seam
            .register(regs::tx_dma_ring_buf_size(queue).expect("tx size")),
        setup.buf_size
    );
    assert_eq!(
        backend.controller().seam.register(regs::TX_DMA_CTRL),
        regs::TX_DMA_CTRL_EN | regs::tx_dma_ctrl_rbuf_en(queue)
    );
    assert_eq!(
        backend.controller().seam.register(regs::RBUF_CTRL),
        regs::RBUF_ALIGN_2B
    );
    let command = backend.controller().seam.register(regs::UMAC_CMD);
    assert_eq!(
        command & (regs::UMAC_CMD_RXEN | regs::UMAC_CMD_TXEN),
        regs::UMAC_CMD_RXEN | regs::UMAC_CMD_TXEN
    );
}

#[test]
fn program_rings_enables_the_default_dma_ring_like_the_bsd_donors() {
    let mut backend = backend();
    backend.program_rings().expect("rings");
    // FreeBSD gen_init_rxring()/gen_init_txring() and NetBSD genet_init_rings()
    // both program GENET_*_DMA_RING_CFG = __BIT(qid) for the default queue.
    let enable = 1u32 << u32::from(regs::DEFAULT_QUEUE);
    assert_eq!(
        backend.controller().seam.register(regs::RX_DMA_RING_CFG),
        enable
    );
    assert_eq!(
        backend.controller().seam.register(regs::TX_DMA_RING_CFG),
        enable
    );
}

#[test]
fn sample_link_reads_bmsr_and_auxsts() {
    let mut controller = ready_controller();
    controller.seam.set_mdio(MII_BMSR, BMSR_LINK | BMSR_ACOMP);
    controller
        .seam
        .set_mdio(BRGPHY_MII_AUXSTS, AUXSTS_RES_1000FD);
    let mut backend = FrameBackend::new(controller).expect("backend");
    assert_eq!(
        backend.sample_link(),
        Ok((BMSR_LINK | BMSR_ACOMP, AUXSTS_RES_1000FD))
    );
    assert_eq!(backend.poll_link(), Ok(None));
    assert_eq!(
        backend.poll_link(),
        Ok(Some(LinkEvent::Up {
            speed: Speed::Thousand,
            duplex: Duplex::Full,
        }))
    );
}
