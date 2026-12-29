// SPDX-License-Identifier: GPL-2.0
/*
 * Changes a tree of directories from several threads while others list and hash
 * it. Its arguments are a directory in a CASFS mount and a number of seconds.
 */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static atomic_bool stop;
static atomic_long changes, hashes, failures;

/* A path with up to three levels, so that the threads often use the same. */
static void path(unsigned int *seed, char *out)
{
	int n = 0, depth = 1 + rand_r(seed) % 3;

	for (int i = 0; i < depth; i++)
		n += sprintf(out + n, "%s%c", i ? "/" : "", 'a' + rand_r(seed) % 5);
}

static void *change(void *arg)
{
	unsigned int seed = (long)arg;
	char a[64], b[64];
	int fd;

	while (!stop) {
		path(&seed, a);
		path(&seed, b);
		switch (rand_r(&seed) % 9) {
		case 0:
		case 1:
			mkdir(a, 0755);
			break;
		case 2:
		case 3:
			fd = open(a, O_CREAT | O_WRONLY | O_TRUNC, 0644);
			if (fd >= 0) {
				if (write(fd, b, sizeof(b)) != sizeof(b))
					failures++;
				close(fd);
			}
			break;
		case 4:
			unlink(a);
			break;
		case 5:
			rmdir(a);
			break;
		case 6:
			/* Not into a deeper level, so that there are only three. */
			if (strlen(b) <= strlen(a))
				rename(a, b);
			break;
		case 7:
			link(a, b);
			break;
		case 8:
			symlink(a, b);
			break;
		}
		changes++;
	}
	return NULL;
}

static void *look(void *arg)
{
	unsigned int seed = (long)arg;
	char a[64], hash[64];

	while (!stop) {
		DIR *dir;

		path(&seed, a);
		dir = opendir(a);
		if (dir) {
			while (readdir(dir))
				;
			closedir(dir);
		}
		/* A file that is being written to can not be hashed. */
		if (getxattr(rand_r(&seed) % 4 ? a : ".", "casfs.hash", hash,
			     sizeof(hash)) > 0)
			hashes++;
		else if (errno != ENOENT && errno != ENOTDIR && errno != EBUSY &&
			 errno != EOPNOTSUPP && errno != ELOOP) {
			perror("hash");
			failures++;
		}
	}
	return NULL;
}

int main(int argc, char **argv)
{
	pthread_t threads[10];

	if (argc != 3 || chdir(argv[1]))
		return 1;
	for (long i = 0; i < 10; i++)
		pthread_create(&threads[i], NULL, i < 7 ? change : look,
			       (void *)(i + time(NULL)));
	sleep(atoi(argv[2]));
	stop = true;
	for (int i = 0; i < 10; i++)
		pthread_join(threads[i], NULL);
	printf("%ld changes, %ld hashes, %ld failures\n", changes, hashes,
	       failures);
	return failures != 0;
}
