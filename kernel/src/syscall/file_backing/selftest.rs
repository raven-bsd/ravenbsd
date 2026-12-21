// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Deterministic PAGE_BYTES / SEND interleavings on the real pager object.
//! Runs before init under the existing aspace-selftest frame census.

use super::*;
use raven_pager::{PageIn, PageState, managed::ManagedPacket};

pub(crate) fn check() -> Result<(), u8> {
    let owner = crate::sched::kernel_process().ok_or(70)?;
    let key = FileKey::new(ProviderId::new(1).ok_or(71)?, 2, 1).ok_or(72)?;
    let size = 4 * frame::PAGE_SIZE - 3;
    let mut table = BackingCtl::new(1).ok_or(73)?;
    let (id, seq, lease) = table
        .grant(key, GRANT_PRIVATE, size, 0, frame::PAGE_SIZE, 1)
        .map_err(|_| 74)?;
    let ctl = Arc::new(ProviderCtl {
        id: 1,
        owner: Arc::downgrade(&owner),
        read_only: false,
        forward_fill: true,
        files: Arc::new(Mutex::new(Index::new(table, true))),
        transactions: Mutex::new(SparseIndex::new()),
    });
    let object = MemObject::new_paged(4, &owner).map_err(|_| 75)?;
    object.set_content_size(size);
    object.set_managed(ManagedBacking {
        registration: Arc::downgrade(&ctl),
        key,
        forward_fill: true,
        backing: id,
        seq,
        lease,
    });
    ctl.files
        .lock()
        .insert(id, object.clone())
        .map_err(|_| 75)?;
    let active = ctl.backing(id).map_err(|_| 76)?;
    let stage = |seq| -> Result<ManagedPageRequest, u8> {
        let (action, generation, _) = object.begin_page_in_run(0, 1);
        if action != PageIn::Send {
            return Err(77);
        }
        let packet = ManagedPacket::page_in(key, id, seq, 0, lease);
        let mut request =
            ManagedPageRequest::admit(&object, &packet, generation, size).map_err(|_| 78)?;
        let mut fill = FillFrame::new().map_err(|_| 79)?;
        fill.prefix(4)
            .map_err(|_| 79)?
            .copy_from_slice(&[1, 2, 3, 4]);
        request
            .stage(
                lease.get(),
                &mut Some(fill),
                Vec::new(),
                frame::PAGE_SIZE as usize,
            )
            .map_err(|_| 79)?;
        if object.begin_page_in_run(0, 1).0 != PageIn::Wait || object.frame_slots() != 0 {
            return Err(80);
        }
        Ok(request)
    };
    if stage(seq)?.complete(0, true) == 0 || object.page_state(0) != Some(PageState::Absent) {
        return Err(81);
    }
    let mut delayed = stage(seq)?;
    let next = {
        let mut files = ctl.files.lock();
        let token = files
            .table
            .begin(id, BEGIN_WRITE, seq, 0, size, size)
            .map_err(|_| 82)?;
        let next = files
            .table
            .finish(token, FINISH_COMMIT, size, size)
            .map_err(|_| 83)?;
        active.publish(&files, next).map_err(|_| 84)?;
        next
    };
    if delayed.complete(0, false) != i32::from(Errno::ESTALE.0)
        || object.page_state(0) != Some(PageState::Absent)
    {
        return Err(85);
    }
    let mut current = stage(next)?;
    if current.complete(0, false) != 0 || !object.page_ready(0) {
        return Err(86);
    }
    let mut bytes = [0; 4];
    if object.read_resident(0, &mut bytes).map_err(|_| 87)?.0 != 4 || bytes != [1, 2, 3, 4] {
        return Err(88);
    }
    object.truncate_from(0).map_err(|_| 89)?;
    object.set_content_size(size);
    for (cancelled, expected) in [(true, 0), (false, 2)] {
        let (action, generation, pages) = object.begin_page_in_run(0, 4);
        if action != PageIn::Send || pages != 4 || object.begin_page_in_run(2, 4).0 != PageIn::Wait
        {
            return Err(94);
        }
        let packet = ManagedPacket::page_in_run(key, id, next, 0, lease, pages);
        let mut batch =
            ManagedPageRequest::admit(&object, &packet, generation, size).map_err(|_| 95)?;
        let first = FillFrame::new().map_err(|_| 96)?;
        let second = FillFrame::new().map_err(|_| 96)?;
        batch
            .stage(
                lease.get(),
                &mut Some(first),
                vec![second],
                frame::PAGE_SIZE as usize,
            )
            .map_err(|_| 97)?;
        if (batch.complete(0, cancelled) != 0) != cancelled
            || object.ready_prefix(0, 4) != expected
            || object.pager_records() != usize::from(expected)
            || object.page_state(2) != Some(PageState::Absent)
            || object.page_state(3) != Some(PageState::Absent)
        {
            return Err(98);
        }
    }
    object.truncate_from(0).map_err(|_| 99)?;
    object.set_content_size(size);
    let mut delayed = stage(next)?;
    ctl.revoke();
    if delayed.complete(0, false) == 0 || object.frame_slots() != 0 || object.page_ready(0) {
        return Err(90);
    }
    crate::kprintln!("selftest: managed fill joined cancel=absent revoke=discard");
    crate::kprintln!("selftest: managed fill old-sequence=discard send=publish");
    crate::kprintln!("selftest: forward fill prefix=2 retry=ok cancel=ok");
    Ok(())
}
