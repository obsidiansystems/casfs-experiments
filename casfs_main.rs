// SPDX-License-Identifier: GPL-2.0

//! The parts of CASFS that are written in Rust.

mod cache;
mod deeptree;
mod ffi;
mod git;
mod hash;
mod object;
mod provider;
mod remote;
mod socket;
mod store;
mod stream;
mod tree;
mod vfs;

/// What comes before the messages of this crate.
const __LOG_PREFIX: &[u8] = b"casfs\0";
