/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2023 Google LLC
 */

#ifndef _CACHE_H_
#define _CACHE_H_

#include <linux/fs.h>
#include "hash.h"

/* A directory of files named by their hash. */
struct cas_store;

/*
 * Files that are not complete yet. The one for an inode is emptied if it
 * exists.
 */
struct file *cas_store_create_scratch_file(const struct cas_store *store);
struct file *cas_store_create_scratch_file_inum(const struct cas_store *store,
						unsigned long inum);
void cas_store_remove_scratch(const struct cas_store *store,
			      struct dentry *dentry);

/* If this fails, the scratch file still has to be removed. */
int cas_store_put_file(const struct cas_store *store,
		       const struct cas_hash *hash, struct dentry *dentry);
int cas_store_put_bytes(const struct cas_store *store,
			const struct cas_hash *hash, const void *buf,
			size_t len);
int cas_store_get_path(const struct cas_store *store,
		       const struct cas_hash *hash, struct path *path);

struct cas_cache;

struct cas_cache *cas_cache_create(const char *dir, const char *scratch_name);
void cas_cache_destroy(struct cas_cache *cache);

const struct cas_store *cas_cache_blobs(const struct cas_cache *cache);
const struct cas_store *cas_cache_objects(const struct cas_cache *cache);
const struct path *cas_cache_root(const struct cas_cache *cache);
const char *cas_cache_scratch_name(const struct cas_cache *cache);

#endif /*_CACHE_H_*/
