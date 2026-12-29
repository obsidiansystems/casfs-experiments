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

/* Without a socket_path, there is only the cache. */
struct cas_provider *cas_provider_create(const struct cas_cache *cache,
					 struct casfs_sysfs *sysfs,
					 const char *socket_path,
					 int timeout_ms,
					 struct dentry *debugfs);
void cas_provider_destroy(struct cas_provider *provider);

/* The last error of the daemon, or 0. */
int cas_provider_check(const struct cas_provider *provider);

#endif /* _PROVIDER_H_ */
