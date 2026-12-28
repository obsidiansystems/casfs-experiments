// SPDX-License-Identifier: GPL-2.0

//! Declarations of the C parts of CASFS.

use crate::{
    hash::Hash,
    object::ObjectType, //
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
    /// `struct cas_fs`, a mounted file system.
    Fs;
    /// `struct cas_node`, an inode.
    Node;
    /// `struct cas_provider`, which gets objects that are not in the cache.
    Provider;
    /// `struct cas_store`, a directory of files named by their hash.
    Store;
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
pub(crate) type RequestType = c_uint;

/// `cas_type_object`
pub(crate) const REQUEST_OBJECT: RequestType = 2;

// Some structs of the kernel contain empty structs, depending on its configuration. Only pointers to
// them are passed here.
#[allow(improper_ctypes)]
extern "C" {
    pub(crate) fn casfs_helper_provider(fs: *mut Fs) -> *mut Provider;
    pub(crate) fn casfs_helper_object_store(fs: *mut Fs) -> *mut Store;
    pub(crate) fn casfs_helper_create_scratch_file(store: *mut Store) -> *mut bindings::file;
    pub(crate) fn casfs_helper_remove_scratch(store: *mut Store, dentry: *mut bindings::dentry);
    pub(crate) fn casfs_helper_get_file_dentry(file: *mut bindings::file) -> *mut bindings::dentry;
    pub(crate) fn casfs_helper_first_entry(dir: *mut Node) -> *mut DirIndexEntry;
    pub(crate) fn casfs_helper_next_entry(entry: *mut DirIndexEntry) -> *mut DirIndexEntry;
    pub(crate) fn casfs_helper_node_type(node: *const Node) -> ObjectType;
    pub(crate) fn casfs_helper_node_is_excluded(node: *const Node) -> bool;

    pub(crate) fn cas_snapshot_node(node: *mut Node, hash: *mut Hash, size: *mut u64) -> c_int;

    pub(crate) fn cas_store_put_file(
        store: *mut Store,
        hash: *const Hash,
        dentry: *mut bindings::dentry,
    ) -> c_int;
    pub(crate) fn cas_store_put_meta_tree_file(
        store: *mut Store,
        hash: *const Hash,
        dentry: *mut bindings::dentry,
    ) -> c_int;

    pub(crate) fn cas_provider_query(
        provider: *mut Provider,
        hash: *const Hash,
        kind: *mut RequestType,
    ) -> c_int;
    pub(crate) fn cas_provider_path(
        provider: *mut Provider,
        kind: RequestType,
        hash: *const Hash,
        path: *mut bindings::path,
    ) -> c_int;
    pub(crate) fn cas_provider_query_tree(provider: *mut Provider, hash: *const Hash) -> c_int;
    pub(crate) fn cas_provider_tree_paths(
        provider: *mut Provider,
        hash: *const Hash,
        path: *mut bindings::path,
        meta_path: *mut bindings::path,
    ) -> c_int;
    pub(crate) fn cas_provider_queue_new_object(
        provider: *mut Provider,
        hash: *const Hash,
        kind: RequestType,
    );
}
