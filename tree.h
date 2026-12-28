/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2024 Google LLC
 */
#ifndef _CASFS_TREE_H_
#define _CASFS_TREE_H_

#include "fs.h"
#include "node.h"

struct cas_dir_entry {
	char name[NAME_MAX + 1];
	enum cas_object_type type;
	struct cas_hash hash;
	int64_t size;
};

/* Read a tree. */
struct cas_tree *cas_tree_open(struct cas_fs *fs, const struct cas_hash *hash);
void cas_tree_destroy(struct cas_tree *tree);

u64 cas_tree_len(const struct cas_tree *tree);
size_t cas_tree_entry_count(const struct cas_tree *tree);
int cas_tree_next_entry(struct cas_tree *tree, struct cas_dir_entry *e);

/*
 * Store the tree of a locked directory, unless its hash is still old_hash.
 * Returns 1 if a tree was stored, and sets its hash and its size.
 */
int cas_tree_store(struct cas_fs *fs, struct cas_node *dir,
		   const struct cas_hash *old_hash, struct cas_hash *hash,
		   u64 *len);

int cas_tree_store_empty(struct cas_store *store);

#endif /* _CASFS_TREE_H_ */
