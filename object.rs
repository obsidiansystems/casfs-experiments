// SPDX-License-Identifier: GPL-2.0

//! Types of objects.

use kernel::prelude::*;

/// The type of an inode. User space gets these numbers.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ObjectType(c_uint);

/// The types, with the modes that stand for them in trees.
const MODES: [(ObjectType, u32); 8] = [
    (ObjectType::REG, 0o100644),
    (ObjectType::REG_EXEC, 0o100755),
    (ObjectType::DIR, 0o040000),
    (ObjectType::COMMIT, 0o160000),
    (ObjectType::SYMLINK, 0o120000),
    (ObjectType::FIFO, 0o140000),
    (ObjectType::SOCKET, 0o170000),
    (ObjectType::DEEPTREE, 0o210000),
];

impl ObjectType {
    pub(crate) const REG: Self = Self(0);
    pub(crate) const REG_EXEC: Self = Self(1);
    pub(crate) const DIR: Self = Self(2);
    pub(crate) const COMMIT: Self = Self(3);
    pub(crate) const SYMLINK: Self = Self(4);
    pub(crate) const FIFO: Self = Self(5);
    pub(crate) const SOCKET: Self = Self(6);
    pub(crate) const DEEPTREE: Self = Self(7);
    pub(crate) const GIT_OBJECTS_DIR: Self = Self(8);
    pub(crate) const GIT_OBJECT_DIR: Self = Self(9);
    pub(crate) const CTRL: Self = Self(10);
    /// An inode that is not initialized.
    pub(crate) const UNUSED: Self = Self(c_uint::MAX);

    pub(crate) fn raw(self) -> c_uint {
        self.0
    }

    pub(crate) fn is_file(self) -> bool {
        self == Self::REG || self == Self::REG_EXEC
    }

    pub(crate) fn is_dir(self) -> bool {
        [
            Self::DIR,
            Self::COMMIT,
            Self::GIT_OBJECTS_DIR,
            Self::GIT_OBJECT_DIR,
        ]
        .contains(&self)
    }

    /// Returns what user space calls this.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::REG => "reg",
            Self::REG_EXEC => "reg_exec",
            Self::DIR => "dir",
            Self::COMMIT => "commit",
            Self::SYMLINK => "symlink",
            Self::FIFO => "fifo",
            Self::SOCKET => "socket",
            Self::CTRL => "ctrl",
            _ => "???",
        }
    }

    /// Returns the type that `mode` stands for in a tree or deep tree.
    pub(crate) fn from_mode(mode: u64) -> Result<Self> {
        MODES
            .iter()
            .find(|(_, m)| u64::from(*m) == mode)
            .map(|(kind, _)| *kind)
            .ok_or(EINVAL)
    }

    /// Returns the mode of an entry with this type in a tree that CASFS writes.
    pub(crate) fn tree_mode(self) -> Result<u32> {
        // A commit is a directory by the time that it is written.
        let kind = if self == Self::COMMIT {
            Self::DIR
        } else {
            self
        };

        // There are no deep trees in trees.
        MODES
            .iter()
            .find(|(k, _)| *k == kind && *k != Self::DEEPTREE)
            .map(|(_, mode)| *mode)
            .ok_or(EINVAL)
    }
}
