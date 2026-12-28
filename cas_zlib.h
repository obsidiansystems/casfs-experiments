/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2024 Google LLC
 */

#ifndef _CAS_ZLIB_H
#define _CAS_ZLIB_H

#include <linux/zlib.h>

/*
 * casfs_read_into_zstream reads data from a file into the input buffer of the zstream.
 * If unconsumed data remains in the stream from a prior cycle, it is shifted
 * to the start of 'buf' via memmove before reading more data.
 */
extern int casfs_read_into_zstream(z_stream *stream, void *buf, size_t buf_size,
				   struct file *f, loff_t *f_offset);

/*
 * casfs_inflate_stream inflates a stream as long as progress can be made.
 * Return value is one of ZLIB return codes.
 */
extern int casfs_inflate_stream(z_stream *stream);

#endif
