// SPDX-License-Identifier: GPL-2.0
/*
 * Functions that let the Rust code use inline functions and struct members of
 * the C code. They go away as the C code does.
 */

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

/* node.rs has the same struct, and checks that this is so. */
void casfs_helper_node_layout(size_t *out)
{
	*out++ = sizeof(struct cas_node);
	*out++ = offsetof(struct cas_node, type);
	*out++ = offsetof(struct cas_node, lock);
	*out++ = offsetof(struct cas_node, hash);
	*out++ = offsetof(struct cas_node, is_loaded);
	*out++ = offsetof(struct cas_node, dirtiness);
	*out++ = offsetof(struct cas_node, entries);
	*out++ = offsetof(struct cas_node, dir_list_hash);
	*out++ = offsetof(struct cas_node, backing);
	*out++ = offsetof(struct cas_node, ari);
	*out++ = offsetof(struct cas_node, link_i);
}

int casfs_helper_check(struct cas_fs *fs)
{
	return cas_fs_check(fs);
}

bool casfs_helper_ready(struct cas_fs *fs)
{
	return fs->ready;
}

/* Tells lockdep the locks of directories from those of files. */
static struct lock_class_key cas_dir_lock_key;

void casfs_helper_init_locks(struct cas_node *node, bool is_dir)
{
	spin_lock_init(&node->hash_lock);
	mutex_init(&node->lock);
	if (is_dir)
		lockdep_set_class(&node->lock, &cas_dir_lock_key);
}

void casfs_helper_lock_second(struct cas_node *node)
{
	mutex_lock_nested(&node->lock, SINGLE_DEPTH_NESTING);
}

const unsigned int casfs_helper_lookup_rcu = LOOKUP_RCU;

void casfs_helper_touch(struct inode *inode)
{
	cas_touch_mtime_ctime(inode);
}
