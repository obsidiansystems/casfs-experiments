#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# Shows what mounting does with options, and what is in sysfs, debugfs, and
# /proc/mounts, for comparing versions.
#
# usage: mount_test.sh DIRECTORY
#
# The directory must be empty, and in a file system that a cache can be on.

cd "$1" || exit 2
exec 2>&1
mkdir cache mnt more 'odd, dir'

try() { # OPTIONS
  if out=$(mount -t casfs none mnt -o "$1" 2>&1); then
    echo "-o $1: $(grep ' casfs ' /proc/mounts | cut -d' ' -f4)"
    umount mnt
  else
    echo "-o $1: failed: $(echo "$out" | grep -v dmesg | tail -1 | sed 's/.*mnt: //')"
  fi
}

echo "== options"
c="cache=$PWD/cache"
try "$c,local"
try "local"
try "$c,local,ro"
try "$c,local,scratch=mine"
try "$c,local,scratch="
try "$c,local,fetch-timeout=5"
try "$c,local,fetch-timeout=x"
try "$c,local,fetch-timeout"
try "$c,local=1"
try "$c,$c,local"
try "$c,local,unknown"
try "$c,local,socket=/nowhere/s"
try "$c"
try "$c,socket=/nowhere/s"
try "cache=/nowhere,local"
try "cache=/proc,local"
try "cache"
try "cache=$PWD/odd\\\\\\, dir,local"

echo "== a mount"
mount -t casfs none mnt -o "$c,local" || exit 1
stat -f -c 'type %t, names up to %l, blocks of %s' mnt
stat -c '%A %h %U %s' mnt
touch mnt/a mnt/b
[ "$(stat -f -c %d mnt)" -gt 0 ] && echo "there are inodes left"
ls /sys/fs/casfs
ls /sys/fs/casfs/*
cat /sys/fs/casfs/*/upstream_status
ls /sys/kernel/debug | grep casfs
find /sys/kernel/debug/casfs* -type f | sort
grep -h . /sys/kernel/debug/casfs_*/tap/*
echo > /sys/kernel/debug/casfs_0/tap/queue_depth_histogram; echo "reset: $?"
umount mnt; echo "umount: $?"
ls /sys/fs/casfs | wc -l
ls /sys/kernel/debug | grep -c casfs_
ls cache/scratch 2>/dev/null | wc -l

echo "== parameters"
for p in /sys/module/casfs/parameters/*; do
  echo "$(basename $p) $(stat -c %a $p): $(cat $p)"
done
[ -r /sys/module/casfs/version ] && echo "there is a version"

echo "== many mounts"
for i in $(seq 12); do
  mkdir -p more/$i
  mount -t casfs none more/$i -o "$c,local" 2> /dev/null && echo "$i works"
done
grep ' casfs ' /proc/mounts | cut -d' ' -f4 | sed 's/.*instance=\([0-9]*\).*scratch=\([^,]*\).*/\1 \2/'
umount more/3 more/5
mount -t casfs none more/5 -o "$c,local"
grep ' casfs ' /proc/mounts | grep more/5 | cut -d' ' -f4 | grep -o 'instance=[0-9]*'
umount more/*  2> /dev/null

echo "== mounting while others look"
(while [ ! -e stop ]; do cat /sys/fs/casfs/*/upstream_status /sys/kernel/debug/casfs_*/tap/* /proc/mounts; done > /dev/null 2>&1) &
for i in $(seq 200); do
  mount -t casfs none mnt -o "$c,local" && echo x > mnt/f && umount mnt || { echo FAILED; break; }
done
touch stop; wait
echo "mounted $i times"
