/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2023 Google LLC
 */

#ifndef _PROVIDER_H_
#define _PROVIDER_H_

#include <linux/fs.h>
#include "cache.h"
#include "hash.h"

struct casfs_sysfs;

/* Gets objects from the cache, or from the daemon if they are not there. */
struct cas_provider;

enum cas_req_obj_type {
	cas_type_blob,
	cas_type_tree,
	cas_type_object,
	cas_type_ari,
};

struct cas_stat_info {
	uint64_t size;
	uint32_t mode;
	enum cas_req_obj_type type;
};

/* Without a socket_path, there is only the cache. */
struct cas_provider *cas_provider_create(const struct cas_cache *cache,
					 struct casfs_sysfs *sysfs,
					 const char *socket_path,
					 int timeout_ms,
					 struct dentry *debugfs);
void cas_provider_destroy(struct cas_provider *provider);

/* The last error of the daemon, or 0. */
int cas_provider_check(const struct cas_provider *provider);

/* Tell the daemon about an object. These do not wait. */
void cas_provider_queue_new_object(const struct cas_provider *provider,
				   const struct cas_hash *hash,
				   enum cas_req_obj_type type);
void cas_provider_queue_notify_use(const struct cas_provider *provider,
				   const struct cas_hash *hash);

int cas_provider_get_blob_path(const struct cas_provider *provider,
			       const struct cas_hash *hash, struct path *path);
/* The buffer has to be freed with kfree(). */
int cas_provider_get_blob_bytes(const struct cas_provider *provider,
				const struct cas_hash *hash, void **read_buf,
				ssize_t *file_size);
int cas_provider_get_blob_size(const struct cas_provider *provider,
			       const struct cas_hash *hash, ssize_t *size);
int cas_provider_path(const struct cas_provider *provider,
		      enum cas_req_obj_type type, const struct cas_hash *hash,
		      struct path *path);
int cas_provider_ari_path(const struct cas_provider *provider, const char *ari,
			  struct path *path);
/* This does not get the object. */
int cas_provider_query_stat(const struct cas_provider *provider,
			    const struct cas_hash *hash,
			    struct cas_stat_info *stat);

#endif /* _PROVIDER_H_ */
