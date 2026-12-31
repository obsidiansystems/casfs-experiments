# Files

The content of a file is in another file, in the [cache](cache.md).
`file.rs` passes on reading, writing, and mapping it to that one, similar to overlayfs.
There is only one copy of the content in memory, even if several mounts use it.

## Where the content is

| State | The file in the cache |
| --- | --- |
| Not loaded | None yet. The inode only has a hash or an identifier. |
| Clean | The one in the store, which others can use as well |
| Dirty | One in the scratch directory, which only this inode uses |

* The first use of the content loads it.
  If it is not in the cache, the [daemon](provider.md) has to get it.
* The first change copies it to the scratch directory.
  `O_TRUNC` starts with an empty file instead.
* Asking for the hash of a dirty file, or of a directory above it, hashes the content and moves it to the store.
  Closing the file does not.

An open file has a reference to the file in the cache that it used last.
Each inode has a number that changes when it gets another one,
and an open file whose number is different opens the new one before it goes on.

## Hashes of directories

Each directory counts the changes in it and below since its hash was computed.
A change adds one to the directory that it is in and all of those above.
The hash is valid if the number is 0.

`dir::snapshot()` hashes the directories that are not, starting with the lowest ones.
Changes can go on in the meantime.
It subtracts the number from before it hashed a directory,
so that what changed later is hashed in the next pass.

Two things make this work, and `tests/programs/src/bin/dir_stress.rs` tests them:

* Only the task that has the lock of a directory reads the number that it subtracts.
* Renaming a directory moves its dentry before it marks the new parent.
  A change below it at the same time then either marks the new parent, or is there when that is hashed.

## Locks

They have to be taken in this order:

1. the inode lock of a directory
2. the lock of its node
3. the inode lock of a file
4. the lock of its node
5. the locks of the file system that the cache is on

The locks of two directories are taken in the order of their addresses.

The lock of a node is not held while data is read or written.
