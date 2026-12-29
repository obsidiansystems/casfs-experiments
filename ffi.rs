// SPDX-License-Identifier: GPL-2.0

//! Declarations of the C parts of CASFS.

use crate::{
    hash::Hash,
    object::ObjectType,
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
    /// `struct cas_node`, an inode.
    Node;
}

/// `struct cas_rb_node`, an entry of a directory.
#[repr(C)]
pub(crate) struct DirIndexEntry {
    rb_node: bindings::rb_node,
    pub(crate) node: *mut Node,
    pub(crate) key: *const u8,
    pub(crate) name_len: c_int,
    pub(crate) inc_in_tree: bool,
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
    pub(crate) fn casfs_helper_first_entry(dir: *mut Node) -> *mut DirIndexEntry;
    pub(crate) fn casfs_helper_next_entry(entry: *mut DirIndexEntry) -> *mut DirIndexEntry;
    pub(crate) fn casfs_helper_node_type(node: *const Node) -> ObjectType;
    pub(crate) fn casfs_helper_node_is_excluded(node: *const Node) -> bool;

    pub(crate) fn cas_snapshot_node(node: *mut Node, hash: *mut Hash, size: *mut u64) -> c_int;

    pub(crate) fn casfs_sysfs_notify_upstream_status(sysfs: *mut Sysfs);
}
