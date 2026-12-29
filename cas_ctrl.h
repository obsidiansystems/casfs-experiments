/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2023 Google LLC
 */

#ifndef _CAS_CTRL_H
#define _CAS_CTRL_H

#include <linux/namei.h>
#include <linux/mutex.h>

/* Control modules */
#include "provider.h"

struct cas_node;
#include "ctrl/tap/ctrl.h"

/* Control structure */
struct cas_ctrl {
	struct mutex lock;
	struct tap_ctrl *tap;
};


enum cas_ctrl_type {
	CAS_CTRL_TYPE_DIR,
	CAS_CTRL_TYPE_CONTROL,
	CAS_CTRL_TYPE_TAP_DIR,
	CAS_CTRL_TYPE_TAP_FILE,
};

/* Control inode data */
struct cas_ctrl_node {
	enum cas_ctrl_type type;
};
/* FS init/destroy for control */
extern struct cas_ctrl *cas_ctrl_create(struct dentry *debugfs_root,
					int instance);

extern void cas_ctrl_destroy(struct cas_ctrl *ctrl);

/* Make a directory for controlling the file system. */
int cas_ctrl_mnt(struct dentry *dir, struct cas_node *node, const char *name,
		 size_t size);


#endif /*_CAS_CTRL_H*/
