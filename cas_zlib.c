// SPDX-License-Identifier: GPL-2.0
/*
 * Copyright (C) 2024 Google LLC
 */

#include <linux/fs.h>

#include "cas_zlib.h"

static inline int zlib_to_posix_err(int zlib_rc)
{
	switch (zlib_rc) {
	case Z_OK:
	case Z_STREAM_END:
		return 0;
	case Z_MEM_ERROR:
		return -ENOMEM;
	case Z_DATA_ERROR:
		return -EILSEQ; /* Standard POSIX error for bad/corrupted byte sequence */
	case Z_STREAM_ERROR:
		return -EINVAL; /* Invalid stream parameter or state */
	case Z_BUF_ERROR:
		return -EIO; /* Progress blocked, map to I/O error */
	default:
		return -EIO;
	}
}

int casfs_read_into_zstream(z_stream *stream, void *buf, size_t buf_size,
			    struct file *f, loff_t *f_offset)
{
	size_t remaining;
	ssize_t n;

	if (unlikely(!buf || buf_size == 0))
		return -EINVAL;

	/*
	 * If unconsumed data remains from a previous invocation,
	 * shift it back to the beginning of the buffer.
	 */
	if (stream->avail_in > 0) {
		if (stream->next_in != buf)
			memmove(buf, stream->next_in, stream->avail_in);
	}
	stream->next_in = buf;

	/* Buffer is already full of unconsumed data */
	if (stream->avail_in >= buf_size)
		return 0;

	remaining = buf_size - stream->avail_in;

	while (remaining > 0) {
		n = kernel_read(f, (void *)buf + stream->avail_in, remaining,
				f_offset);
		if (n <= 0) {
			if (n < 0)
				return n;
			break;
		}
		stream->avail_in += n;
		remaining -= n;
	}

	return 0;
}

int casfs_inflate_stream(z_stream *stream)
{
	int rc = 0;

	for (;;) {
		rc = zlib_inflate(stream, Z_NO_FLUSH);
		if (rc == Z_STREAM_END) {
			/*
			 * Ignore what follows. Callers go on for as long as
			 * there is input, and nothing would consume this.
			 */
			stream->avail_in = 0;
			break;
		}

		if (unlikely(rc != Z_OK))
			break;

		if (stream->avail_in == 0)
			break;

		if (stream->avail_out == 0)
			break;
	}

	return zlib_to_posix_err(rc);
}
