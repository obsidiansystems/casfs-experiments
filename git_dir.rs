// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The directory that a Git repository has its objects in.
//!
//! Every object that the store has, or that the daemon can get, appears in it when something looks
//! for its name. What Git writes goes into the store when it gets its final name.

use crate::{
    dir,
    ffi::RequestType,
    file::{
        self,
        Operations, //
    },
    git,
    hash::{
        Hash,
        HEX_LEN, //
    },
    inode::NewInode,
    node::{
        Backend,
        Node, //
    },
    object::ObjectType,
    signal::BlockedSignals, //
};
use core::ptr::null_mut;
use kernel::{
    bindings,
    error::from_err_ptr,
    prelude::*, //
};

/// Returns whether objects can be in a directory with this name. Git uses two digits, and the
/// store uses three.
fn is_object_dir_name(name: &[u8]) -> bool {
    matches!(name.len(), 2 | 3) && name.iter().all(u8::is_ascii_hexdigit)
}

/// Returns the hash of the object that has the name of `dentry`, together with that of its
/// directory.
///
/// # Safety
///
/// `dentry` must be valid, and the caller must hold the inode lock of its parent.
unsafe fn object_name(dentry: *mut bindings::dentry) -> Option<Hash> {
    let mut hex = [0; HEX_LEN];
    // SAFETY: The caller promises that the name of `dentry` does not change. That of its parent
    // can, but not while its lock is held.
    unsafe {
        let name = dir::name_of(dentry);
        let start = HEX_LEN.checked_sub(name.len())?;
        hex[start..].copy_from_slice(name);

        let parent = (*dentry).d_parent;
        let lock = &raw mut (*parent).d_lockref.__bindgen_anon_1.__bindgen_anon_1.lock;
        bindings::spin_lock(lock);
        let parent_name = dir::name_of(parent);
        let fits = parent_name.len() == start;
        if fits {
            hex[..start].copy_from_slice(parent_name);
        }
        bindings::spin_unlock(lock);
        fits.then(|| Hash::from_hex(&hex)).flatten()
    }
}

/// Looks up `dentry`. If it does not exist, `make` can make it.
///
/// # Safety
///
/// As for [`dir::lookup`].
unsafe fn lookup_or_make(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    flags: c_uint,
    make: impl FnOnce(*mut bindings::dentry) -> Result,
) -> *mut bindings::dentry {
    // SAFETY: The caller promises this.
    unsafe {
        let found = match from_err_ptr(dir::lookup(dir, dentry, flags)) {
            Ok(found) => found,
            Err(e) => return e.to_ptr(),
        };
        let target = if found.is_null() { dentry } else { found };
        if dir::is_positive(target) {
            return found;
        }
        match make(target) {
            Ok(()) => found,
            Err(e) => {
                if !found.is_null() {
                    bindings::dput(found);
                }
                if e == ENOENT {
                    // This is tried again the next time, see `dir::can_appear_in()`.
                    null_mut()
                } else {
                    e.to_ptr()
                }
            }
        }
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn objects_lookup(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    flags: c_uint,
) -> *mut bindings::dentry {
    // SAFETY: The VFS passes a new dentry in a directory of this file system.
    unsafe {
        lookup_or_make(dir, dentry, flags, |dentry| {
            if is_object_dir_name(dir::name_of(dentry)) {
                dir::make_dir(dentry, ObjectType::GIT_OBJECT_DIR, None)
            } else {
                Ok(())
            }
        })
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn objects_mkdir(
    _: *const bindings::mnt_idmap,
    _: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    mode: bindings::umode_t,
) -> *mut bindings::dentry {
    // SAFETY: The VFS passes a negative dentry in a directory of this file system that is locked.
    unsafe {
        let kind = if is_object_dir_name(dir::name_of(dentry)) {
            ObjectType::GIT_OBJECT_DIR
        } else {
            ObjectType::DIR
        };
        match dir::make_dir(dentry, kind, Some(u32::from(mode))) {
            Ok(()) => null_mut(),
            Err(e) => e.to_ptr(),
        }
    }
}

/// If `new` has the name of an object, puts the content of `old` into the store.
///
/// # Safety
///
/// `old` must be positive, and the caller must hold the inode lock of the parent of `new`.
unsafe fn store(old: *mut bindings::dentry, new: *mut bindings::dentry) -> Result {
    // SAFETY: The caller promises this.
    let (hash, node) = unsafe { (object_name(new), Node::from_inode((*old).d_inode)) };
    let Some(hash) = hash else {
        return Ok(());
    };
    if !node.kind().is_file() {
        return Err(EINVAL);
    }
    let content = file::content(node)?;
    git::import(node.provider(), &content, &hash)
        .inspect_err(|e| pr_err!("failed to store a git object: {e:?}\n"))
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn rename(
    idmap: *const bindings::mnt_idmap,
    old_dir: *mut bindings::inode,
    old: *mut bindings::dentry,
    new_dir: *mut bindings::inode,
    new: *mut bindings::dentry,
    flags: c_uint,
) -> c_int {
    // SAFETY: The VFS passes files of this file system, and holds the locks.
    unsafe {
        match store(old, new) {
            Ok(()) => dir::rename(idmap, old_dir, old, new_dir, new, flags),
            Err(e) => e.to_errno(),
        }
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn link(
    source: *mut bindings::dentry,
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
) -> c_int {
    // SAFETY: The VFS passes files of this file system, and holds the locks.
    unsafe {
        match store(source, dentry) {
            Ok(()) => dir::link(source, dir, dentry),
            Err(e) => e.to_errno(),
        }
    }
}

/// Makes the file of an object, if there is one with the name of `dentry`.
///
/// # Safety
///
/// As for [`dir::create`].
unsafe fn make_object(dentry: *mut bindings::dentry) -> Result {
    // SAFETY: The caller promises this.
    unsafe {
        let Some(hash) = object_name(dentry) else {
            return Ok(());
        };
        let parent = Node::from_inode((*(*dentry).d_parent).d_inode);
        let info = parent.provider().stat(&hash)?;
        let is_blob = info.kind == RequestType::BLOB;
        let size = if is_blob {
            git::exported_size(info.size)
        } else {
            info.size
        };

        let sb = (*dentry).d_sb;
        let new = NewInode::new(sb, ObjectType::REG, &hash, size as i64, Some(0o444))?;
        if !is_blob {
            new.node().lock().set_object();
        }
        (*new.node().inode()).__bindgen_anon_3.i_fop = FILE_OPERATIONS.as_ptr();
        dir::create(dentry, new, || {})
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn object_lookup(
    dir: *mut bindings::inode,
    dentry: *mut bindings::dentry,
    flags: c_uint,
) -> *mut bindings::dentry {
    // SAFETY: The VFS passes a new dentry in a directory of this file system.
    unsafe {
        lookup_or_make(dir, dentry, flags, |dentry| {
            // This can wait for the daemon, and Git does not expect to be interrupted here.
            let _signals = BlockedSignals::new();
            make_object(dentry)
        })
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn open(inode: *mut bindings::inode, file: *mut bindings::file) -> c_int {
    // SAFETY: The VFS passes a file of this file system that is being opened.
    let node = unsafe { Node::from_inode(inode) };
    let export = || -> Result {
        let mut node = node.lock();
        // The store only has the content of a blob, without what Git puts around it.
        if node.backend() != Backend::Blob || node.backing().is_some() {
            return Ok(());
        }
        let blob = node.provider().blob(&node.hash())?;
        // SAFETY: The inode is valid.
        let out = node.blobs().create_for_inode(unsafe { (*inode).i_ino })?;
        match git::export(&blob, &out) {
            Ok(size) => {
                node.set_scratch(out.path(), size);
                Ok(())
            }
            Err(e) => {
                pr_err!("failed to make a git object: {e:?}\n");
                node.blobs().remove(&out.dentry());
                Err(e)
            }
        }
    };
    match export() {
        // SAFETY: The VFS passes this.
        Ok(()) => unsafe { file::open(inode, file) },
        Err(e) => e.to_errno(),
    }
}

/// `.git/objects`
pub(crate) static OBJECTS_INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        lookup: Some(objects_lookup),
        mkdir: Some(objects_mkdir),
        rename: Some(rename),
        link: Some(link),
        ..dir::INODE_OPERATIONS.get()
    });

/// A directory with objects in `.git/objects`.
pub(crate) static OBJECT_INODE_OPERATIONS: Operations<bindings::inode_operations> =
    Operations::new(bindings::inode_operations {
        lookup: Some(object_lookup),
        rename: Some(rename),
        link: Some(link),
        ..dir::INODE_OPERATIONS.get()
    });

static FILE_OPERATIONS: Operations<bindings::file_operations> =
    Operations::new(bindings::file_operations {
        open: Some(open),
        ..file::FILE_OPERATIONS.get()
    });

/// Makes the directory `name` for the objects of a repository.
///
/// # Safety
///
/// `parent` must be the dentry of a directory of this file system, and the caller must hold its
/// inode lock.
pub(crate) unsafe fn make(parent: *mut bindings::dentry, name: &[u8]) -> Result {
    // SAFETY: The caller promises this. If the function finds a dentry, it takes a reference.
    unsafe {
        let dentry = from_err_ptr(bindings::lookup_one(
            &raw const bindings::nop_mnt_idmap,
            &mut crate::vfs::qstr(name),
            parent,
        ))?;
        let result = if dir::is_positive(dentry) {
            Err(EEXIST)
        } else {
            dir::make_dir(dentry, ObjectType::GIT_OBJECTS_DIR, None)
        };
        bindings::dput(dentry);
        result
    }
}
