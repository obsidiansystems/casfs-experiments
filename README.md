CASFS - Content-Addressable Storage File-System
===

CASFS is a Linux file system in which files and directories are identified by
the hash of their content, using the Git object model (SHA-1). Everything is
loaded lazily: a directory or file is materialized from its hash only when it
is accessed, and missing objects are fetched on demand from a user-space cache
daemon over a Unix domain socket. CASFS also provides "tapping", which records
the file-system activity of a process group, for precise build dependency
tracking.

CASFS is the file-system layer of [ABFS (Another Build File Service)](https://github.com/google/abfs).

## Compatibility

The kernel module in this branch is written in Rust,
and only works with the kernel in the `casfs` branch of <https://github.com/Ericson2314/linux>,
which has the Rust interfaces that it needs.
The kernel has to be built with `CONFIG_RUST`, `CONFIG_ZLIB_DEFLATE=y`, and `CONFIG_CRYPTO_LIB_SHA1=y`,
and the module with the same compiler (`make LLVM=1`).

## Use with ABFS

Most people should see the [ABFS documentation](https://github.com/google/abfs) for using CASFS within the context of ABFS instead of this documentation directly.

## Building

Building the module requires the headers for the running kernel
(`/lib/modules/$(uname -r)/build`). The Go code requires a recent Go
toolchain (see `api/go.mod`).

```shell
make ko        # build casfs.ko for the running kernel
make api       # build the api/cmd/casfsapi CLI
make apitests  # build the api/tests test binary
```

`make` with no target builds all of the above and installs the git hooks
from `hooks/`.

The module version comes from `git describe`, or from the `VERSION` file
when no release tag is available.

## Quick start

```shell
make ko
sudo insmod casfs.ko

CACHE_DIR=~/.cache/cas
MNT_DIR=/mnt
mkdir -p $CACHE_DIR
sudo mount -t casfs none $MNT_DIR -o cache=$CACHE_DIR -o local
```

### Tests

After compiling and inserting the kernel module, run `tests/run_tests.sh` to
confirm basic functionality is available. The tests mount CASFS and use
`sudo`, so run them on a test machine.

`tests/programs` has programs that stress CASFS or print what it does,
which shows whether two versions behave the same.
Build them with `cargo build --release` in that directory.
Each one says at the top of its source how to use it.

### Control Interface
The CASFS contains a control interface allowing users to interface with the file system.  In order
to use the control interface the user needs to identify a directory to attach the control interface.
This is done via the `casfs.ctrl` attribute of the directory, the value used defines the directory
to create under the input directory and the control interface tree will be populated.

```shell
setfattr -n casfs.ctrl /mnt/casfs/chroot -v ctrl:.ctrl

tree /mnt/casfs/chroot/.ctrl/
/mnt/casfs/chroot/.ctrl/
└── tap

```

#### Tap
A process can record how its process group uses files.
To start, it makes a temporary file in the `tap` directory.
Reading that returns a record for each use of a file, and waits if there is none yet.
The format of the records is in [`api/tapping`](api/tapping).

```c
setpgid(0, 0);
fd = open(".ctrl/tap", O_TMPFILE | O_RDWR, 0600);

/* Run programs, and read from fd at the same time. */

/* When they are done, reading returns 0 after the last record. */
ioctl(fd, _IO('C', 1));
```

If a record could not be kept, reading fails with `ENOSPC`,
because what follows would not be complete.
There can be `casfs_max_tap_entries` records in a mount that were not read yet.

For a complete example, see the `casfsapi tap` command in
[`api/cmd/tap`](api/cmd/tap) and the Go implementation in
[`api/xattr/tap.go`](api/xattr/tap.go).

## Documentation

* [docs/cache.md](docs/cache.md): local cache and scratch storage.
* [docs/file.md](docs/file.md): file and blob operations.
* [docs/provider.md](docs/provider.md): the kernel/user-space provider protocol.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). New files must carry the license
header that matches their location (see [License](#license) below). The Rust code
has to be formatted by `rustfmt` with the `.rustfmt.toml` of the kernel, and
have no warnings with `make CLIPPY=1`. The programs in
`tests/programs` are formatted by `cargo fmt`,
and should have no warnings with `cargo clippy`.
Go code must be `gofmt`-clean and pass `go vet`.

## License

This repository contains code under two licenses.

* The Linux kernel module and everything else outside `api/` (the Rust
  sources, `Kconfig`, `Makefile`, build scripts and tests) are
  licensed under the GNU General Public License, version 2 only (SPDX
  `GPL-2.0`); see [LICENSE](LICENSE).
* `ctrl.rs` is adapted from the Linux kernel's `fs/ramfs/inode.c`
  (Copyright (C) 2000 Linus Torvalds, 2000 Transmeta Corp.) and keeps its
  upstream notice.
* The Go user-space API and CLI under [`api/`](api/) are licensed under the
  Apache License, Version 2.0; see [api/LICENSE](api/LICENSE).

Code under `third_party/` comes from other projects; see the `LICENSE`
and `METADATA` files in each of its directories. The
`SPDX-License-Identifier` or license header in each file is authoritative.

## Security

Eligibility for the [Google Open Source Software Vulnerability Rewards
Program](https://bughunters.google.com/open-source-security) is determined by
the [Google Open Source Software Vulnerability Reward Program
Rules](https://bughunters.google.com/about/rules/open-source/google-open-source-software-vulnerability-reward-program-rules).
