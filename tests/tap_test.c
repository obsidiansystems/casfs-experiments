// SPDX-License-Identifier: GPL-2.0
/*
 * Shows what recording the use of files ("tap") reports, for comparing versions.
 *
 * usage: tap_test MOUNTPOINT
 *
 * The mount needs a control directory with the name ".ctrl".
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define FINISHED _IO('C', 1)
#define FINISHED_OLD _IO('T', 1)
#define LIMIT "/sys/kernel/debug/casfs/max_tap_entries_override"

static const char *const names[] = { "mkdir",	 "symlink", "link",
				     "unlink",	 "rename",  "readdir",
				     "readlink", "stat",    "read",
				     "write",	 "attr" };

static int failed;

static void check(const char *what, int ok)
{
	printf("%-52s: %s\n", what, ok ? "OK" : "FAILED");
	failed |= !ok;
}

static const char *err(long r)
{
	return r < 0 ? strerrorname_np(errno) : "0";
}

static int start(void)
{
	int fd = open(".ctrl/tap", O_TMPFILE | O_RDWR, 0600);

	if (fd < 0) {
		printf("open: %s\n", err(fd));
		exit(1);
	}
	return fd;
}

/* Prints records, and returns how many there are. */
static int show(const unsigned char *p, ssize_t len, int quiet)
{
	const unsigned char *end = p + len;
	int n = 0;

	while (p < end) {
		int type = p[0], dirty = p[1], ari = p[2];
		char id[4200];
		int64_t size;
		int32_t mode;
		const char *path, *aux;

		p += 3;
		if (ari) {
			snprintf(id, sizeof(id), "ari:%s", p);
			p += strlen((const char *)p) + 1;
		} else {
			for (int i = 0; i < 20; i++)
				sprintf(id + 2 * i, "%02x", *p++);
		}
		memcpy(&size, p, 8);
		memcpy(&mode, p + 8, 4);
		path = (const char *)p + 12;
		aux = path + strlen(path) + 1;
		p = (const unsigned char *)aux + strlen(aux) + 1;
		n++;
		if (!quiet)
			printf("  %-8s dirty=%d %s size=%ld mode=%o %.60s(%zu) %.60s\n",
			       type < 11 ? names[type] : "???", dirty, id,
			       (long)size, mode, path, strlen(path), aux);
	}
	if (p != end)
		check("records end where the data does", 0);
	return n;
}

/* Reads all there is without waiting. */
static int drain(int fd, size_t size, int *first, int quiet)
{
	static unsigned char buf[1 << 17];
	int n = 0;
	ssize_t r;

	fcntl(fd, F_SETFL, O_NONBLOCK);
	while ((r = read(fd, buf, size)) > 0) {
		int skip = *first;

		if (skip && buf[0] != 3)
			check("the first byte is the version", 0);
		*first = 0;
		n += show(buf + skip, r - skip, quiet);
	}
	if (!quiet)
		printf("  end: %s, %d records\n", err(r), n);
	fcntl(fd, F_SETFL, 0);
	return n;
}

static int poll_now(int fd)
{
	struct pollfd p = { .fd = fd, .events = POLLIN | POLLOUT };
	int r = poll(&p, 1, 0);

	return r < 0 ? -errno : r ? p.revents : 0;
}

static void write_file(const char *path, const char *text)
{
	int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);

	if (fd < 0 || write(fd, text, strlen(text)) < 0)
		printf("%s: %s\n", path, err(-1));
	close(fd);
}

static void make_files(void)
{
	struct stat st;
	char hash[100];
	DIR *d;
	int fd;

	mkdir("d", 0755);
	write_file("d/f", "hello\n");
	symlink("f", "d/l");
	readlink("d/l", hash, sizeof(hash));
	link("d/f", "d/hard");
	stat("d/f", &st);
	stat("d", &st);
	lstat("d/l", &st);
	stat("d/l", &st);
	getxattr("d", "casfs.hash", hash, sizeof(hash));
	stat("d/f", &st);
	fd = open("d/f", O_RDONLY);
	close(fd);
	fd = open("d/f", O_RDWR);
	close(fd);
	chmod("d/f", 0755);
	truncate("d/f", 3);
	utimensat(AT_FDCWD, "d/f", NULL, 0);
	d = opendir("d");
	while (readdir(d))
		;
	closedir(d);
	write_file("d/g", "g");
	rename("d/g", "d/f");
	mkdir("e", 0700);
	rename("e", "d/e");
	rmdir("d/e");
	unlink("d/hard");
	stat("missing", &st);
	mkdir("d", 0755);
	rmdir("d");
}

static void test_records(void)
{
	static unsigned char buf[4096];
	struct stat st;
	char path[3000] = "";
	int fd = start(), first = 1;
	ssize_t r;

	fstat(fd, &st);
	printf("session: mode=%o size=%ld nlink=%ld\n", st.st_mode,
	       (long)st.st_size, (long)st.st_nlink);
	printf("poll of an empty session: %x\n", poll_now(fd));
	drain(fd, sizeof(buf), &first, 0);
	make_files();
	printf("poll of a session with records: %x\n", poll_now(fd));
	r = read(fd, buf, 0);
	printf("read of 0 bytes: %s\n", err(r));
	r = read(fd, buf, 1);
	printf("read of 1 byte: %s\n", err(r));
	r = read(fd, buf, 20);
	printf("read of 20 bytes: %s\n", err(r));
	drain(fd, 150, &first, 0);

	/* A path that is longer than most. */
	for (int i = 0; i < 9; i++) {
		sprintf(path + strlen(path), "%s%0200d", i ? "/" : "", i);
		mkdir(path, 0755);
	}
	stat(path, &st);
	write_file("x", "");
	strcat(path, "/x");
	rename("x", path);
	drain(fd, 1 << 17, &first, 0);

	/* The data is lost, but the session goes on. */
	mkdir("lost", 0755);
	r = read(fd, (void *)8, 4096);
	printf("read into bad memory: %s\n", err(r));
	mkdir("after", 0755);
	drain(fd, 4096, &first, 0);

	printf("write: %s\n", err(write(fd, "x", 1)));
	printf("lseek: %s\n", err(lseek(fd, 0, SEEK_SET)));
	printf("mmap: %s\n",
	       err((long)mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0)));
	printf("unknown ioctl: %s\n", err(ioctl(fd, _IO('C', 77))));
	printf("finished: %s\n", err(ioctl(fd, FINISHED)));
	printf("poll of a finished session: %x\n", poll_now(fd));
	printf("read of a finished session: %ld\n", (long)read(fd, buf, 4096));
	mkdir("late", 0755);
	drain(fd, 4096, &first, 0);
	printf("finished again: %s\n", err(ioctl(fd, FINISHED_OLD)));
	close(fd);

	/* A session that ends before the version was read. */
	fd = start();
	ioctl(fd, FINISHED_OLD);
	printf("read of an unused session: %ld\n", (long)read(fd, buf, 4096));
	close(fd);
}

static void test_groups(void)
{
	int outer = start(), inner, first = 1, first2 = 1;

	if (!fork()) {
		mkdir("same-group", 0755);
		_exit(0);
	}
	wait(NULL);
	if (!fork()) {
		setpgid(0, 0);
		mkdir("other-group", 0755);
		_exit(0);
	}
	wait(NULL);
	inner = start();
	mkdir("inner", 0755);
	puts("inner session:");
	drain(inner, 4096, &first2, 0);
	close(inner);
	mkdir("outer", 0755);
	puts("outer session:");
	drain(outer, 4096, &first, 0);
	close(outer);
}

static void on_signal(int sig)
{
}

static void *make_later(void *arg)
{
	usleep(200000);
	mkdir("woken", 0755);
	usleep(200000);
	pthread_kill(*(pthread_t *)arg, SIGUSR1);
	usleep(200000);
	ioctl(((int *)arg)[4], FINISHED);
	return NULL;
}

static void test_waiting(void)
{
	struct {
		pthread_t self;
		int pad[2];
		int fd;
	} arg = { .self = pthread_self() };
	struct sigaction act = { .sa_handler = on_signal };
	unsigned char buf[4096];
	struct pollfd p;
	pthread_t thread;
	ssize_t r;

	sigaction(SIGUSR1, &act, NULL);
	arg.fd = start();
	pthread_create(&thread, NULL, make_later, &arg);
	p.fd = arg.fd;
	p.events = POLLIN;
	r = poll(&p, 1, 5000);
	printf("poll that waits: %ld %x\n", (long)r, p.revents);
	r = read(arg.fd, buf, sizeof(buf));
	show(buf + 1, r - 1, 0);
	r = read(arg.fd, buf, sizeof(buf));
	printf("read with a signal: %s\n", err(r));
	r = read(arg.fd, buf, sizeof(buf));
	printf("read that waits for the end: %ld\n", (long)r);
	pthread_join(thread, NULL);
	close(arg.fd);
}

static void set_limit(const char *limit)
{
	int fd = open(LIMIT, O_WRONLY);

	if (fd < 0 || write(fd, limit, strlen(limit)) < 0)
		printf("limit %s: %s\n", limit, err(-1));
	close(fd);
}

static void test_overflow(void)
{
	struct stat st;
	unsigned char buf[4096];
	int fd = start(), first = 1;

	set_limit("0");
	set_limit("-1");
	set_limit("x");
	set_limit("5\n");
	stat("d2", &st);
	mkdir("d2", 0755);
	write_file("d2/f", "");
	for (int i = 0; i < 3; i++)
		stat("d2/f", &st);
	printf("records at the limit: %s\n", err(read(fd, buf, 1)));
	for (int i = 0; i < 3; i++)
		stat("d2/f", &st);
	printf("read after the limit: %s\n", err(read(fd, buf, 4096)));
	printf("poll after the limit: %x\n", poll_now(fd));
	set_limit("100000");
	stat("d2/f", &st);
	printf("read after raising it: %s\n", err(read(fd, buf, 4096)));
	close(fd);
	fd = start();
	stat("d2/f", &st);
	drain(fd, 4096, &first, 0);
	close(fd);
}

#define GROUPS 8
#define COUNT 20000

/* Every group gets what it did, and nothing from the others. */
static void test_parallel(void)
{
	int ok = 1, status;

	write_file("p", "p");
	for (int g = 0; g < GROUPS; g++) {
		if (!fork()) {
			struct stat st;
			int fd, first = 1, n = 0;

			setpgid(0, 0);
			fd = start();
			if (!fork()) {
				for (int i = 0; i < COUNT / 2; i++)
					stat("p", &st);
				_exit(0);
			}
			for (int i = 0; i < COUNT / 2; i++) {
				stat("p", &st);
				if (i % 50 == 0)
					n += drain(fd, 1 << 16, &first, 1);
				if (i % 100 == 0) {
					/* A short session in between. */
					int fd2 = start();

					close(fd2);
				}
			}
			wait(NULL);
			n += drain(fd, 1 << 16, &first, 1);
			/* Those of the child can go to a short session. */
			if (n > COUNT || n < COUNT / 2) {
				printf("group %d: %d records\n", g, n);
				_exit(1);
			}
			_exit(0);
		}
	}
	while (wait(&status) > 0)
		ok &= !status;
	check("sessions of several groups at the same time", ok);
}

static void test_directory(void)
{
	struct stat st;
	char buf[100];

	stat(".ctrl", &st);
	printf(".ctrl: mode=%o nlink=%ld\n", st.st_mode, (long)st.st_nlink);
	stat(".ctrl/tap", &st);
	printf(".ctrl/tap: mode=%o nlink=%ld\n", st.st_mode, (long)st.st_nlink);
	printf("mkdir: %s\n", err(mkdir(".ctrl/x", 0755)));
	printf("create: %s\n", err(open(".ctrl/tap/x", O_CREAT | O_RDWR, 0644)));
	printf("tmpfile: %s\n", err(open(".ctrl", O_TMPFILE | O_RDWR, 0600)));
	printf("rename: %s\n", err(rename("d2/f", ".ctrl/f")));
	printf("link: %s\n", err(link("d2/f", ".ctrl/f")));
	printf("move away: %s\n", err(rename(".ctrl/tap", "tap")));
	printf("hash: %s\n", err(getxattr(".ctrl", "casfs.hash", buf, 100)));
	printf("type: %.4s\n",
	       getxattr(".ctrl", "casfs.type", buf, 100) < 0 ? "-" : buf);
	printf("chmod: %s\n", err(chmod(".ctrl", 0700)));
	printf("again: %s\n",
	       err(setxattr(".", "casfs.ctrl", "ctrl:.ctrl", 10, 0)));
	printf("below: %s\n",
	       err(setxattr(".ctrl", "casfs.ctrl", "ctrl:x", 6, 0)));
	printf("rmdir: %s\n", err(rmdir(".ctrl")));
	printf("rmdir tap: %s\n", err(rmdir(".ctrl/tap")));
	printf("rmdir: %s\n", err(rmdir(".ctrl")));
	printf("again: %s\n",
	       err(setxattr(".", "casfs.ctrl", "ctrl:.ctrl", 10, 0)));
	printf("tap: %s\n", err(stat(".ctrl/tap", &st)));
}

int main(int argc, char **argv)
{
	if (argc != 2 || chdir(argv[1]))
		return 2;
	setpgid(0, 0);
	setvbuf(stdout, NULL, _IOLBF, 0);
	umask(022);
	test_records();
	test_groups();
	test_waiting();
	test_overflow();
	test_directory();
	test_parallel();
	return failed;
}
