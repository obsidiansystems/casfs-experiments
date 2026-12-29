#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# Checks what programs expect of directories and links.
# usage: posix_test.sh CACHE MOUNT ; both are empty directories

cache=$1 mnt=$2 fail=0
hash() { getfattr --absolute-names --only-values -n casfs.hash "$1"; }
names() { getfattr --absolute-names --only-values -n casfs.dir_list_hash "$1"; }
check() {
	local what=$1; shift
	if "$@" > /dev/null 2>&1; then echo "$what : OK"; else echo "$what : FAILED"; fail=1; fi
}
not() { ! "$@"; }
start() { mount -t casfs none "$mnt" -o cache="$cache" -o local; }

start || exit 1
cd "$mnt" || exit 1

mkdir link; echo text > link/a; before=$(hash link) before_names=$(names link)
ln link/a link/b
check "a hard link changes the hash of its directory" [ "$before" != "$(hash link)" ]
check "and that of the names" [ "$before_names" != "$(names link)" ]
check "a file has two links" [ "$(stat -c %h link/a)" = 2 ]
mkdir link2; ln link/a link2/c; both=$(hash link2); echo more >> link/a
check "a change through one link changes the hash of the other" [ "$both" != "$(hash link2)" ]
echo text > link/a

(umask 777; mkdir none)
check "a directory without permissions" [ "$(stat -c %a none)" = 0 ]

echo old > replaced; exec 3< replaced
echo new > other; mv other replaced
check "a replaced file has no links" [ "$(stat -L -c %h /proc/self/fd/3)" = 0 ]
check "but still its content" [ "$(cat <&3)" = old ]
exec 3<&-

echo old > removed; exec 3< removed; rm removed
check "a removed file has no links" [ "$(stat -L -c %h /proc/self/fd/3)" = 0 ]
exec 3<&-

check "names can have 255 bytes" touch "$(printf '%0255d' 0)"
check "but not 256" not touch "$(printf '%0256d' 0)"

head -c 1048576 /dev/zero > large
check "blocks have 512 bytes" [ "$(stat -c %b large)" = 2048 ]

mkdir -p full/sub; echo x > full/sub/file; tree=$(hash full)
mkdir copy; setfattr -n casfs.hash -v "$tree" copy
check "a directory that is not loaded is not empty" not rmdir copy/sub
check "not even for rename()" not mv -T full/sub copy/sub
check "its content is still there" [ "$(cat copy/sub/file)" = x ]
mkdir copy3; setfattr -n casfs.hash -v "$tree" copy3; first=$(names copy3); ls copy3 > /dev/null
check "the hash of the names does not depend on that" [ "$first" = "$(names copy3)" ]
mkdir void; mkdir copy2; setfattr -n casfs.hash -v "$(hash void)" copy2
check "an empty one that is not loaded is" rmdir copy2

mkdir -p a/b/c/d; echo 1 > a/b/c/d/f; one=$(hash a)
echo 2 > a/b/c/d/f; two=$(hash a); echo 1 > a/b/c/d/f
check "a change below changes the hash" [ "$one" != "$two" ]
check "and undoing it does as well" [ "$one" = "$(hash a)" ]
mv a/b/c moved; check "so does moving a directory away" [ "$one" != "$(hash a)" ]
mv moved a/b/c; check "and back" [ "$one" = "$(hash a)" ]
mkfifo a/fifo; check "a pipe does not" [ "$one" = "$(hash a)" ]
rm a/fifo; ln -s target a/s; check "a link does" [ "$one" != "$(hash a)" ]
check "a link has its target" [ "$(readlink a/s)" = target ]
rm a/s; check "removing it restores the hash" [ "$one" = "$(hash a)" ]
check "directories that are not empty stay" not rmdir a/b
check "a file cannot be made twice" not mkdir a/b

top=$(hash .); cd /; umount "$mnt"; start
setfattr -n casfs.hash -v "$top" "$mnt"
check "the content is the same after mounting again" [ "$(cat "$mnt"/a/b/c/d/f)" = 1 ]
check "and so is the link" [ "$(cat "$mnt"/link/b)" = text ]
check "and the hash" [ "$(hash "$mnt")" = "$top" ]
umount "$mnt"
exit $fail
