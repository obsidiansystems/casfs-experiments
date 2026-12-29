# CASFS Provider Subsystem & Socket Lifecycle Architecture
The cas_provider subsystem manages bidirectional communication between the CASFS in-kernel filesystem module and the user-space cache daemon (e.g., abfs / casfs-daemon) over a local Unix domain stream socket (AF_UNIX, SOCK_STREAM).
It fetches remote blobs, directory trees, ARI references, and metadata on demand,
while streaming object creation and access notifications asynchronously.

## Threads

Each mount has two threads (`remote.rs`):

* `casfs_provider` connects to the daemon, connects again when the connection is lost,
  and gives each answer to the task that waits for it.
* `casfs_report` sends what nobody waits for: which objects are new, which are in use,
  and every five seconds a question about the status of the daemon.
  When there is no connection, it keeps these until there is one.
  When unmounting, it sends what is left if that is possible right away.

A task that needs an object sends the request itself, and waits for the answer.

## Requests

Each request has a number, and the answer has the same one.
A request ends in one of these ways:

* The daemon answers.
* The time is up (`fetch-timeout`, 120 seconds by default),
  and the task gets `ETIMEDOUT`.
* The task gets a signal.
* The connection is lost, and the task gets `EIO`.

An answer that comes later is ignored.
After the connection is lost,
new requests fail with `ENETDOWN` right away, until it is back.

## The Socket

The socket has a reference count,
and `casfs_provider` has its own reference while it waits for data.
So any thread can end the connection, by shutting down the socket,
and nobody has to know who releases it.

The path of the socket is only used when mounting, to find the directory that it is in.
After that, it is looked up in this directory.
So the path can be longer than the 107 bytes that the address of a socket has space for,
and it does not matter that threads of the kernel do not have the same root directory.

## Wire Framing Conventions
* All frames exchanged across the domain socket must strictly adhere to little-endian alignment:

* Message Type: 1 byte (enum message_type).

* Request ID: 4 bytes, serialized using put_unaligned_le32() / get_unaligned_le32().

* Payload Hashes: 20 bytes binary hash (CASFS_HASH_LEN),
  copied via memcpy to prevent unaligned access faults across CPU architectures.
