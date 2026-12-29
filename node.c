// SPDX-License-Identifier: GPL-2.0
/*
 * Copyright (C) 2023 Google LLC
 */

#include <uapi/linux/stat.h>
#include <linux/namei.h>
#include "node.h"
#include "fs.h"
#include "cas_tap.h"
#include "cas_ctrl.h"
#include "ctrl/git/inode.h"

int cas_load_symlink(struct inode *inode)
{
	int err;
	struct cas_fs *fs = SB_TO_FS(inode->i_sb);
	struct cas_node *node = INODE_TO_CAS(inode);
	ssize_t size;
	char *buf, *link;

	err = cas_provider_get_blob_bytes(fs->provider, &node->hash,
					  (void **)&buf, &size);
	if (unlikely(err))
		return err;

	link = kstrndup(buf, size, GFP_KERNEL);
	kfree(buf);
	if (unlikely(!link))
		return -ENOMEM;

	node->is_loaded = true;
	node->link_i = link;
	i_size_write(inode, strlen(node->link_i));

	return 0;
}
static const char *cas_get_link(struct dentry *dentry, struct inode *inode,
				struct delayed_call *done)
{
	int err;
	struct cas_node *node = INODE_TO_CAS(inode);

	pr_debug("%s(%llu,%20phN)\n", __func__,
		 (unsigned long long)inode->i_ino, &node->hash);

	/* Reject the rcu-walk, it will fallback to ref-walk.
	 * Need to do this for all cases (even when link is known)
	 * to get a valid dentry for tapping
	 */
	if (!dentry)
		return ERR_PTR(-ECHILD);

	cas_lock_node(inode);
	if (node->link_i) {
		cas_tap_symlink_read(dentry);
		cas_unlock_node(inode);
		return node->link_i;
	}

	err = cas_load_symlink(inode);
	cas_tap_symlink_read(dentry);
	cas_unlock_node(inode);

	return err ? ERR_PTR(err) : node->link_i;
}

/* Snapshot the input node and get the representative hash*/

int cas_snapshot_node(struct cas_node *node, struct cas_hash *hash,
		      uint64_t *size)
{
	int ret = 0;

	if (node->is_loaded) {
		switch (node->type) {
		case CAS_TYPE_REG:
		case CAS_TYPE_REG_EXEC:
			ret = cas_file_snapshot(node);
			break;
		default:
			break;
		}
	}

	if (ret == 0)
		cas_get_node_hash(node, hash, size);

	return ret;
}

int cas_getattr(const struct mnt_idmap *mnt_userns, const struct path *path,
		struct kstat *stat, u32 request_mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);

	pr_debug("%s %llu\n", __func__, (unsigned long long)inode->i_ino);

	stat->dev = inode->i_sb->s_dev;
	stat->rdev = inode->i_rdev;
	stat->ino = inode->i_ino;
	stat->mode = inode->i_mode;
	stat->uid = inode->i_uid;
	stat->gid = inode->i_gid;
	stat->nlink = inode->i_nlink;
	stat->atime = inode_get_atime(inode);
	stat->mtime = inode_get_mtime(inode);
	stat->ctime = inode_get_ctime(inode);
	cas_lock_node(inode);
	stat->size = i_size_read(inode);
	cas_tap_getattr(path->dentry);
	cas_unlock_node(inode);
	stat->blksize = path->dentry->d_sb->s_blocksize;
	stat->blocks = (stat->size + stat->blksize - 1) / stat->blksize;

	return 0;
}

static const struct inode_operations cas_symlink_inode_operations = {
	.get_link = cas_get_link,
	.getattr = cas_getattr,
};

static inline struct timespec64 cas_get_time(struct cas_node *node)
{
	struct cas_fs *fs = SB_TO_FS(CAS_TO_INODE(node)->i_sb);

	return fs->mount_time;
}

struct inode *cas_new_inode_locked(struct super_block *sb)
{
	struct inode *inode;
	struct cas_fs *fs = SB_TO_FS(sb);
	struct timespec64 ts;

	inode = iget_locked(sb, get_next_casfs_ino(fs));
	if (unlikely(!inode))
		return NULL;

	pr_debug("got an inode with %llu\n", (unsigned long long)inode->i_ino);
	WARN_ON(!(inode_state_read_once(inode) & I_NEW));

	ts = inode_set_ctime_current(inode);
	inode_set_mtime_to_ts(inode, ts);
	inode_set_atime_to_ts(inode, ts);
	inode->i_uid = d_inode(cas_cache_root(fs->cache)->dentry)->i_uid;
	inode->i_gid = d_inode(cas_cache_root(fs->cache)->dentry)->i_gid;
	inode->i_link = NULL;

	return inode;
}

/* Tells lockdep the locks of directories from those of files. */
static struct lock_class_key cas_dir_lock_key;

struct inode *cas_new_node(struct super_block *sb, enum cas_object_type type,
			   const struct cas_hash *hash, uint64_t size,
			   umode_t mode)
{
	struct cas_node *node;
	struct inode *inode;

	/* Only support cas-type nodes */
	if (type == CAS_TYPE_CTRL)
		return ERR_PTR(-EINVAL);

	inode = cas_new_inode_locked(sb);
	if (!inode)
		return ERR_PTR(-ENOMEM);

	node = INODE_TO_CAS(inode);
	node->is_loaded = false;
	node->debug = false;
	node->type = type;
	node->is_excluded = false;
	spin_lock_init(&node->hash_lock);
	mutex_init(&node->lock);
	if (cas_type_is_dir(type))
		lockdep_set_class(&node->lock, &cas_dir_lock_key);
	cas_set_node_hash(node, hash, size);
	cas_set_node_commit_hash(node, &cas_zero_hash);
	node->entries = RB_ROOT;
	set_nlink(inode, 1);
	atomic_set(&node->dirtiness, 0);

	switch (type) {
	case CAS_TYPE_DIR:
		inode->i_op = &cas_dir_inode_operations;
		inode->i_fop = &cas_dir_operations;
		inode->i_mode = (mode == 0) ? (S_IFDIR | 0755) :
					      (S_IFDIR | mode);
		node->valid_dir_list_hash = false;
		node->backend_type = cas_type_tree;
		break;
	case CAS_TYPE_REG_EXEC:
	case CAS_TYPE_REG:
		inode->i_op = &cas_file_inode_operations;
		inode->i_fop = &cas_file_operations;
		inode->i_mode = (mode == 0) ?
					(S_IFREG |
					 (type == CAS_TYPE_REG ? 0644 : 0755)) :
					(S_IFREG | mode);
		node->backing = (struct path){};
		node->backing_generation = 0;
		node->backend_type = cas_type_blob;
		node->ari = NULL;
		break;
	case CAS_TYPE_SYMLINK:
		inode->i_op = &cas_symlink_inode_operations;
		inode->i_mode = (mode == 0) ? (S_IFLNK | 0777) :
					      (S_IFLNK | mode);
		node->link_i = NULL;
		node->backend_type = cas_type_blob;
		break;
	case CAS_TYPE_FIFO:

		init_special_inode(inode,
				   (mode == 0) ? (S_IFIFO | 0640) :
						 (S_IFIFO | mode),
				   WHITEOUT_DEV);
		node->is_excluded = true;
		break;
	case CAS_TYPE_SOCKET:
		init_special_inode(inode,
				   (mode == 0) ? (S_IFSOCK | 0750) :
						 (S_IFSOCK | mode),
				   WHITEOUT_DEV);
		node->is_excluded = true;
		break;
	case CAS_TYPE_COMMIT:
		/* FIXME commits (submodules) are not fully supported */
		cas_set_node_hash(node, &cas_empty_dir_hash, 0);
		cas_set_node_commit_hash(node, hash);
		inode->i_op = &cas_dir_inode_operations;
		inode->i_fop = &cas_dir_operations;
		inode->i_mode = S_IFDIR | 0755;
		atomic_set(&node->dirtiness, 0);
		node->valid_dir_list_hash = false;
		node->backend_type = cas_type_object;
		break;
	case CAS_TYPE_GIT_OBJECTS_DIR:
		inode->i_op = &gitfs_objects_dir_inode_operations;
		inode->i_fop = &cas_dir_operations;
		inode->i_mode = (mode == 0) ? (S_IFDIR | 0755) :
					      (S_IFDIR | mode);
		node->valid_dir_list_hash = false;
		node->backend_type = cas_type_tree;
		node->is_excluded = true;
		node->is_loaded = true;
		break;
	case CAS_TYPE_GIT_OBJECT_DIR:
		inode->i_op = &gitfs_object_dir_inode_operations;
		inode->i_fop = &cas_dir_operations;
		inode->i_mode = (mode == 0) ? (S_IFDIR | 0755) :
					      (S_IFDIR | mode);
		node->valid_dir_list_hash = false;
		node->backend_type = cas_type_tree;
		node->is_excluded = true;
		node->is_loaded = true;
		break;
	default:
		break;
	}

	unlock_new_inode(inode);
	return inode;
}

void cas_destroy_inode(struct inode *inode)
{
	struct cas_node *node = INODE_TO_CAS(inode);

	pr_debug("destroying inode %llu %20phN\n",
		 (unsigned long long)inode->i_ino, &node->hash);

	switch (node->type) {
	case CAS_TYPE_COMMIT:
	case CAS_TYPE_DIR:
	case CAS_TYPE_GIT_OBJECTS_DIR:
	case CAS_TYPE_GIT_OBJECT_DIR:
		cas_free_dir(node);
		break;
	case CAS_TYPE_SYMLINK:
		kfree(node->link_i);
		break;
	case CAS_TYPE_CTRL:
		cas_ctrl_destroy_inode(inode);
		break;
	case CAS_TYPE_REG_EXEC:
	case CAS_TYPE_REG:
		cas_free_file(node);
		break;
	default:
		break;
	}
}
