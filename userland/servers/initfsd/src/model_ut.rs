// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use alloc::format;
use alloc::string::String;
use raven_proto_fs::DirEntryIter;

fn entry(path: &'static str, data: &'static [u8]) -> FileEntry<'static> {
    FileEntry {
        path,
        mode: 0o644,
        mtime: 1_700_000_000,
        data_offset: 0,
        data_len: data.len() as u64,
    }
}

fn model() -> Model {
    Model::new(&[
        entry("/a", b"alpha"),
        entry("/dir/b", b"beta"),
        entry("/dir/sub/c", b"gamma"),
    ])
    .unwrap()
}

fn names(model: &Model, dir: usize) -> Vec<String> {
    let mut output = [0u8; 1024];
    let length = model.readdir(dir, 0, &mut output).unwrap();
    DirEntryIter::new(&output[..length])
        .map(|entry| entry.unwrap().name.to_vec())
        .map(|name| String::from_utf8(name).unwrap())
        .collect()
}

#[test]
fn empty_model_has_a_root() {
    let model = Model::new(&[]).unwrap();
    assert_eq!(model.dir_count(), 1);
    assert_eq!(model.file_count(), 0);
    assert_eq!(model.lookup("/").unwrap(), NodeRef::Dir(0));
}

#[test]
fn lookup_empty_path_is_root() {
    let model = model();
    assert_eq!(model.lookup("").unwrap(), NodeRef::Dir(0));
    assert_eq!(model.lookup("/").unwrap(), NodeRef::Dir(0));
}

#[test]
fn lookup_file() {
    let model = model();
    assert_eq!(model.lookup("/a").unwrap(), NodeRef::File(0));
}

#[test]
fn lookup_nested_file() {
    let model = model();
    assert_eq!(model.lookup("/dir/sub/c").unwrap(), NodeRef::File(2));
}

#[test]
fn lookup_missing_is_enoent() {
    let model = model();
    assert_eq!(model.lookup("/missing"), Err(Errno::ENOENT));
}

#[test]
fn file_as_intermediate_is_enotdir() {
    let model = model();
    assert_eq!(model.lookup("/a/b"), Err(Errno::ENOTDIR));
}

#[test]
fn file_as_final_is_a_file() {
    let model = model();
    let node = model.lookup("/a").unwrap();
    assert!(matches!(node, NodeRef::File(_)));
}

#[test]
fn duplicate_path_is_eexist() {
    assert_eq!(
        Model::new(&[entry("/a", b"1"), entry("/a", b"2")]).err(),
        Some(Errno::EEXIST)
    );
}

#[test]
fn file_directory_conflict_is_eexist() {
    assert_eq!(
        Model::new(&[entry("/a", b"1"), entry("/a/b", b"2")]).err(),
        Some(Errno::ENOTDIR)
    );
}

#[test]
fn directory_file_conflict_is_eexist() {
    assert_eq!(
        Model::new(&[entry("/a/b", b"1"), entry("/a", b"2")]).err(),
        Some(Errno::EEXIST)
    );
}

#[test]
fn relative_entry_path_is_einval() {
    assert_eq!(Model::new(&[entry("a", b"1")]).err(), Some(Errno::EINVAL));
}

#[test]
fn dot_component_is_einval() {
    assert_eq!(
        Model::new(&[entry("/a/../b", b"1")]).err(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        Model::new(&[entry("/a/./b", b"1")]).err(),
        Some(Errno::EINVAL)
    );
}

#[test]
fn nul_path_is_einval() {
    assert_eq!(
        Model::new(&[entry("/a\0b", b"1")]).err(),
        Some(Errno::EINVAL)
    );
}

#[test]
fn long_name_is_enametoolong() {
    let name = "x".repeat(256);
    let path = alloc::format!("/{name}");
    let entry = FileEntry {
        path: &path,
        mode: 0o644,
        mtime: 1_700_000_000,
        data_offset: 0,
        data_len: 1,
    };
    assert_eq!(Model::new(&[entry]).err(), Some(Errno::ENAMETOOLONG));
}

#[test]
fn empty_path_is_einval() {
    assert_eq!(Model::new(&[entry("/", b"1")]).err(), Some(Errno::EINVAL));
}

#[test]
fn deep_path_is_synthesized() {
    let entry = entry("/a/b/c/d/e", b"x");
    let model = Model::new(&[entry]).unwrap();
    assert_eq!(model.lookup("/a/b/c/d/e").unwrap(), NodeRef::File(0));
    assert_eq!(model.dir_count(), 5);
}

#[test]
fn read_file_from_start() {
    let model = model();
    let mut buffer = [0u8; 8];
    assert_eq!(model.read_file(0, 0, &mut buffer, b"alpha"), Ok(5));
    assert_eq!(&buffer[..5], b"alpha");
}

#[test]
fn read_file_offset_and_eof() {
    let model = model();
    let mut buffer = [0u8; 8];
    assert_eq!(model.read_file(0, 2, &mut buffer, b"alpha"), Ok(3));
    assert_eq!(&buffer[..3], b"pha");
    assert_eq!(model.read_file(0, 5, &mut buffer, b"alpha"), Ok(0));
    assert_eq!(model.read_file(0, 100, &mut buffer, b"alpha"), Ok(0));
}

#[test]
fn read_file_short_buffer() {
    let model = model();
    let mut buffer = [0u8; 2];
    assert_eq!(model.read_file(0, 0, &mut buffer, b"alpha"), Ok(2));
    assert_eq!(&buffer, b"al");
}

#[test]
fn read_file_invalid_index_is_ebadf() {
    let model = model();
    let mut buffer = [0u8; 4];
    assert_eq!(
        model.read_file(99, 0, &mut buffer, b"alpha"),
        Err(Errno::EBADF)
    );
}

#[test]
fn read_file_rejects_a_payload_of_the_wrong_length() {
    let model = model();
    let mut buffer = [0u8; 8];
    assert_eq!(model.read_file(0, 0, &mut buffer, b"alph"), Err(Errno::EIO));
}

#[test]
fn file_range_reports_the_archive_slice() {
    let entry = FileEntry {
        path: "/x",
        mode: 0o644,
        mtime: 1_700_000_000,
        data_offset: 8192,
        data_len: 5,
    };
    let model = Model::new(&[entry]).unwrap();
    assert_eq!(model.file_range(0), Ok((8192, 5)));
    assert_eq!(model.file_range(99), Err(Errno::EBADF));
}

const WINDOW_PAGE: u64 = 4096;
const WINDOW_LEN: u64 = 6 * 1024 * 1024;
const WINDOW_DATA_OFFSET: u64 = 4096;

fn window_model(data_offset: u64, data_len: u64) -> Model {
    Model::new(&[FileEntry {
        path: "/big.bin",
        mode: 0o644,
        mtime: 1_700_000_000,
        data_offset,
        data_len,
    }])
    .unwrap()
}

#[test]
fn read_window_aligned_page_returns_one_page() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(
        model.read_window(0, 0, WINDOW_PAGE),
        Ok(Some((WINDOW_DATA_OFFSET, WINDOW_PAGE)))
    );
}

#[test]
fn read_window_unaligned_page_keeps_the_exact_displacement() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(
        model.read_window(0, 1, WINDOW_PAGE),
        Ok(Some((WINDOW_DATA_OFFSET + 1, WINDOW_PAGE)))
    );
}

#[test]
fn read_window_short_final_byte_returns_one_byte() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(
        model.read_window(0, WINDOW_LEN - 1, WINDOW_PAGE),
        Ok(Some((WINDOW_DATA_OFFSET + WINDOW_LEN - 1, 1)))
    );
}

#[test]
fn read_window_stops_at_the_entry_end() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(
        model.read_window(0, WINDOW_LEN - 10, WINDOW_PAGE),
        Ok(Some((WINDOW_DATA_OFFSET + WINDOW_LEN - 10, 10)))
    );
}

#[test]
fn read_window_zero_request_maps_nothing() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(model.read_window(0, 0, 0), Ok(None));
}

#[test]
fn read_window_at_eof_maps_nothing() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(model.read_window(0, WINDOW_LEN, WINDOW_PAGE), Ok(None));
    assert_eq!(model.read_window(0, WINDOW_LEN + 1, WINDOW_PAGE), Ok(None));
}

#[test]
fn read_window_of_a_zero_length_entry_maps_nothing() {
    let model = window_model(WINDOW_DATA_OFFSET, 0);
    assert_eq!(model.read_window(0, 0, WINDOW_PAGE), Ok(None));
}

#[test]
fn read_window_rejects_an_entry_extent_that_overflows() {
    let model = window_model(u64::MAX - 3, 10);
    assert_eq!(model.read_window(0, 0, WINDOW_PAGE), Err(Errno::EOVERFLOW));
}

#[test]
fn read_window_rejects_an_unknown_file() {
    let model = window_model(WINDOW_DATA_OFFSET, WINDOW_LEN);
    assert_eq!(model.read_window(9, 0, WINDOW_PAGE), Err(Errno::EBADF));
}

#[test]
fn stat_file() {
    let model = model();
    let stat = model.stat(NodeRef::File(0)).unwrap();
    assert_eq!(stat.ino, 1);
    assert_eq!(stat.size, 5);
    assert_eq!(stat.blocks, 1);
    assert_eq!(stat.mode, S_IFREG | 0o644);
    assert_eq!(stat.nlink, 1);
}

#[test]
fn stat_directory() {
    let model = model();
    let stat = model.stat(NodeRef::Dir(0)).unwrap();
    assert_eq!(stat.mode, S_IFDIR | 0o755);
    assert_eq!(stat.nlink, 2);
    assert_eq!(stat.size, 0);
}

#[test]
fn stat_invalid_node_is_ebadf() {
    let model = model();
    assert_eq!(model.stat(NodeRef::File(99)), Err(Errno::EBADF));
    assert_eq!(model.stat(NodeRef::Dir(99)), Err(Errno::EBADF));
}

#[test]
fn statfs_is_read_only() {
    let model = model();
    let statfs = model.statfs();
    assert_eq!(statfs.block_size, 4096);
    assert_eq!(statfs.free_blocks, 0);
    assert_eq!(statfs.free_files, 0);
    assert_eq!(statfs.files, 6);
}

#[test]
fn readdir_root_is_sorted() {
    let model = model();
    assert_eq!(names(&model, 0), ["a", "dir"]);
}

#[test]
fn readdir_subdirectory() {
    let model = model();
    let dir = match model.lookup("/dir").unwrap() {
        NodeRef::Dir(index) => index,
        _ => panic!("dir is a directory"),
    };
    assert_eq!(names(&model, dir), ["b", "sub"]);
}

#[test]
fn readdir_cookie_continues() {
    let model = model();
    let mut first = [0u8; 24];
    let mut second = [0u8; 24];
    assert_eq!(model.readdir(0, 0, &mut first), Ok(24));
    assert_eq!(model.readdir(0, 24, &mut second), Ok(24));
    let first_name = DirEntryIter::new(&first).next().unwrap().unwrap();
    let second_name = DirEntryIter::new(&second).next().unwrap().unwrap();
    assert_eq!(first_name.name, b"a");
    assert_eq!(second_name.name, b"dir");
}

#[test]
fn readdir_end_cookie_returns_zero() {
    let model = model();
    let mut buffer = [0u8; 64];
    assert_eq!(model.readdir(0, 48, &mut buffer), Ok(0));
}

#[test]
fn readdir_mid_cookie_is_einval() {
    let model = model();
    let mut buffer = [0u8; 64];
    assert_eq!(model.readdir(0, 5, &mut buffer), Err(Errno::EINVAL));
}

#[test]
fn readdir_small_buffer_is_einval() {
    let model = model();
    let mut buffer = [0u8; 8];
    assert_eq!(model.readdir(0, 0, &mut buffer), Err(Errno::EINVAL));
}

#[test]
fn readdir_invalid_directory_is_ebadf() {
    let model = model();
    let mut buffer = [0u8; 64];
    assert_eq!(model.readdir(99, 0, &mut buffer), Err(Errno::EBADF));
}

#[test]
fn readdir_300_entries_across_reads() {
    let mut entries = Vec::new();
    let names: Vec<String> = (0..300).map(|index| format!("/f{index:03}")).collect();
    for name in &names {
        entries.push(FileEntry {
            path: name,
            mode: 0o644,
            mtime: 1_700_000_000,
            data_offset: 0,
            data_len: 1,
        });
    }
    let model = Model::new(&entries).unwrap();
    let mut buffer = [0u8; 512];
    let mut cookie = 0u64;
    let mut seen = Vec::new();
    loop {
        let length = model.readdir(0, cookie, &mut buffer).unwrap();
        if length == 0 {
            break;
        }
        for item in DirEntryIter::new(&buffer[..length]) {
            let item = item.unwrap();
            seen.push(String::from_utf8(item.name.to_vec()).unwrap());
        }
        cookie += length as u64;
        assert!(seen.len() <= 300);
    }
    assert_eq!(seen.len(), 300);
    assert_eq!(seen[0], "f000");
    assert_eq!(seen[299], "f299");
}

#[test]
fn readdir_name_at_255_bytes() {
    let name = "z".repeat(255);
    let path = format!("/{name}");
    let entry = FileEntry {
        path: &path,
        mode: 0o644,
        mtime: 1_700_000_000,
        data_offset: 0,
        data_len: 1,
    };
    let model = Model::new(&[entry]).unwrap();
    let mut buffer = [0u8; 512];
    let length = model.readdir(0, 0, &mut buffer).unwrap();
    let item = DirEntryIter::new(&buffer[..length])
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(item.name.len(), 255);
}

#[test]
fn file_inode_is_entry_index_plus_one() {
    let model = model();
    assert_eq!(model.stat(NodeRef::File(2)).unwrap().ino, 3);
}

#[test]
fn directory_inodes_follow_file_inodes() {
    let model = model();
    let root = model.stat(NodeRef::Dir(0)).unwrap().ino;
    let dir = match model.lookup("/dir").unwrap() {
        NodeRef::Dir(index) => index,
        _ => panic!("dir is a directory"),
    };
    assert!(model.stat(NodeRef::Dir(dir)).unwrap().ino > root);
}

#[test]
fn trailing_slash_lookup_works() {
    let model = model();
    assert_eq!(
        model.lookup("/dir/").unwrap(),
        model.lookup("/dir").unwrap()
    );
}

#[test]
fn file_and_directory_counts() {
    let model = model();
    assert_eq!(model.file_count(), 3);
    assert_eq!(model.dir_count(), 3);
}

#[test]
fn name_reports_the_final_component() {
    let model = model();
    assert_eq!(model.name(NodeRef::File(0)), "a");
    assert_eq!(model.name(NodeRef::Dir(1)), "dir");
}

#[test]
fn modes_are_preserved_on_files() {
    let entry = FileEntry {
        path: "/x",
        mode: 0o600,
        mtime: 1_700_000_000,
        data_offset: 0,
        data_len: 1,
    };
    let model = Model::new(&[entry]).unwrap();
    assert_eq!(model.stat(NodeRef::File(0)).unwrap().mode, S_IFREG | 0o600);
}

#[test]
fn empty_directory_reads_zero() {
    let model = Model::new(&[]).unwrap();
    let mut buffer = [0u8; 32];
    assert_eq!(model.readdir(0, 0, &mut buffer), Ok(0));
}
