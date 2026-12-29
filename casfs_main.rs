// SPDX-License-Identifier: GPL-2.0

//! The parts of CASFS that are written in Rust.

mod cache;
mod deeptree;
mod dir;
mod dir_ioctl;
mod ffi;
mod file;
mod git;
mod git_dir;
mod hash;
mod index;
mod inode;
mod node;
mod object;
mod provider;
mod remote;
mod signal;
mod socket;
mod store;
mod stream;
mod tree;
mod vfs;
mod xattr;

/// What comes before the messages of this crate.
const __LOG_PREFIX: &[u8] = b"casfs\0";
