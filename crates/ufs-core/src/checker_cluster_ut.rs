// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Actual cluster maps/histograms must match the fragment allocation state.

use super::*;
use crate::IoError;
use crate::mkfs::{MkfsOptions, format};

struct Disk(Vec<u8>);

impl BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        buf.copy_from_slice(self.0.get(start..end).ok_or(IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), IoError> {
        let start = usize::try_from(offset).map_err(|_| IoError)?;
        let end = start.checked_add(buf.len()).ok_or(IoError)?;
        self.0
            .get_mut(start..end)
            .ok_or(IoError)?
            .copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn cluster_image(version: u8, block_size: u32, fragments: u32) -> Disk {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024,
        version,
        block_size,
        fragment_size: block_size / fragments,
        bytes_per_inode: 4096.max(block_size / fragments),
        minfree: 5,
        label: "checker-clusters",
        timestamp: 1_767_225_600,
    };
    format(Disk(vec![0; opts.size as usize]), &opts)
        .unwrap()
        .unmount()
        .unwrap()
}

fn cluster_fixture(version: u8, fragments: u32) -> Disk {
    cluster_image(version, 4096, fragments)
}

fn assert_cluster_map(fs: &Superblock, raw: &[u8], blocks: &[u8]) {
    assert!(fs.contigsumsize > 0, "fixture did not enable clustering");
    let offset = read_u32_from(raw, CG_CLUSTEROFF_OFF).unwrap() as usize;
    let count = read_u32_from(raw, CG_NCLUSTERBLKS_OFF).unwrap() as usize;
    let clusters = &raw[offset..offset + count.div_ceil(8)];
    let mut free = 0;
    let mut histogram = vec![0u32; fs.contigsumsize as usize + 1];
    let mut run = 0usize;
    for block in 0..count {
        // Independent bit-by-bit oracle: do not reuse the builder's blkmap
        // extraction/counting expression to bless the same mistake twice.
        let expected = (0..fs.frag as usize)
            .all(|part| ffs_bitmap::bit_is_set(blocks, block * fs.frag as usize + part));
        if expected {
            free += 1;
            run += 1;
        } else if run > 0 {
            histogram[run.min(fs.contigsumsize as usize)] += 1;
            run = 0;
        }
        assert_eq!(
            ffs_bitmap::bit_is_set(clusters, block),
            expected,
            "frag={} cluster={block}: cluster bitmap disagrees with fragment bitmap",
            fs.frag
        );
    }
    if run > 0 {
        histogram[run.min(fs.contigsumsize as usize)] += 1;
    }
    assert!(free > 0, "fixture had no free blocks");
    let sums = read_u32_from(raw, CG_CLUSTERSUMOFF_OFF).unwrap() as usize;
    for (slot, &expected) in histogram.iter().enumerate().skip(1) {
        assert_eq!(
            read_u32_from(raw, sums + slot * 4).unwrap(),
            expected,
            "cluster histogram slot {slot} disagrees with independent fragment walk"
        );
    }
}

fn assert_rebuilt_clusters(fragments: u32) {
    for version in [1, 2] {
        for block_size in [4096, 8192] {
            let mut disk = cluster_image(version, block_size, fragments);
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            for cg in 0..checker.fs.ncg {
                let built = checker.build_cg(cg).unwrap();
                assert_cluster_map(&checker.fs, &built.raw, &built.block_map);
            }
        }
    }
}

#[test]
fn checker_clusters_one_fragment() {
    assert_rebuilt_clusters(1);
}
#[test]
fn checker_clusters_two_fragments() {
    assert_rebuilt_clusters(2);
}
#[test]
fn checker_clusters_four_fragments() {
    assert_rebuilt_clusters(4);
}
#[test]
fn checker_clusters_eight_fragments_control() {
    assert_rebuilt_clusters(8);
}

#[test]
fn repair_never_publishes_false_cluster_maps() {
    let mut disk = cluster_fixture(2, 1);
    {
        let checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        let cg = checker.fs.cgstart(0).unwrap() + checker.fs.cblkno as u64;
        let offset = checker.fs.frag_offset(cg).unwrap() as usize + CG_CS_OFF;
        let before = read_u32_from(&checker.disk.0, offset).unwrap();
        write_u32_at(&mut checker.disk.0, offset, before + 1).unwrap();
    }
    assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
    let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
    let actual = checker.read_cg_raw(0).unwrap();
    assert_cluster_map(&checker.fs, &actual.raw, &actual.block_map);
}

#[test]
fn readonly_checker_detects_cluster_bitmap_corruption() {
    let mut disk = cluster_fixture(2, 8);
    {
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        let group = checker.read_cg_raw(0).unwrap();
        let offset = read_u32_from(&group.raw, CG_CLUSTEROFF_OFF).unwrap() as usize;
        let count = read_u32_from(&group.raw, CG_NCLUSTERBLKS_OFF).unwrap() as usize;
        let bit = (0..count)
            .find(|&bit| ffs_bitmap::bit_is_set(&group.raw[offset..], bit))
            .unwrap();
        let cg = checker.fs.cgstart(0).unwrap() + checker.fs.cblkno as u64;
        let byte = checker.fs.frag_offset(cg).unwrap() as usize + offset + bit / 8;
        checker.disk.0[byte] &= !(1 << (bit % 8));
    }
    let before = disk.0.clone();
    assert!(
        !check(&mut disk, Mode::ReadOnly).unwrap().clean_after,
        "checker declared a corrupt cluster map clean"
    );
    assert_eq!(disk.0, before);
}

fn corrupt_cluster_summary(disk: &mut Disk) -> (u32, usize, u32) {
    let mut checker = Checker::new(disk, Mode::ReadOnly).unwrap();
    let group = checker.read_cg_raw(0).unwrap();
    let offset = read_u32_from(&group.raw, CG_CLUSTERSUMOFF_OFF).unwrap() as usize + 4;
    let old = read_u32_from(&group.raw, offset).unwrap();
    let cg = checker.fs.cgstart(0).unwrap() + checker.fs.cblkno as u64;
    let base = checker.fs.frag_offset(cg).unwrap() as usize;
    write_u32_at(&mut checker.disk.0, base + offset, old + 1).unwrap();
    (0, offset, old)
}

#[test]
fn readonly_checker_detects_cluster_histogram_corruption() {
    for version in [1, 2] {
        let mut disk = cluster_fixture(version, 8);
        corrupt_cluster_summary(&mut disk);
        let before = disk.0.clone();
        assert!(
            !check(&mut disk, Mode::ReadOnly).unwrap().clean_after,
            "checker declared a corrupt cluster histogram clean"
        );
        assert_eq!(disk.0, before);
    }
}

#[test]
fn repair_restores_cluster_histograms_not_only_the_superblock_counts() {
    for version in [1, 2] {
        let mut disk = cluster_fixture(version, 8);
        let (cg, offset, expected) = corrupt_cluster_summary(&mut disk);
        assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        let actual = checker.read_cg_raw(cg).unwrap();
        assert_eq!(
            read_u32_from(&actual.raw, offset).unwrap(),
            expected,
            "repair returned clean without restoring the cluster histogram"
        );
    }
}

#[test]
fn malformed_cluster_offsets_and_counts_are_detected_and_safely_rebuilt() {
    for field in [CG_CLUSTERSUMOFF_OFF, CG_CLUSTEROFF_OFF, CG_NCLUSTERBLKS_OFF] {
        let mut disk = cluster_fixture(2, 8);
        let (base, root_offset, root_bytes) = {
            let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
            let cg = checker.fs.cgstart(0).unwrap() + checker.fs.cblkno as u64;
            let base = checker.fs.frag_offset(cg).unwrap() as usize;
            let root = checker.read_inode(UFS_ROOTINO).unwrap();
            let root_offset = checker.fs.frag_offset(root.db[0]).unwrap() as usize;
            let root_bytes = checker.disk.0[root_offset..root_offset + 512].to_vec();
            write_u32_at(&mut checker.disk.0, base + field, u32::MAX).unwrap();
            (base, root_offset, root_bytes)
        };
        let before = disk.0.clone();
        assert!(
            !check(&mut disk, Mode::ReadOnly).unwrap().clean_after,
            "malformed cluster field {field} was called clean"
        );
        assert_eq!(disk.0, before);
        assert!(check(&mut disk, Mode::Repair).unwrap().clean_after);
        assert_ne!(read_u32_from(&disk.0, base + field).unwrap(), u32::MAX);
        assert_eq!(&disk.0[root_offset..root_offset + 512], root_bytes);
    }
}

#[test]
fn unused_high_cluster_bitmap_bits_are_not_corruption() {
    let opts = MkfsOptions {
        size: 16 * 1024 * 1024 + 3 * 4096,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "cluster-padding",
        timestamp: 1_767_225_600,
    };
    let mut disk = format(Disk(vec![0; opts.size as usize]), &opts)
        .unwrap()
        .unmount()
        .unwrap();
    let mut exercised = false;
    {
        let mut checker = Checker::new(&mut disk, Mode::ReadOnly).unwrap();
        for cg in 0..checker.fs.ncg {
            let raw = checker.read_cg_raw(cg).unwrap();
            let count = read_u32_from(&raw.raw, CG_NCLUSTERBLKS_OFF).unwrap() as usize;
            if count.is_multiple_of(8) {
                continue;
            }
            let offset = read_u32_from(&raw.raw, CG_CLUSTEROFF_OFF).unwrap() as usize;
            let frag = checker.fs.cgstart(cg).unwrap() + checker.fs.cblkno as u64;
            let base = checker.fs.frag_offset(frag).unwrap() as usize;
            checker.disk.0[base + offset + count / 8] |= !((1u8 << (count % 8)) - 1);
            exercised = true;
        }
    }
    assert!(exercised, "fixture did not have partial bitmap bytes");
    let before = disk.0.clone();
    assert!(
        check(&mut disk, Mode::ReadOnly).unwrap().clean_after,
        "unused cluster bitmap padding must not require repair"
    );
    assert_eq!(disk.0, before);
}
