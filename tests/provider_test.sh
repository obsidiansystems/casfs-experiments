#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# Tests getting objects from a daemon, with api/tests/fakeserver in its place.
# FAKESERVER can be set to where that was built.

FAKESERVER=${FAKESERVER:-$(dirname "$0")/../api/tests/fakeserver/fakeserver}
T=$(mktemp -d /tmp/casfs_provider.XXXXXXXXXX)
FROM=$T/from CACHE=$T/cache MNT=$T/mnt LOG=$T/log
failed=0

check()
{
  local name=$1
  shift
  if "$@"; then
    echo "$name   : OK"
  else
    echo "$name   : FAILED"
    failed=1
  fi
}

behave() { echo "$*" > "$T/behavior"; }
hash_of() { getfattr --absolute-names --only-values -n casfs.hash "$1"; }
set_hash() { setfattr -n casfs.hash -v "$2" "$1"; }
status() { cat /sys/fs/casfs/*/upstream_status; }
requests() { grep -c "^$1 $2" "$LOG"; }

start()
{
  "$FAKESERVER" -socket "$CACHE/socket" -cache "$CACHE" -from "$FROM" \
    -behavior "$T/behavior" -log "$LOG" &
  server=$!
  for _ in $(seq 50); do [ -S "$CACHE/socket" ] && return; sleep 0.1; done
}
stop() { kill $server; wait $server 2> /dev/null; rm -f "$CACHE/socket"; }

# wait_for SECONDS COMMAND...
wait_for()
{
  local n=$(($1 * 10))
  shift
  while [ $n -gt 0 ]; do "$@" && return 0; sleep 0.1; n=$((n - 1)); done
  return 1
}

# Reads a file that has to be fetched, and expects an error.
fails_with()
{
  local out
  out=$(cat "$2" 2>&1) && return 1
  [[ $out == *"$1"* ]]
}

connected() { [[ $(status) == connected* ]]; }
disconnected() { [[ $(status) == disconnected* ]]; }

mkdir -p "$FROM" "$CACHE" "$MNT" "$T/tree"
behave ok

# What the server has
mount -t casfs none "$MNT" -o cache="$FROM" -o local || exit 1
mkdir -p "$MNT/d/sub"
for i in $(seq 60); do echo "content $i" > "$MNT/d/f$i"; done
head -c 3000000 /dev/urandom > "$T/big"
cp "$T/big" "$MNT/d/big"
echo deep > "$MNT/d/sub/deep"
ln -s f1 "$MNT/d/link"
tree=$(hash_of "$MNT/d")
f1=$(hash_of "$MNT/d/f1")
umount "$MNT"
ari=ari://test/file
ari_hash=$(printf %s "$ari" | sha1sum | cut -d' ' -f1)
echo "by name" > "$FROM/aris/${ari_hash:0:3}/${ari_hash:3}"

check "no server is an error" eval '! mount -t casfs none "$MNT" -o cache="$CACHE" 2> /dev/null'
start
mount -t casfs none "$MNT" -o cache="$CACHE" -o fetch-timeout=2000 || exit 1
check "connected" connected

mkdir "$MNT/d"
set_hash "$MNT/d" "$tree"
check "list a tree" [ "$(ls "$MNT/d" | wc -l)" = 63 ]
check "only the tree was fetched" [ "$(grep -c '^0[135b]' "$LOG")" = 1 ]
check "read a file" [ "$(cat "$MNT/d/f1")" = "content 1" ]
check "it was fetched once" [ "$(requests 01 "$f1")" = 1 ]
cat "$MNT/d/f1" > /dev/null
check "and is cached" [ "$(requests 01 "$f1")" = 1 ]
check "read a large file" cmp "$MNT/d/big" "$T/big"
check "read in a subdirectory" [ "$(cat "$MNT/d/sub/deep")" = deep ]
check "read a link" [ "$(readlink "$MNT/d/link")" = f1 ]
check "the use is reported" wait_for 3 eval '[ $(requests 0e) -gt 0 ]'

# New objects
echo new > "$MNT/new"
new=$(hash_of "$MNT/new")
check "a new file is reported" wait_for 3 eval '[ $(requests 07 $new) = 1 ]'
mkdir "$MNT/newdir"
echo x > "$MNT/newdir/x"
newdir=$(hash_of "$MNT/newdir")
check "a new directory is reported" wait_for 3 eval '[ $(requests 09 $newdir) = 1 ]'

# Names instead of hashes
touch "$MNT/ari"
setfattr -n casfs.ari_size -v "$ari:8" "$MNT/ari"
check "read by name" [ "$(cat "$MNT/ari")" = "by name" ]
touch "$MNT/ari2"
setfattr -n casfs.ari_size -v "$ari/missing:8" "$MNT/ari2"
check "missing name" fails_with "No such file" "$MNT/ari2"

# Errors
behave notfound; check "not found" fails_with "No such file" "$MNT/d/f2"
behave fail; check "failure" fails_with "Input/output error" "$MNT/d/f2"
behave hang; check "timeout" fails_with "timed out" "$MNT/d/f2"
behave ok; check "works after errors" [ "$(cat "$MNT/d/f2")" = "content 2" ]
behave split; check "split response" [ "$(cat "$MNT/d/f3")" = "content 3" ]
behave stray; check "stray response" [ "$(cat "$MNT/d/f4")" = "content 4" ]

# A signal ends the wait, and the late response does no harm.
behave slow
timeout -s INT 0.2 cat "$MNT/d/f5" > /dev/null 2>&1
check "interrupted" [ $? = 124 ]
sleep 0.6
behave ok
check "works after a late response" [ "$(cat "$MNT/d/f5")" = "content 5" ]

# Many at the same time
behave slow
for i in $(seq 10 50); do cat "$MNT/d/f$i" > "$T/out$i" & pids="$pids $!"; done
wait $pids
bad=0
for i in $(seq 10 50); do [ "$(cat "$T/out$i")" = "content $i" ] || bad=1; done
check "many at once" [ $bad = 0 ]
behave ok

# Losing the connection
behave close
check "connection closed" fails_with "error" "$MNT/d/f6"
behave ok
check "connects again" wait_for 5 connected
check "works again" [ "$(cat "$MNT/d/f6")" = "content 6" ]
behave garbage
check "garbage" fails_with "error" "$MNT/d/f7"
behave ok
check "works after garbage" wait_for 5 eval '[ "$(cat "$MNT/d/f7" 2> /dev/null)" = "content 7" ]'
stop
check "server gone" wait_for 5 disconnected
check "cached files still work" [ "$(cat "$MNT/d/f1")" = "content 1" ]
check "others fail" fails_with "Network is down" "$MNT/d/f8"
start
check "server back" wait_for 5 connected
check "works with it" [ "$(cat "$MNT/d/f8")" = "content 8" ]

# The server can report a problem.
behave status 126
check "reported status" wait_for 8 eval '[[ $(status) == *-126* ]]'
check "it is what reading fails with" fails_with "Required key not available" "$MNT/d/f9"
behave ok
check "status is fine again" wait_for 8 connected
check "and so is reading" [ "$(cat "$MNT/d/f9")" = "content 9" ]

stats=$(cat /sys/kernel/debug/casfs_*/provider/message_stats 2> /dev/null)
check "statistics" eval '[[ $stats == *"fetch_blob "*"fetch_timeouts         : 1"* ]]'

# Unmounting does not wait for a server that does not answer.
behave hang
before=$SECONDS
umount "$MNT"
check "unmount" [ $((SECONDS - before)) -lt 8 ]
stop
rm -rf "$T"
exit $failed
