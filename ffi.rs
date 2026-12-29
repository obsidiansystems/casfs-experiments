// SPDX-License-Identifier: GPL-2.0

//! Declarations of the C parts of CASFS.

use crate::{
    node::Node,
    provider::Provider, //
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
    pub(crate) fn casfs_helper_node_layout(out: *mut usize);
    pub(crate) fn casfs_helper_check(fs: *mut Fs) -> c_int;
    pub(crate) fn casfs_helper_ready(fs: *mut Fs) -> bool;
    pub(crate) fn casfs_helper_init_locks(node: *mut Node, is_dir: bool);
    pub(crate) fn casfs_helper_lock_second(node: *mut Node);
    pub(crate) static casfs_helper_lookup_rcu: c_uint;
    pub(crate) fn casfs_helper_touch(inode: *mut bindings::inode);

    pub(crate) fn cas_ctrl_mnt(
        dentry: *mut bindings::dentry,
        node: *mut Node,
        name: *const u8,
        size: usize,
    ) -> c_int;
    pub(crate) fn cas_new_inode_locked(sb: *mut bindings::super_block) -> *mut bindings::inode;

    pub(crate) fn cas_tap_mkdir(dentry: *mut bindings::dentry);
    pub(crate) fn cas_tap_symlink(dentry: *mut bindings::dentry, target: *const c_char);
    pub(crate) fn cas_tap_symlink_read(dentry: *mut bindings::dentry);
    pub(crate) fn cas_tap_link(source: *mut bindings::dentry, dentry: *mut bindings::dentry);
    pub(crate) fn cas_tap_unlink(dentry: *mut bindings::dentry);
    pub(crate) fn cas_tap_rename(old: *mut bindings::dentry, new: *mut bindings::dentry);
    pub(crate) fn cas_tap_getattr(dentry: *mut bindings::dentry);
    pub(crate) fn cas_tap_readdir(file: *mut bindings::file);
    pub(crate) fn cas_tap_open(file: *mut bindings::file, read_only: bool);
    pub(crate) fn cas_tap_attr_change(dentry: *mut bindings::dentry);

    pub(crate) fn casfs_sysfs_notify_upstream_status(sysfs: *mut Sysfs);
}
