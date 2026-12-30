// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! Extended attributes, which are how user space gets and sets hashes.

use crate::{
    ctrl,
    dir,
    file::{
        self,
        Operations, //
    },
    git_dir,
    hash::Hash,
    node::{
        Backend,
        Node, //
    },
    object::ObjectType, //
};
use kernel::{
    bindings, fmt,
    prelude::*,
    str::{
        as_char_ptr_in_const_context,
        parse_int::ParseInt,
        BStr,
        CString, //
    },
};

/// The value of an attribute.
enum Value {
    /// This needs space for a zero after it, which is not part of the size.
    Text(KVec<u8>),
    /// This is only as long as it is.
    Bytes(KVec<u8>),
}

impl Value {
    fn text(args: fmt::Arguments<'_>) -> Result<Self> {
        let mut text = KVec::new();
        text.extend_from_slice(CString::try_from_fmt(args)?.to_bytes(), GFP_KERNEL)?;
        Ok(Self::Text(text))
    }

    fn bytes(bytes: &[u8]) -> Result<Self> {
        let mut value = KVec::new();
        value.extend_from_slice(bytes, GFP_KERNEL)?;
        Ok(Self::Bytes(value))
    }

    fn flag(flag: bool) -> Result<Self> {
        Self::bytes(if flag { b"1" } else { b"0" })
    }

    /// Copies this to `buffer`, or only returns how long that has to be if it is null.
    ///
    /// # Safety
    ///
    /// `buffer` must be null, or valid for writes of `size` bytes.
    unsafe fn copy_to(&self, buffer: *mut u8, size: usize) -> Result<usize> {
        let (value, needed) = match self {
            Self::Text(text) => (text, text.len() + 1),
            Self::Bytes(bytes) => (bytes, bytes.len()),
        };
        if buffer.is_null() || size == 0 {
            return Ok(needed);
        }
        if size < needed {
            return Err(ERANGE);
        }
        // SAFETY: The caller promises that there is space for this.
        unsafe {
            buffer.copy_from_nonoverlapping(value.as_ptr(), value.len());
            if needed > value.len() {
                buffer.add(value.len()).write(0);
            }
        }
        Ok(value.len())
    }
}

fn parse_flag(value: &[u8]) -> Result<bool> {
    match value {
        b"0" => Ok(false),
        b"1" => Ok(true),
        _ => Err(EINVAL),
    }
}

/// Splits `value` at the colon at `at`, and returns what is before it and the number after it.
fn split_size(value: &[u8], at: Option<usize>) -> Result<(&[u8], i64)> {
    let at = at.ok_or(EINVAL)?;
    let size = u64::from_str(BStr::from_bytes(&value[at + 1..]))?;
    Ok((&value[..at], i64::try_from(size).map_err(|_| EINVAL)?))
}

/// An inode with the dentry that it was found with.
struct Target<'a> {
    node: &'a Node,
    dentry: *mut bindings::dentry,
}

impl Target<'_> {
    /// Computes the hash of a file, if it has to be.
    fn snapshot_file(&self) -> Result {
        if self.node.kind().is_file() {
            file::snapshot(self.node)?;
        }
        Ok(())
    }

    /// Computes the hash of a file or directory, if it has to be.
    fn snapshot(&self) -> Result {
        if self.node.kind().is_dir() {
            // SAFETY: The dentry is that of a directory.
            unsafe { dir::snapshot(self.dentry) }?;
        }
        self.snapshot_file()
    }

    fn backend_stat(&self) -> Result<Value> {
        if self.node.is_dirty() {
            self.snapshot()?;
        }

        let node = self.node.lock();
        let mode = node.mode();
        if node.backend() == Backend::Ari {
            let mut text = KVec::new();
            text.extend_from_slice(b"ari:", GFP_KERNEL)?;
            text.extend_from_slice(node.ari().map_or(b"", CStr::to_bytes), GFP_KERNEL)?;
            let end = CString::try_from_fmt(fmt!(":{}:{mode}", node.size()))?;
            text.extend_from_slice(end.to_bytes(), GFP_KERNEL)?;
            return Ok(Value::Text(text));
        }
        let (hash, _, size) = node.hashes();
        let size = if node.kind().is_dir() { 0 } else { size };
        Value::text(fmt!("hash:{hash}:{size}:{mode}"))
    }

    fn ari_size(&self) -> Result<Value> {
        let node = self.node.lock();
        if node.backend() != Backend::Ari {
            return Err(EOPNOTSUPP);
        }
        let mut text = KVec::new();
        text.extend_from_slice(node.ari().ok_or(EOPNOTSUPP)?.to_bytes(), GFP_KERNEL)?;
        let end = CString::try_from_fmt(fmt!(":{}", node.size()))?;
        text.extend_from_slice(end.to_bytes(), GFP_KERNEL)?;
        Ok(Value::Text(text))
    }

    /// Returns an attribute. If `query` is set, only its size matters.
    fn get(&self, name: &[u8], query: bool) -> Result<Value> {
        let node = self.node;
        let kind = node.kind();

        match name {
            b"fs_status" => return Value::text(fmt!("1")),
            b"type" => return Value::text(fmt!("{}", kind.name())),
            _ if kind == ObjectType::CTRL => return Err(EOPNOTSUPP),
            _ => {}
        }

        match name {
            b"hash" | b"bin_hash" => {
                if !query {
                    self.snapshot()?;
                }
                let hash = node.hash();
                if name == b"hash" {
                    Value::text(fmt!("{hash}"))
                } else {
                    Value::bytes(hash.as_bytes())
                }
            }
            b"backend_stat" => self.backend_stat(),
            b"hash_size" => {
                self.snapshot_file()?;
                let (hash, _, size) = node.hashes();
                Value::text(fmt!("{hash}:{size}"))
            }
            b"ari_size" => self.ari_size(),
            b"hash_stat" => {
                self.snapshot_file()?;
                let (hash, _, size) = node.hashes();
                let size = if kind.is_dir() { 0 } else { size };
                Value::text(fmt!("{hash}:{size}:{}", node.mode()))
            }
            b"dir_list_hash" if kind == ObjectType::DIR || kind == ObjectType::COMMIT => {
                let mut dir = node.lock();
                // SAFETY: This is the dentry of the directory.
                unsafe { dir::load(&mut dir, self.dentry) }?;
                Value::text(fmt!("{}", dir.names_hash()))
            }
            b"loaded" => Value::flag(node.is_loaded()),
            b"debug" => Value::flag(node.is_debug()),
            b"dirty" => Value::flag(node.is_dirty()),
            b"exclude" => Value::flag(node.is_excluded()),
            _ => Err(EOPNOTSUPP),
        }
    }

    fn set_hash(&self, hash: &Hash) -> Result {
        let kind = self.node.kind();
        if kind == ObjectType::DIR {
            // SAFETY: The dentry is that of a directory.
            unsafe { dir::force_hash(self.dentry, hash) }
        } else if kind.is_file() {
            let size = self.node.provider().blob(hash)?.size() as i64;
            // SAFETY: The dentry is that of a file.
            unsafe { file::force_hash(self.dentry, hash, size) }
        } else {
            Err(EOPNOTSUPP)
        }
    }

    fn set_deep_tree(&self, hash: &Hash) -> Result {
        // SAFETY: The dentry is that of a directory. Some of it may have changed even if this fails.
        unsafe {
            let result = dir::set_deep_tree(self.dentry, hash);
            dir::changed(self.dentry);
            result
        }
    }

    fn set_excluded(&self, excluded: bool) {
        if self.node.is_excluded() == excluded {
            return;
        }
        self.node.set_excluded(excluded);
        // SAFETY: The dentry is valid. Its parent only is itself if it is the root.
        unsafe {
            let parent = (*self.dentry).d_parent;
            if parent != self.dentry {
                dir::changed(parent);
            }
        }
    }

    fn set(&self, name: &[u8], value: &[u8]) -> Result {
        let node = self.node;
        let kind = node.kind();

        match name {
            b"hash" if kind == ObjectType::DIR || kind.is_file() => {
                self.set_hash(&Hash::from_hex(value).ok_or(EINVAL)?)
            }
            b"hash" => {
                Hash::from_hex(value).ok_or(EINVAL)?;
                Err(EOPNOTSUPP)
            }
            b"hash_size" if kind.is_file() => {
                let at = value.iter().position(|c| *c == b':');
                let (hash, size) = split_size(value, at)?;
                let hash = Hash::from_hex(hash).ok_or(EINVAL)?;
                // SAFETY: The dentry is that of a file.
                unsafe { file::force_hash(self.dentry, &hash, size) }
            }
            b"ari_size" if kind.is_file() => {
                let at = value.iter().rposition(|c| *c == b':');
                let (ari, size) = split_size(value, at)?;
                // SAFETY: The dentry is that of a file.
                unsafe { file::force_ari(self.dentry, ari, size) }
            }
            b"deeptree" if kind == ObjectType::DIR => {
                self.set_deep_tree(&Hash::from_hex(value).ok_or(EINVAL)?)
            }
            b"debug" => {
                node.set_debug(parse_flag(value)?);
                Ok(())
            }
            b"exclude" => {
                self.set_excluded(parse_flag(value)?);
                Ok(())
            }
            b"loaded" => {
                parse_flag(value)?;
                Err(EOPNOTSUPP)
            }
            _ => Err(EOPNOTSUPP),
        }
    }
}

/// Makes a directory that is not only for files, from its type and its name.
///
/// # Safety
///
/// `dentry` must be that of `node`, and the caller must hold the inode lock.
unsafe fn make_special(node: &Node, dentry: *mut bindings::dentry, value: &[u8]) -> Result {
    let at = value.iter().position(|c| *c == b':').ok_or(EINVAL)?;
    let (kind, name) = (&value[..at], &value[at + 1..]);
    if name.is_empty() {
        return Err(EINVAL);
    }
    // SAFETY: The caller promises this, and the name is valid.
    unsafe {
        match kind {
            b"ctrl" | b"gitobj" if node.kind() != ObjectType::DIR => Err(ENOTDIR),
            b"ctrl" => ctrl::make(dentry, name),
            b"gitobj" => git_dir::make(dentry, name),
            _ => Err(EINVAL),
        }
    }
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn get(
    _: *const bindings::xattr_handler,
    dentry: *mut bindings::dentry,
    inode: *mut bindings::inode,
    name: *const c_char,
    buffer: *mut c_void,
    size: usize,
) -> c_int {
    // SAFETY: The VFS passes an inode of this file system with its dentry, a string, and a buffer
    // of this size.
    let result = unsafe {
        let node = Node::from_inode(inode);
        node.provider().status().and_then(|()| {
            Target { node, dentry }
                .get(CStr::from_char_ptr(name).to_bytes(), size == 0)?
                .copy_to(buffer.cast(), size)
        })
    };
    result.map_or_else(|e| e.to_errno(), |len| len as c_int)
}

/// # Safety
///
/// This must only be called by the VFS.
unsafe extern "C" fn set(
    _: *const bindings::xattr_handler,
    _: *const bindings::mnt_idmap,
    dentry: *mut bindings::dentry,
    inode: *mut bindings::inode,
    name: *const c_char,
    buffer: *const c_void,
    size: usize,
    _: c_int,
) -> c_int {
    // SAFETY: The VFS passes an inode of this file system with its dentry, a string, and a buffer
    // of this size, which is null to remove the attribute.
    let result = unsafe {
        let node = Node::from_inode(inode);
        node.provider().status().and_then(|()| {
            let value = if buffer.is_null() {
                &[]
            } else {
                core::slice::from_raw_parts(buffer.cast::<u8>(), size)
            };
            match CStr::from_char_ptr(name).to_bytes() {
                b"ctrl" => make_special(node, dentry, value),
                _ if node.kind() == ObjectType::CTRL => Err(EOPNOTSUPP),
                name => Target { node, dentry }.set(name, value),
            }
        })
    };
    crate::store::to_errno(result)
}

const fn handler(prefix: &'static CStr) -> Operations<bindings::xattr_handler> {
    Operations::new(bindings::xattr_handler {
        prefix: as_char_ptr_in_const_context(prefix),
        get: Some(get),
        set: Some(set),
        // SAFETY: Zero is valid for all of the members.
        ..unsafe { core::mem::zeroed() }
    })
}

static HANDLER: Operations<bindings::xattr_handler> = handler(c"casfs.");

/// The same attributes for whoever can only use those of users.
static USER_HANDLER: Operations<bindings::xattr_handler> = handler(c"user.casfs_");

pub(crate) static HANDLERS: Operations<[*const bindings::xattr_handler; 3]> =
    Operations::new([HANDLER.as_ptr(), USER_HANDLER.as_ptr(), core::ptr::null()]);
