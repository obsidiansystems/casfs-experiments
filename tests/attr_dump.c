// SPDX-License-Identifier: GPL-2.0
/*
 * Prints what the extended attributes of each type of file do, to compare two
 * versions of CASFS. Its argument is a directory in a CASFS mount.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/xattr.h>
#include <unistd.h>

static const char *const paths[] = { "reg", "exec", "dir",    "empty",
				     "link", "fifo", "socket", "ari" };
static const char *const attrs[] = {
	"hash",	 "bin_hash", "hash_size", "hash_stat", "dir_list_hash",
	"deeptree", "loaded",  "debug",	  "dirty",     "type",
	"exclude", "fs_status", "ari_size", "backend_stat", "nonsense",
	"ctrl",
};
static const int sizes[] = { 0, 1, 2, 19, 20, 21, 40, 41, 42, 300 };

#define HASH "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
#define TREE "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
static const char *const values[] = {
	"", "0", "1", "2", "10", HASH, TREE, "zz9de29bb2d1d6434b8b29ae775ad8c2e48c5391",
	HASH ":0", HASH ":", HASH ":x", HASH ":-1", HASH ":0x10", HASH ":010",
	HASH ":99999999999999999999999", ":5", "a:b:7", "ari:", "ari:+3",
};

static void name(char *out, const char *attr)
{
	sprintf(out, "casfs.%s", attr);
}

static void get(const char *path, const char *attr, int size)
{
	char full[64], buf[301];
	ssize_t n;

	name(full, attr);
	memset(buf, 0x55, sizeof(buf));
	n = lgetxattr(path, full, buf, size);
	printf("get %s %s %d: ", path, attr, size);
	if (n < 0) {
		printf("%s\n", strerror(errno));
		return;
	}
	printf("%zd ", n);
	for (ssize_t i = 0; size && i < n; i++)
		printf(buf[i] > ' ' && buf[i] < 127 ? "%c" : "\\%02x",
		       (unsigned char)buf[i]);
	printf("\n");
}

static void put(const char *path, const char *text, mode_t mode)
{
	int fd = open(path, O_CREAT | O_WRONLY, 0600);

	if (fd < 0 || write(fd, text, strlen(text)) < 0 || fchmod(fd, mode))
		perror(path);
	close(fd);
}

int main(int argc, char **argv)
{
	struct sockaddr_un addr = { AF_UNIX, "socket" };
	char full[64];

	umask(0);
	if (argc != 2 || chdir(argv[1]))
		return 1;
	put("reg", "some text\n", 0644);
	put("exec", "#!/bin/sh\n", 0755);
	put("ari", "", 0644);
	if (mkdir("dir", 0755) || mkdir("empty", 0755) ||
	    symlink("reg", "link") || mkfifo("fifo", 0644) ||
	    bind(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&addr, sizeof(addr)))
		perror("setup");
	put("dir/a", "a", 0644);
	put("dir/b", "b", 0644);
	/* Its content can only be replaced once it has a hash. */
	get("ari", "hash", 300);
	if (lsetxattr("ari", "casfs.ari_size", "some:id\xc3\xa9:12", 12, 0))
		perror("ari");

	for (size_t p = 0; p < sizeof(paths) / sizeof(*paths); p++)
		for (size_t a = 0; a < sizeof(attrs) / sizeof(*attrs); a++)
			for (size_t s = 0; s < sizeof(sizes) / sizeof(*sizes); s++)
				get(paths[p], attrs[a], sizes[s]);

	for (size_t p = 0; p < sizeof(paths) / sizeof(*paths); p++)
		for (size_t a = 0; a < sizeof(attrs) / sizeof(*attrs); a++)
			for (size_t v = 0; v < sizeof(values) / sizeof(*values); v++) {
				/* This would need the tree to exist. */
				if (!strcmp(attrs[a], "deeptree") && strlen(values[v]) == 40)
					continue;
				/* See below. */
				if (!strcmp(attrs[a], "ctrl") && !*values[v])
					continue;
				name(full, attrs[a]);
				int err = lsetxattr(paths[p], full, values[v],
						    strlen(values[v]), 0);
				printf("set %s %s '%s': %s\n", paths[p], attrs[a],
				       values[v], err ? strerror(errno) : "ok");
				if (!err) {
					get(paths[p], attrs[a], 300);
					get(paths[p], "backend_stat", 300);
				}
			}

	/* This crashed the kernel. */
	fflush(stdout);
	printf("set dir ctrl '': %s\n",
	       lsetxattr("dir", "casfs.ctrl", "", 0, 0) ? strerror(errno) : "ok");
	return 0;
}
