// SPDX-License-Identifier: GPL-2.0
/*
 * Uses one file from many threads in different ways, and checks that a reader
 * never sees half of a write.
 *
 * usage: file_stress FILE SECONDS
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>
static const char *path;
static int fd;
static volatile int stop;
static long n[8], bad;
static void *reader(void *a)
{
	char b[65536];
	while (!stop) {
		ssize_t r = pread(fd, b, sizeof b, 0);
		if (r < 0) {
			bad++;
			continue;
		}
		for (ssize_t i = 1; i < r; i++)
			if (b[i] != b[0]) {
				bad++;
				break;
			}
		n[0]++;
	}
	return 0;
}
static void *writer(void *a)
{
	char b[65536];
	for (int i = 0; !stop; i++) {
		memset(b, 'a' + i % 26, sizeof b);
		if (pwrite(fd, b, sizeof b, 0) != sizeof b)
			bad++;
		n[1]++;
	}
	return 0;
}
static void *syncer(void *a)
{
	while (!stop) {
		if (fsync(fd))
			bad++;
		n[2]++;
	}
	return 0;
}
static void *hasher(void *a)
{
	char h[64];
	while (!stop) {
		getxattr(path, "casfs.hash", h, sizeof h);
		n[3]++;
		usleep(200);
	}
	return 0;
}
static void *mapper(void *a)
{
	while (!stop) {
		char *p = mmap(0, 65536, PROT_READ, MAP_PRIVATE, fd, 0);
		if (p == MAP_FAILED) {
			bad++;
			continue;
		}
		char c = p[100];
		(void)c;
		munmap(p, 65536);
		n[4]++;
	}
	return 0;
}
static void *opener(void *a)
{
	char b[10];
	while (!stop) {
		int f = open(path, O_RDONLY);
		if (f < 0 || read(f, b, 10) != 10)
			bad++;
		close(f);
		n[5]++;
	}
	return 0;
}
static void *advise(void *a)
{
	while (!stop) {
		if (posix_fadvise(fd, 0, 0, POSIX_FADV_WILLNEED))
			bad++;
		posix_fallocate(fd, 0, 65536);
		lseek(fd, 0, SEEK_END);
		n[6]++;
	}
	return 0;
}
int main(int c, char **v)
{
	path = v[1];
	fd = open(path, O_RDWR | O_CREAT, 0644);
	char b[65536];
	memset(b, 'a', sizeof b);
	write(fd, b, sizeof b);
	void *(*f[])(void *) = { reader, reader, reader, writer, syncer,
				 hasher, mapper, opener, advise };
	pthread_t t[9];
	for (int i = 0; i < 9; i++)
		pthread_create(t + i, 0, f[i], 0);
	sleep(atoi(v[2]));
	stop = 1;
	for (int i = 0; i < 9; i++)
		pthread_join(t[i], 0);
	printf("read %ld write %ld fsync %ld hash %ld mmap %ld open %ld advise %ld\nstress   : %s (%ld)\n",
	       n[0], n[1], n[2], n[3], n[4], n[5], n[6], bad ? "FAILED" : "OK",
	       bad);
	return bad != 0;
}
