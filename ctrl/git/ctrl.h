/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Copyright (C) 2023 Google LLC
 */
#ifndef _INC_GIT_CTRL_H
#define _INC_GIT_CTRL_H

#include <linux/fs.h>
#include "../../hash.h"

struct cas_fs;

/* Write a blob to a file as Git stores it. Returns the size of that. */
loff_t cas_git_export(const struct path *blob, struct file *out);

/* Put a file that Git wrote into the store. */
int cas_git_import(struct cas_fs *fs, const struct path *path,
		   const struct cas_hash *hash);

#endif /* _INC_GIT_CTRL_H */
