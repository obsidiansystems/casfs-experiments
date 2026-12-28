// SPDX-License-Identifier: GPL-2.0
/*
 * Functions that let the Rust code use inline functions and struct members of
 * the C code. They go away as the C code does.
 */

#include "dir_rb_tree.h"
#include "fs.h"
#include "node.h"

struct cas_provider *casfs_helper_provider(struct cas_fs *fs)
{
	return &fs->provider;
}

struct cas_store *casfs_helper_object_store(struct cas_fs *fs)
{
	return cas_fs_object_store(fs);
}

struct file *casfs_helper_create_scratch_file(struct cas_store *store)
{
	return cas_store_create_scratch_file(store);
}

void casfs_helper_remove_scratch(struct cas_store *store, struct dentry *dentry)
{
	cas_store_remove_scratch(store, dentry);
}

struct dentry *casfs_helper_get_file_dentry(struct file *file)
{
	return dget(file_dentry(file));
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
