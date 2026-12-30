// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

// Adapted from `fs/ramfs/inode.c` in the Linux kernel, which carries the following notice:
//
//   Resizable simple ram filesystem for Linux.
//
//   Copyright (C) 2000 Linus Torvalds.
//                 2000 Transmeta Corp.
//
//   Usage limits added by David Gibson, Linuxcare Australia.
//   This file is released under the GPL.

//! Directories to control a mount with. They are not part of any object.

use crate::{
    dir,
    file::Operations,
    inode::NewInode,
    node::Node,
    tap,
    vfs::Dentry, //
};
use kernel::{
    bindings,
    prelude::*, //
};

/// These directories only have what is made here.
pub(crate) static INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        lookup: Some(bindings::simple_lookup),
        rmdir: Some(bindings::simple_rmdir),
        unlink: Some(bindings::simple_unlink),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    });

/// # Safety
///
/// `parent` must be the dentry of a directory of this file system, and the caller must hold its
/// inode lock.
unsafe fn make_dir(
    parent: *mut bindings::dentry,
    name: &[u8],
    operations: &Operations<bindings::inode_operations>,
) -> Result<Dentry> {
    // SAFETY: The caller promises this. The operations of the kernel are never changed.
    unsafe {
        dir::make_named(parent, name, |dentry| {
            let new = NewInode::control(
                (*dentry).d_sb,
                (bindings::S_IFDIR | 0o755) as bindings::umode_t,
                operations.as_ptr(),
                &raw const bindings::simple_dir_operations,
            )?;
            // This is for `.`.
            bindings::inc_nlink(new.node().inode());
            bindings::d_make_persistent(dentry, new.into_raw());

            let parent = (*parent).d_inode;
            bindings::inc_nlink(parent);
            Node::from_inode(parent).touch();
            Ok(())
        })
    }
}

/// Makes the directory `name`, with one for each thing that can be controlled.
///
/// # Safety
///
/// `parent` must be the dentry of a directory of this file system, and the caller must hold its
/// inode lock.
pub(crate) unsafe fn make(parent: *mut bindings::dentry, name: &[u8]) -> Result {
    // SAFETY: The caller promises this. The new directory is locked while something is added to it.
    unsafe {
        let dir = make_dir(parent, name, &INODE_OPERATIONS)?;
        bindings::inode_lock_nested(
            dir.inode(),
            bindings::inode_i_mutex_lock_class_I_MUTEX_CHILD,
        );
        let result = make_dir(dir.as_ptr(), b"tap", &tap::DIR_INODE_OPERATIONS);
        bindings::inode_unlock(dir.inode());
        result.map(drop)
    }
}
