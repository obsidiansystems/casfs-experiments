# The cache

The cache is a directory that several mounts can share.
`cache.rs` and `store.rs` manage it, and `vfs.rs` has what they need to change files in it.

| Directory | Content | Format |
| --- | --- | --- |
| `blobs` | The content of files, named by their Git hash | As it is |
| `objects` | Trees and commits, named by their Git hash | Compressed, as Git stores them |
| `aris` | Files that were requested by an identifier, named by the hash of that | As it is |
| `scratch` | What is not finished | |

## Stores

The first three are stores.
Each has 4096 directories, one for each value of the first three digits of a hash,
and the names of the files are the other digits.
For `4b825dc642cb6eb9a060e54bf8d69288fbee4904`, that is `objects/4b8/25dc642cb6eb9a060e54bf8d69288fbee4904`.

Next to each tree is a file with the same name and `.tree` at the end.
It has the sizes of the entries, which Git does not record,
as 64-bit numbers in the order of the tree.
It is stored before the tree, so that there is never a tree without one.

Nothing in a store ever changes.
A file is written in the scratch directory first, then made read-only, and then moved into the store.
If another mount was faster, its file stays, because it has the same content.

## Scratch directory

Each mount has a directory of its own in `scratch`.
Its name is `mnt_` and the number of the mount, or what the `scratch` option says.

* `0` to `255` have the content of files that were changed.
  The name is the number of the inode, and the directory is that number modulo 256,
  so that threads which change different files rarely wait for the same directory.
* `tmp_1` and so on are for everything else, such as new trees.

They are removed when the file system is unmounted.
What a crash leaves there is emptied when a file with the same name is needed.
