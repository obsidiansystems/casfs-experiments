// SPDX-License-Identifier: GPL-2.0

// Copyright (C) 2023 Google LLC

//! The parameters of the module, and what else user space can see of it.
//!
//! The `module!` macro can make parameters as well, but does not show them in sysfs, where user
//! space expects these.

use kernel::{
    bindings,
    module_param::KernelParam,
    prelude::*,
    str::{
        parse_int::ParseInt,
        BStr, //
    },
    sync::atomic::{
        Atomic,
        Relaxed, //
    },
    uaccess::UserSliceReader, //
};

const DEFAULT_MAX_MOUNTS: i32 = 10;
const DEFAULT_MAX_RECORDS: i32 = 2 * 4194304;

static MAX_MOUNTS: Atomic<i32> = Atomic::new(DEFAULT_MAX_MOUNTS);
static MAX_RECORDS: Atomic<i32> = Atomic::new(DEFAULT_MAX_RECORDS);

/// The version of the interface to the daemon that this has.
static IMPLEMENTED_VERSION: &CStr = c"1.5.0\n";

/// The lowest version of the interface that the daemon must have.
static REQUIRED_VERSION: &CStr = c"1.5.0\n";

/// Returns how many mounts there can be.
pub(crate) fn max_mounts() -> usize {
    usize::try_from(MAX_MOUNTS.load(Relaxed)).unwrap_or(0)
}

/// Returns how many records the sessions of a mount can have that were not read yet.
pub(crate) fn max_records() -> i32 {
    MAX_RECORDS.load(Relaxed)
}

/// Replaces parameters that make no sense.
pub(crate) fn check() {
    for (name, value, default) in [
        ("casfs_max_mounts", &MAX_MOUNTS, DEFAULT_MAX_MOUNTS),
        ("casfs_max_tap_entries", &MAX_RECORDS, DEFAULT_MAX_RECORDS),
    ] {
        let given = value.load(Relaxed);
        if given <= 0 {
            pr_err!("{name} cannot be {given}, using {default}\n");
            value.store(default, Relaxed);
        }
    }
}

/// Changes [`max_records`] from debugfs.
pub(crate) fn write_max_records(_: &(), reader: &mut UserSliceReader) -> Result {
    let mut buffer = [0; 32];
    let len = reader.len();
    let text = buffer.get_mut(..len).ok_or(EINVAL)?;
    reader.read_slice(text)?;
    let value = i32::from_str(BStr::from_bytes(text.trim_ascii()))?;
    if value <= 0 {
        return Err(EINVAL);
    }
    MAX_RECORDS.store(value, Relaxed);
    Ok(())
}

/// # Safety
///
/// This must only be called for a parameter whose argument is a pointer to a `&'static CStr`.
/// `buffer` must have space for a page.
unsafe extern "C" fn get_text(buffer: *mut c_char, param: *const bindings::kernel_param) -> c_int {
    // SAFETY: The caller promises this. The texts are short.
    unsafe {
        let text = (*(*param).__bindgen_anon_1.arg.cast::<&CStr>()).to_bytes_with_nul();
        core::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast(), text.len());
        text.len() as c_int - 1
    }
}

/// These cannot be changed.
static TEXT_OPERATIONS: bindings::kernel_param_ops = bindings::kernel_param_ops {
    flags: 0,
    set: None,
    get: Some(get_text),
    free: None,
};

const fn to_array<const N: usize>(text: &[u8]) -> [u8; N] {
    let mut array = [0; N];
    let mut i = 0;
    while i < N {
        array[i] = text[i];
        i += 1;
    }
    array
}

/// Adds something that `modinfo` shows.
macro_rules! module_info {
    ($($text:expr),*) => {
        const _: () = {
            const TEXT: &str = concat!($($text,)* "\0");

            #[link_section = ".modinfo"]
            #[used]
            static INFO: [u8; TEXT.len()] = to_array(TEXT.as_bytes());
        };
    };
}

macro_rules! parameter {
    ($name:literal, $kind:literal, $mode:expr, $value:expr, $operations:expr, $about:literal) => {
        module_info!("parmtype=", $name, ":", $kind);
        module_info!("parm=", $name, ":", $about);

        const _: () = {
            #[link_section = "__param"]
            #[used]
            static PARAMETER: KernelParam = KernelParam::new(bindings::kernel_param {
                name: concat!($name, "\0").as_ptr().cast(),
                mod_: (&raw const bindings::__this_module).cast_mut(),
                ops: &raw const $operations,
                perm: $mode,
                level: -1,
                flags: 0,
                __bindgen_anon_1: bindings::kernel_param__bindgen_ty_1 {
                    arg: (&raw const $value).cast_mut().cast(),
                },
            });
        };
    };
}

parameter!(
    "casfs_max_mounts",
    "int",
    0o444,
    MAX_MOUNTS,
    bindings::param_ops_int,
    "Maximum number of mounts at the same time"
);
parameter!(
    "casfs_max_tap_entries",
    "int",
    0o444,
    MAX_RECORDS,
    bindings::param_ops_int,
    "Maximum number of tap records of a mount that were not read yet"
);
parameter!(
    "implemented_interface_version",
    "charp",
    0o444,
    IMPLEMENTED_VERSION,
    TEXT_OPERATIONS,
    "Version of the interface to the daemon that CASFS has"
);
parameter!(
    "required_interface_version",
    "charp",
    0o444,
    REQUIRED_VERSION,
    TEXT_OPERATIONS,
    "Minimum version of the interface that the daemon must have"
);

/// The version of the module, which the Makefile writes to a file that ends with a newline.
const VERSION: &[u8] = include_bytes!("git-version").trim_ascii();
const VERSION_KEY: &[u8] = b"version=";

#[link_section = ".modinfo"]
#[used]
static VERSION_INFO: [u8; VERSION_KEY.len() + VERSION.len() + 1] = {
    let mut info = [0; _];
    let (key, rest) = info.split_at_mut(VERSION_KEY.len());
    key.copy_from_slice(VERSION_KEY);
    rest.split_at_mut(VERSION.len()).0.copy_from_slice(VERSION);
    info
};
