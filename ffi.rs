// SPDX-License-Identifier: GPL-2.0

//! Declarations of the C parts of CASFS.

use crate::{
    hash::Hash,
    node::Node,
    provider::Provider,
    store::Store, //
};
use kernel::{
    bindings,
    prelude::*, //
};

/// Declares a C struct that Rust code only has pointers to.
macro_rules! opaque {
    ($($(#[$attr:meta])* $name:ident;)*) => {$(
        $(#[$attr])*
        #[repr(C)]
        pub(crate) struct $name {
            _private: [u8; 0],
        }
    )*};
}

opaque! {
    /// `struct casfs_sysfs`, the directory of a mount in sysfs.
    Sysfs;
    /// `struct cas_fs`, a mounted file system.
    Fs;
}

/// `enum cas_req_obj_type`
///
/// This is not a Rust `enum`, because the values come from C.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RequestType(c_uint);

impl RequestType {
    pub(crate) const BLOB: Self = Self(0);
    pub(crate) const TREE: Self = Self(1);
    pub(crate) const OBJECT: Self = Self(2);
}

// Some structs of the kernel contain empty structs, depending on its configuration. Only pointers to
// them are passed here.
#[allow(improper_ctypes)]
extern "C" {
    pub(crate) fn casfs_helper_provider(fs: *mut Fs) -> *const Provider;
    pub(crate) fn casfs_helper_blob_store(fs: *mut Fs) -> *const Store;
    pub(crate) fn casfs_helper_object_store(fs: *mut Fs) -> *const Store;
    pub(crate) fn casfs_helper_node_layout(out: *mut usize);
    pub(crate) fn casfs_helper_check(fs: *mut Fs) -> c_int;
    pub(crate) fn casfs_helper_ready(fs: *mut Fs) -> bool;
    pub(crate) fn casfs_helper_touch(inode: *mut bindings::inode);

    pub(crate) fn block_signals(old: *mut bindings::sigset_t);
    pub(crate) fn unblock_signals(old: *mut bindings::sigset_t);

    pub(crate) fn cas_dir_changed(dentry: *mut bindings::dentry);
    pub(crate) fn cas_dir_ensure_loaded(dentry: *mut bindings::dentry) -> c_int;
    pub(crate) fn cas_dir_snapshot(dentry: *mut bindings::dentry) -> c_int;
    pub(crate) fn cas_force_dir_hash(dentry: *mut bindings::dentry, hash: *const Hash) -> c_int;
    pub(crate) fn cas_dir_set_deeptree(dentry: *mut bindings::dentry, hash: *const Hash) -> c_int;
    pub(crate) fn cas_ctrl_xattr_set(
        dentry: *mut bindings::dentry,
        inode: *mut bindings::inode,
        name: *const c_char,
        value: *const c_void,
        size: usize,
    ) -> c_int;
    pub(crate) fn cas_getattr(
        idmap: *const bindings::mnt_idmap,
        path: *const bindings::path,
        stat: *mut bindings::kstat,
        request_mask: u32,
        flags: c_uint,
    ) -> c_int;
    pub(crate) fn cas_tap_open(file: *mut bindings::file, read_only: bool);
    pub(crate) fn cas_tap_attr_change(dentry: *mut bindings::dentry);

    pub(crate) fn cas_snapshot_node(node: *mut Node, hash: *mut Hash, size: *mut u64) -> c_int;

    pub(crate) fn casfs_sysfs_notify_upstream_status(sysfs: *mut Sysfs);
}
