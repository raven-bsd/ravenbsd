// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure read-only initfs tree model used by `initfsd`.
//!
//! The model synthesises directories from the sorted initfs paths, assigns stable inode numbers
//! (files keep the initfs entry index + 1, directories follow after the files), and packs K60
//! directory entries. It never mutates: all write operations are rejected by the server.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use raven_proto_fs::{
    DT_DIR, DT_LNK, DT_REG, DirEntry, DirEntryHeader, EXPECT_MISSING, Errno, FsNodeReply,
    OpenFlags, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, StatFs,
};

/// One read-only initfs file record.
///
/// The server maps only verified subranges, so the entry carries the payload range instead of
/// borrowing the whole archive: `data_offset` and `data_len` locate the bytes the handler maps
/// for one read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileEntry<'a> {
    /// Absolute initfs path starting with `/`.
    pub path: &'a [u8],
    /// Permission bits from the initfs header.
    pub mode: u32,
    /// Modification time in seconds since the Unix epoch.
    pub mtime: u64,
    /// Offset of the file contents from the start of the archive.
    pub data_offset: u64,
    /// Length of the file contents in bytes.
    pub data_len: u64,
}

/// A node reference inside a [`Model`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeRef {
    /// Index into the model's file array.
    File(usize),
    /// Index into the model's directory array; index 0 is the root.
    Dir(usize),
}

struct DirNode {
    name: Vec<u8>,
    ino: u64,
    mtime: u64,
    entries: BTreeMap<Vec<u8>, NodeRef>,
}

struct FileNode {
    name: Vec<u8>,
    ino: u64,
    mode: u32,
    mtime: u64,
    data_offset: u64,
    data_len: u64,
}

/// A read-only tree built from initfs entries.
pub struct Model {
    dirs: Vec<DirNode>,
    files: Vec<FileNode>,
    file_count: usize,
}

/// The bounded mapping window for one read.
///
/// `offset` is the absolute archive offset of the first byte; `len` is the number of bytes the
/// caller will copy. A caller maps only `[offset, offset + len)`, so the number of mapped pages
/// is `ceil(((offset % PAGE) + len) / PAGE)`, never the whole entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadWindow {
    /// Absolute archive offset of the first byte to map.
    pub offset: u64,
    /// Number of bytes available in this window.
    pub len: usize,
}

impl Model {
    /// Build the tree from `entries` in initfs order.
    ///
    /// Every directory prefix is created; a path used both as a file and as a directory, a
    /// duplicate path or an invalid component is rejected. Files keep inode `index + 1`;
    /// directories start at `entries.len() + 1`.
    pub fn new(entries: &[FileEntry<'_>]) -> Result<Self, Errno> {
        let root_ino = u64::try_from(entries.len())
            .map_err(|_| Errno::ENOMEM)?
            .checked_add(1)
            .ok_or(Errno::ENOMEM)?;
        // Directories are synthesized from file paths; they inherit the image epoch carried by
        // the entries (the first one is representative), so `/` and `/bin` are not 1970.
        let dir_mtime = entries.first().map_or(0, |entry| entry.mtime);
        let mut dirs = Vec::new();
        dirs.push(DirNode {
            name: b"/".to_vec(),
            ino: root_ino,
            mtime: dir_mtime,
            entries: BTreeMap::new(),
        });
        let mut files = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if entry.path.first() != Some(&b'/') {
                return Err(Errno::EINVAL);
            }
            let components = components(entry.path)?;
            if components.is_empty() {
                return Err(Errno::EINVAL);
            }
            let mut current = 0usize;
            for name in components.iter().take(components.len() - 1) {
                match dirs[current].entries.get(*name).copied() {
                    Some(NodeRef::Dir(dir)) => current = dir,
                    Some(NodeRef::File(_)) => return Err(Errno::ENOTDIR),
                    None => {
                        let ino = u64::try_from(entries.len() + dirs.len() + 1)
                            .map_err(|_| Errno::ENOMEM)?;
                        let dir = dirs.len();
                        dirs.push(DirNode {
                            name: name.to_vec(),
                            ino,
                            mtime: dir_mtime,
                            entries: BTreeMap::new(),
                        });
                        dirs[current]
                            .entries
                            .insert(name.to_vec(), NodeRef::Dir(dir));
                        current = dir;
                    }
                }
            }
            let name = components.last().ok_or(Errno::EINVAL)?;
            if dirs[current].entries.contains_key(*name) {
                return Err(Errno::EEXIST);
            }
            let ino = u64::try_from(index + 1).map_err(|_| Errno::ENOMEM)?;
            files.push(FileNode {
                name: name.to_vec(),
                ino,
                mode: entry.mode & (S_IFMT | 0o7777),
                mtime: entry.mtime,
                data_offset: entry.data_offset,
                data_len: entry.data_len,
            });
            dirs[current]
                .entries
                .insert(name.to_vec(), NodeRef::File(index));
        }
        let file_count = files.len();
        Ok(Self {
            dirs,
            files,
            file_count,
        })
    }

    /// Number of files.
    pub fn file_count(&self) -> usize {
        self.file_count
    }

    /// Number of directories, including the root.
    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    /// Look up an absolute or relative path.
    ///
    /// An empty path or `/` returns the root directory. A file used as an intermediate
    /// component is `ENOTDIR`; a missing component is `ENOENT`.
    pub fn lookup(&self, path: &str) -> Result<NodeRef, Errno> {
        self.lookup_bytes(path.as_bytes())
    }

    /// Look up an absolute or relative byte path.
    pub fn lookup_bytes(&self, path: &[u8]) -> Result<NodeRef, Errno> {
        let components = components(path)?;
        let mut current = NodeRef::Dir(0);
        for name in components {
            let NodeRef::Dir(dir) = current else {
                return Err(Errno::ENOTDIR);
            };
            current = *self.dirs[dir].entries.get(name).ok_or(Errno::ENOENT)?;
        }
        Ok(current)
    }

    /// Payload range of a file as `(archive_offset, length)`.
    pub fn file_range(&self, file: usize) -> Result<(u64, u64), Errno> {
        let node = self.files.get(file).ok_or(Errno::EBADF)?;
        Ok((node.data_offset, node.data_len))
    }

    /// Compute the bounded mapping window for `requested` bytes at `offset`.
    ///
    /// `offset` is the byte position inside the file; `len` is the number of bytes the caller
    /// will copy. A caller maps only `[offset, offset + len)`, so the number of mapped pages is
    /// `ceil(((offset % PAGE) + len) / PAGE)`, never the whole entry.
    ///
    /// Returns `None` at or beyond EOF (including a zero-length request), so the caller performs
    /// no mapping and returns zero. The archive extent is checked for arithmetic overflow; a
    /// malformed entry cannot produce a window.
    pub fn read_window(
        &self,
        file: usize,
        offset: u64,
        requested: usize,
    ) -> Result<Option<ReadWindow>, Errno> {
        let node = self.files.get(file).ok_or(Errno::EBADF)?;
        if requested == 0 || offset >= node.data_len {
            return Ok(None);
        }
        let requested = u64::try_from(requested).map_err(|_| Errno::EINVAL)?;
        let len = (node.data_len - offset).min(requested);
        let offset = node
            .data_offset
            .checked_add(offset)
            .ok_or(Errno::EOVERFLOW)?;
        if offset.checked_add(len).is_none() {
            return Err(Errno::EOVERFLOW);
        }
        let len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
        Ok(Some(ReadWindow { offset, len }))
    }

    /// Read `file` at `offset` from its mapped payload `data`.
    ///
    /// The caller maps exactly the file's verified subrange and passes those bytes; the model
    /// never owns or caches payload memory. Returns the number of bytes copied (short at EOF).
    pub fn read_file(
        &self,
        file: usize,
        offset: u64,
        out: &mut [u8],
        data: &[u8],
    ) -> Result<usize, Errno> {
        let node = self.files.get(file).ok_or(Errno::EBADF)?;
        if data.len() as u64 != node.data_len {
            return Err(Errno::EIO);
        }
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let available = data.get(start..).unwrap_or(&[]);
        let length = available.len().min(out.len());
        let target = out.get_mut(..length).ok_or(Errno::EINVAL)?;
        target.copy_from_slice(available.get(..length).unwrap_or(&[]));
        Ok(length)
    }

    /// Provider node reference for one model node.
    fn node_reference(node: NodeRef) -> u64 {
        match node {
            NodeRef::File(index) => (index as u64) << 1,
            NodeRef::Dir(index) => ((index as u64) << 1) | 1,
        }
    }

    /// Decode one FsNode reference into its file or directory index.
    pub fn node_from_reference(reference: u64) -> Result<NodeRef, Errno> {
        let index = usize::try_from(reference >> 1).map_err(|_| Errno::EBADF)?;
        if reference & 1 == 0 {
            Ok(NodeRef::File(index))
        } else {
            Ok(NodeRef::Dir(index))
        }
    }

    fn reply_for(&self, node: NodeRef) -> Result<FsNodeReply, Errno> {
        let kind = match node {
            NodeRef::File(index) => {
                let file = self.files.get(index).ok_or(Errno::EBADF)?;
                match file.mode & S_IFMT {
                    S_IFLNK => DT_LNK,
                    S_IFDIR => DT_DIR,
                    _ => DT_REG,
                }
            }
            NodeRef::Dir(index) => {
                self.dirs.get(index).ok_or(Errno::EBADF)?;
                DT_DIR
            }
        };
        Ok(FsNodeReply {
            kind: u16::from(kind),
            flags: 0,
            reference: Self::node_reference(node),
            cookie: 0,
            length: 0,
        })
    }

    /// The mount root as an FsNode reply.
    pub fn fsnode_root(&self) -> FsNodeReply {
        FsNodeReply {
            kind: u16::from(DT_DIR),
            flags: 0,
            reference: Self::node_reference(NodeRef::Dir(0)),
            cookie: 0,
            length: 0,
        }
    }

    /// Resolve one child of a pinned directory without following a final link.
    pub fn fsnode_child(&self, dir_ref: u64, name: &[u8]) -> Result<FsNodeReply, Errno> {
        let NodeRef::Dir(dir) = Self::node_from_reference(dir_ref)? else {
            return Err(Errno::ENOTDIR);
        };
        let child = *self
            .dirs
            .get(dir)
            .ok_or(Errno::EBADF)?
            .entries
            .get(name)
            .ok_or(Errno::ENOENT)?;
        self.reply_for(child)
    }

    /// Resolve the final entry of `OPEN_FINAL` under a pinned parent, with the exact checks the
    /// read-only provider can make before any state is created.
    pub fn fsnode_open_final(
        &self,
        parent_ref: u64,
        expected: u64,
        flags: OpenFlags,
        requires_dir: bool,
        name: &[u8],
    ) -> Result<(NodeRef, FsNodeReply), Errno> {
        let NodeRef::Dir(dir) = Self::node_from_reference(parent_ref)? else {
            return Err(Errno::ENOTDIR);
        };
        let Some(child) = self
            .dirs
            .get(dir)
            .ok_or(Errno::EBADF)?
            .entries
            .get(name)
            .copied()
        else {
            return Err(if flags.create() {
                Errno::EROFS
            } else {
                Errno::ENOENT
            });
        };
        let reference = Self::node_reference(child);
        if expected != EXPECT_MISSING && expected != reference {
            return Err(Errno::ESTALE);
        }
        let stat = self.stat(child)?;
        let file_type = stat.mode & S_IFMT;
        if flags.writable() || flags.create() {
            return Err(Errno::EROFS);
        }
        if !flags.readable() && !flags.executable() {
            return Err(Errno::EBADF);
        }
        if file_type == S_IFLNK {
            // The walker expands links; a final link is only legal with O_NOFOLLOW, which this
            // read-only provider does not implement in the OPEN_FINAL cut.
            return Err(Errno::ELOOP);
        }
        if requires_dir && file_type != S_IFDIR {
            return Err(Errno::ENOTDIR);
        }
        let kind = if file_type == S_IFDIR { DT_DIR } else { DT_REG };
        Ok((
            child,
            FsNodeReply {
                kind: u16::from(kind),
                flags: 0,
                reference,
                cookie: 0,
                length: 0,
            },
        ))
    }

    /// The parent directory of a pinned node; the mount root is its own parent.
    /// Whether `node` descends from `root` in the provider parent chain.
    pub fn under_root(&self, root: u64, node: u64) -> Result<bool, Errno> {
        let mut current = node;
        for _ in 0..4096 {
            if current == root {
                return Ok(true);
            }
            let parent = self.fsnode_parent(current)?;
            if parent.reference == current {
                return Ok(false);
            }
            current = parent.reference;
        }
        Err(Errno::ELOOP)
    }

    /// Return the parent directory reply for one FsNode reference.
    pub fn fsnode_parent(&self, node_ref: u64) -> Result<FsNodeReply, Errno> {
        let node = Self::node_from_reference(node_ref)?;
        if matches!(node, NodeRef::Dir(0)) {
            return Ok(self.fsnode_root());
        }
        for (index, dir) in self.dirs.iter().enumerate() {
            if dir.entries.values().any(|child| *child == node) {
                return self.reply_for(NodeRef::Dir(index));
            }
        }
        Err(Errno::ENOENT)
    }

    /// Read directory records from a provider cookie; returns the bytes and the next cookie.
    pub fn fsnode_dir_read(
        &self,
        dir_ref: u64,
        cookie: u64,
        out: &mut [u8],
    ) -> Result<(usize, u64), Errno> {
        let NodeRef::Dir(dir) = Self::node_from_reference(dir_ref)? else {
            return Err(Errno::ENOTDIR);
        };
        let written = self.readdir(dir, cookie, out)?;
        let next = cookie
            .checked_add(u64::try_from(written).map_err(|_| Errno::EOVERFLOW)?)
            .ok_or(Errno::EOVERFLOW)?;
        Ok((written, next))
    }

    /// Pack directory entries from byte `cookie`, as K60 `READ` expects.
    pub fn readdir(&self, dir: usize, cookie: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let node = self.dirs.get(dir).ok_or(Errno::EBADF)?;
        let mut offset = 0u64;
        let mut written = 0usize;
        for (name, child) in &node.entries {
            let (ino, kind) = match *child {
                NodeRef::File(index) => (self.files.get(index).ok_or(Errno::EIO)?.ino, DT_REG),
                NodeRef::Dir(index) => (self.dirs.get(index).ok_or(Errno::EIO)?.ino, DT_DIR),
            };
            let entry = DirEntry {
                header: DirEntryHeader {
                    ino,
                    kind,
                    name_len: u8::try_from(name.len()).map_err(|_| Errno::ENAMETOOLONG)?,
                    pad: [0; 6],
                },
                name: name.as_slice(),
            };
            let length = entry.encoded_len();
            let start = offset;
            offset = offset.checked_add(length as u64).ok_or(Errno::EIO)?;
            if offset <= cookie {
                continue;
            }
            if start < cookie {
                return Err(Errno::EINVAL);
            }
            if written + length > out.len() {
                if written == 0 {
                    return Err(Errno::EINVAL);
                }
                break;
            }
            let slot = out
                .get_mut(written..written + length)
                .ok_or(Errno::EINVAL)?;
            entry.encode(slot).map_err(|_| Errno::EIO)?;
            written += length;
        }
        Ok(written)
    }

    /// Stat one node.
    pub fn stat(&self, node: NodeRef) -> Result<Stat, Errno> {
        match node {
            NodeRef::File(index) => {
                let file = self.files.get(index).ok_or(Errno::EBADF)?;
                let size = file.data_len;
                let mtime = i64::try_from(file.mtime).unwrap_or(0);
                let link = file.mode & S_IFMT == S_IFLNK;
                Ok(Stat {
                    ino: file.ino,
                    size,
                    blocks: if link { 0 } else { size.div_ceil(512) },
                    mode: (if link { S_IFLNK } else { S_IFREG }) | (file.mode & 0o7777),
                    nlink: 1,
                    mtime,
                    ctime: mtime,
                    atime: mtime,
                    ..Stat::default()
                })
            }
            NodeRef::Dir(index) => {
                let dir = self.dirs.get(index).ok_or(Errno::EBADF)?;
                let mtime = i64::try_from(dir.mtime).unwrap_or(0);
                Ok(Stat {
                    ino: dir.ino,
                    mode: S_IFDIR | 0o755,
                    nlink: 2,
                    mtime,
                    ctime: mtime,
                    atime: mtime,
                    ..Stat::default()
                })
            }
        }
    }

    /// Filesystem statistics for the read-only image.
    pub fn statfs(&self) -> StatFs {
        let bytes: usize = self
            .files
            .iter()
            .filter_map(|file| usize::try_from(file.data_len).ok())
            .sum();
        let blocks = (bytes / 4096) as u64;
        StatFs {
            block_size: 4096,
            blocks,
            free_blocks: 0,
            files: (self.files.len() + self.dirs.len()) as u64,
            free_files: 0,
        }
    }

    /// File name for a node (used by tests).
    pub fn name(&self, node: NodeRef) -> &[u8] {
        match node {
            NodeRef::File(index) => self.files.get(index).map_or(&[][..], |file| &file.name),
            NodeRef::Dir(index) => self.dirs.get(index).map_or(&[][..], |dir| &dir.name),
        }
    }
}

fn components(path: &[u8]) -> Result<Vec<&[u8]>, Errno> {
    if path.contains(&0) {
        return Err(Errno::EINVAL);
    }
    let mut result = Vec::new();
    for component in path
        .split(|byte| *byte == b'/')
        .filter(|component| !component.is_empty())
    {
        if component == b"." || component == b".." {
            return Err(Errno::EINVAL);
        }
        if component.len() > 255 {
            return Err(Errno::ENAMETOOLONG);
        }
        result.push(component);
    }
    Ok(result)
}

#[cfg(test)]
#[path = "model_ut.rs"]
mod tests;
