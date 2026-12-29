// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2025 Google LLC

//! Keeping signals from interrupting the current task.

use core::mem::MaybeUninit;
use kernel::{
    bindings,
    prelude::*,
    types::NotThreadSafe, //
};

/// While this exists, no signal interrupts the current task.
pub(crate) struct BlockedSignals {
    before: bindings::sigset_t,
    /// This has to be dropped by the same task.
    _task: NotThreadSafe,
}

impl BlockedSignals {
    pub(crate) fn new() -> Self {
        let mut all = bindings::sigset_t {
            sig: [c_ulong::MAX; _],
        };
        let mut before = MaybeUninit::uninit();
        // SAFETY: Both sets are valid. This only fails for another first argument, so it writes
        // the second one.
        let before = unsafe {
            bindings::sigprocmask(bindings::SIG_BLOCK as c_int, &mut all, before.as_mut_ptr());
            before.assume_init()
        };
        Self {
            before,
            _task: NotThreadSafe,
        }
    }
}

impl Drop for BlockedSignals {
    fn drop(&mut self) {
        // SAFETY: The set is valid, and the result may be null.
        unsafe {
            bindings::sigprocmask(
                bindings::SIG_SETMASK as c_int,
                &mut self.before,
                core::ptr::null_mut(),
            );
        }
    }
}
