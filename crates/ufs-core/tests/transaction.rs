// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF-15 transaction tests: a failed resize must leave the old EOF and bytes untouched.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{VecDisk, load_gz, read_all, vectors_dir};
use ufs_core::{BlockIo, IoError, MountOptions, Ufs};

/// A shared image whose writes can be cut after a limit, keeping the bytes visible to the test.
struct CutSharedDisk {
    data: Rc<RefCell<Vec<u8>>>,
    writes: Rc<Cell<usize>>,
    /// Fail exactly the write at this ordinal, once; later writes (the rollback) succeed.
    fail_at: Rc<Cell<Option<usize>>>,
}

impl CutSharedDisk {
    fn new(data: Rc<RefCell<Vec<u8>>>) -> Self {
        Self {
            data,
            writes: Rc::new(Cell::new(0)),
            fail_at: Rc::new(Cell::new(None)),
        }
    }
}

impl BlockIo for CutSharedDisk {
    fn size_bytes(&self) -> u64 {
        self.data.borrow().len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let data = self.data.borrow();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let source = data.get(start..end).ok_or(IoError)?;
        buf.copy_from_slice(source);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        if self.fail_at.get() == Some(self.writes.get()) {
            self.fail_at.set(None);
            return Err(IoError);
        }
        let mut data = self.data.borrow_mut();
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        let target = data.get_mut(start..end).ok_or(IoError)?;
        target.copy_from_slice(buf);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| (index.wrapping_mul(37) ^ 0x5a) as u8)
        .collect()
}

fn remount(data: &Rc<RefCell<Vec<u8>>>) -> Ufs<VecDisk> {
    let image = data.borrow().clone();
    Ufs::mount(VecDisk::new(image), MountOptions { read_only: false }).expect("remount")
}

#[test]
fn a_failed_shrink_keeps_the_old_eof_and_bytes() {
    // Try every cut from the first write through the end of the transaction. A resize that
    // reports an error must leave the old size and bytes; one that succeeds may publish the new
    // size.
    let mut saw_failure = false;
    for cut in 1..=8usize {
        let image = load_gz(&vectors_dir().join("golden").join("ufs2-b4096.img.gz"));
        let data = Rc::new(RefCell::new(image));
        let disk = CutSharedDisk::new(Rc::clone(&data));
        let writes = Rc::clone(&disk.writes);
        let fail_at = Rc::clone(&disk.fail_at);
        let mut ufs = Ufs::mount(disk, MountOptions { read_only: false }).expect("mount");
        let bsize = ufs.statfs().block_size as usize;
        let old_size = 2 * bsize;
        let bytes = pattern(old_size);
        let ino = ufs.alloc_inode(2, 0o100644).expect("alloc inode");
        ufs.write(ino, 0, &bytes).expect("write");
        ufs.sync().expect("sync");
        let before = writes.get();
        fail_at.set(Some(before.saturating_add(cut)));
        let result = ufs.truncate(ino, (bsize + 100) as u64);
        let expected_size = (bsize + 100) as u64;
        if result.is_err() {
            saw_failure = true;
            let mut check = remount(&data);
            let size = check.getattr(ino).expect("stat after failure").size;
            assert_eq!(
                size, old_size as u64,
                "cut {cut}: a failed resize changed the on-disk EOF"
            );
            assert_eq!(
                read_all(&mut check, ino, old_size as u64).expect("read after failure"),
                bytes,
                "cut {cut}: a failed resize changed bytes still inside the old EOF"
            );
        } else {
            let mut check = remount(&data);
            assert_eq!(
                check.getattr(ino).expect("stat after success").size,
                expected_size,
                "cut {cut}: a successful resize published the wrong EOF"
            );
        }
        // The failed mount is not reused; dropping it performs no further writes.
    }
    assert!(saw_failure, "the cut range never forced a resize failure");
}
