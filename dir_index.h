/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2023 Google LLC
 */

#ifndef _CASFS_DIR_INDEX_H_
#define _CASFS_DIR_INDEX_H_

#include "hash.h"

struct cas_node;

/*
 * The entries of a directory, in the order that Git has them in trees. The
 * caller has to hold the lock of the directory.
 */

/* Returns -ESTALE if there is an entry with this name. */
int cas_dir_index_add(struct cas_node *dir, const char *name, int len,
		      struct cas_node *node);
/* Returns -ESTALE if there is none. */
int cas_dir_index_remove(struct cas_node *dir, const char *name, int len,
			 struct cas_node *node);
void cas_dir_index_free(struct cas_node *dir);
void cas_dir_names_hash(struct cas_node *dir, struct cas_hash *hash);

#endif /* _CASFS_DIR_INDEX_H_ */
