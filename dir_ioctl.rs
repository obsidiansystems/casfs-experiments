// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2026 Google LLC

//! Listing a directory with everything that is known about its entries.
//!
//! `api/ioctl/dirscan.go` has the same structs.

use crate::{
    dir,
    node::{
        Locked,
        Node, //
    },
    object::ObjectType,
    provider::MAX_ARI_LEN, //
};
use kernel::{
    bindings,
    error::to_result,
    ioctl::_IOWR,
    prelude::*,
    transmute::{
        AsBytes,
        FromBytes, //
    },
    uaccess::{
        UserPtr,
        UserSlice, //
    },
};

/// `struct casfs_read_dir_args`
#[repr(C)]
struct Args {
    buf: u64,
    buf_size: u64,
    /// These are set to what was written to the buffer.
    written: u64,
    count: u32,
    has_more: u32,
    /// The number of entries to skip. This is changed, so that the next call continues.
    cookie: u64,
}

// SAFETY: This has no padding.
unsafe impl AsBytes for Args {}

// SAFETY: All values are valid.
unsafe impl FromBytes for Args {}

/// `struct casfs_dir_entry`, which is followed by the name and the identifier.
#[repr(C)]
struct Entry {
    ctime_sec: u32,
    ctime_nsec: u32,
    mtime_sec: u32,
    mtime_nsec: u32,
    size: u64,
    ino: u64,
    dev: u32,
    mode: u32,
    uid: u32,
    gid: u32,
    dirtiness: i32,
    kind: u8,
    backend: u8,
    flags: u16,
    name_len: u16,
    ari_len: u16,
    hash: [u8; 20],
    commit_hash: [u8; 20],
    pad: [u8; 12],
}

const _: () = assert!(size_of::<Entry>() == 112);

// SAFETY: This has no padding, because the size is that of all members.
unsafe impl AsBytes for Entry {}

const READ_DIR_ENTRIES: u32 = _IOWR::<Args>(b'C' as u32, 2);

const FLAG_LOADED: u16 = 1 << 0;
const FLAG_EXCLUDED: u16 = 1 << 1;
const FLAG_DEBUG: u16 = 1 << 2;
const FLAG_HAS_ARI: u16 = 1 << 3;

const MAX_BUF_SIZE: u64 = 32 << 20;

/// Writes the entry for `node` to `out`.
fn describe(name: &[u8], node: &Node, out: &mut KVec<u8>) -> Result {
    let kind = node.kind();
    // Only files have an identifier. Another directory cannot be locked here.
    let file = kind.is_file().then(|| node.lock());
    let ari = file.as_ref().and_then(Locked::ari).map(CStr::to_bytes);
    if ari.is_some_and(|ari| ari.len() > MAX_ARI_LEN) {
        return Err(EINVAL);
    }

    let mut flags = 0;
    for (set, flag) in [
        (node.is_loaded(), FLAG_LOADED),
        (node.is_excluded(), FLAG_EXCLUDED),
        (node.is_debug(), FLAG_DEBUG),
        (ari.is_some(), FLAG_HAS_ARI),
    ] {
        if set {
            flags |= flag;
        }
    }
    let ari = ari.unwrap_or(b"");
    // Inodes that are not part of the content do not have these.
    let (hash, commit_hash, size) = if kind == ObjectType::CTRL {
        ([0; 20], [0; 20], node.size())
    } else {
        let (hash, commit_hash, size) = node.hashes();
        (hash.to_bytes(), commit_hash.to_bytes(), size)
    };

    let inode = node.inode();
    // SAFETY: The inode is valid. As for `stat()`, these can change in between.
    let entry = unsafe {
        let ctime = bindings::inode_get_ctime(inode);
        let mtime = bindings::inode_get_mtime(inode);
        Entry {
            ctime_sec: ctime.tv_sec as u32,
            ctime_nsec: ctime.tv_nsec as u32,
            mtime_sec: mtime.tv_sec as u32,
            mtime_nsec: mtime.tv_nsec as u32,
            size: size as u64,
            ino: (*inode).i_ino,
            dev: (*(*inode).i_sb).s_dev,
            mode: u32::from((*inode).i_mode),
            uid: (*inode).i_uid.val,
            gid: (*inode).i_gid.val,
            dirtiness: node.dirtiness(),
            kind: kind.raw() as u8,
            backend: node.raw_backend(),
            flags,
            name_len: name.len() as u16,
            ari_len: ari.len() as u16,
            hash,
            commit_hash,
            pad: [0; 12],
        }
    };

    out.clear();
    for part in [entry.as_bytes(), name, b"\0", ari, b"\0"] {
        out.extend_from_slice(part, GFP_KERNEL)?;
    }
    Ok(())
}

/// # Safety
///
/// `file` must be an open directory of this file system.
unsafe fn read_dir_entries(file: *mut bindings::file, arg: usize) -> Result {
    // SAFETY: The caller promises that this is an open directory.
    let node = unsafe {
        let inode = (*file).f_inode;
        to_result(bindings::inode_permission(
            bindings::file_mnt_idmap(file),
            inode,
            bindings::MAY_READ as c_int,
        ))?;
        Node::from_inode(inode)
    };

    let user_args = || UserSlice::new(UserPtr::from_addr(arg), size_of::<Args>());
    let mut args: Args = user_args().reader().read()?;
    if args.buf == 0
        || args.buf_size < size_of::<Entry>() as u64 + 2
        || args.buf_size > MAX_BUF_SIZE
        || args.buf.checked_add(args.buf_size).is_none()
    {
        return Err(EINVAL);
    }
    let mut out = UserSlice::new(
        UserPtr::from_addr(args.buf as usize),
        args.buf_size as usize,
    )
    .writer();

    let mut dir = node.lock();
    // SAFETY: This is the dentry of the directory.
    unsafe { dir::load(&mut dir, bindings::file_dentry(file)) }?;

    let mut entry = KVec::new();
    let mut index = 0;
    args.written = 0;
    args.count = 0;
    args.has_more = 0;
    for (name, child) in dir.index().iter() {
        if index < args.cookie {
            index += 1;
            continue;
        }
        describe(name.as_bytes(), child.node(), &mut entry)?;
        if entry.len() > out.len() {
            args.has_more = 1;
            break;
        }
        out.write_slice(&entry)?;
        args.written += entry.len() as u64;
        args.count += 1;
        index += 1;
    }
    args.cookie = index;
    user_args().writer().write(&args)
}

/// # Safety
///
/// `file` must be an open directory of this file system.
pub(crate) unsafe extern "C" fn ioctl(
    file: *mut bindings::file,
    cmd: c_uint,
    arg: c_ulong,
) -> c_long {
    if cmd != READ_DIR_ENTRIES {
        return ENOTTY.to_errno() as c_long;
    }
    // SAFETY: The caller promises this.
    match unsafe { read_dir_entries(file, arg) } {
        Ok(()) => 0,
        Err(e) => e.to_errno() as c_long,
    }
}
