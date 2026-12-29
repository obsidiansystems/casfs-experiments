// SPDX-License-Identifier: GPL-2.0
/*
 * Functions that let the Rust code use inline functions and struct members of
 * the C code. They go away as the C code does.
 */

#include "dir_rb_tree.h"
#include "fs.h"
#include "node.h"

const struct cas_provider *casfs_helper_provider(struct cas_fs *fs)
{
	return fs->provider;
}

const struct cas_store *casfs_helper_blob_store(struct cas_fs *fs)
{
	return cas_cache_blobs(fs->cache);
}

const struct cas_store *casfs_helper_object_store(struct cas_fs *fs)
{
	return cas_cache_objects(fs->cache);
}

struct cas_rb_node *casfs_helper_first_entry(struct cas_node *dir)
{
	return rb_entry_safe(rb_first(&dir->entries), struct cas_rb_node,
			     rb_node);
}

struct cas_rb_node *casfs_helper_next_entry(struct cas_rb_node *entry)
{
	return rb_entry_safe(rb_next(&entry->rb_node), struct cas_rb_node,
			     rb_node);
}

enum cas_object_type casfs_helper_node_type(const struct cas_node *node)
{
	return node->type;
}

bool casfs_helper_node_is_excluded(const struct cas_node *node)
{
	return node->is_excluded;
}
