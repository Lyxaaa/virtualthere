/*
 * vt-guest-test: runs inside the QEMU guest (statically linked, copied to /bin) after the stock
 * `usbip attach` imported a VirtualThere simulated device. It proves a stock Linux class driver
 * moves real data through the server:
 *
 *   acm      cdc_acm: write 64 KiB of pseudo-random data to /dev/ttyACM0, read it back, compare.
 *   xbox360  xpad:    read evdev events for 2 s (A button + left stick), upload and play a rumble
 *                     effect (the server log must then show the rumble OUT packet).
 *
 * Prints "VT-GUEST-TEST PASS <name>" or "VT-GUEST-TEST FAIL <name>: why" and exits 0/1.
 * Usage: vt-guest-test acm|xbox360   (init takes it from the vt_test= kernel argument)
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <stdarg.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define ACM_TOTAL (64 * 1024)
#define ACM_TIMEOUT_S 60
#define XBOX_READ_MS 2000

static double now(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec + ts.tv_nsec / 1e9;
}

static int fail(const char *test, const char *fmt, ...) __attribute__((format(printf, 2, 3), noreturn));
static int fail(const char *test, const char *fmt, ...)
{
	va_list ap;
	printf("VT-GUEST-TEST FAIL %s: ", test);
	va_start(ap, fmt);
	vprintf(fmt, ap);
	va_end(ap);
	printf("\n");
	fflush(stdout);
	exit(1);
}

/* Wait up to `secs` for a path to exist (the class driver binds asynchronously). */
static int wait_for(const char *path, int secs)
{
	for (int i = 0; i < secs * 10; i++) {
		if (access(path, F_OK) == 0)
			return 0;
		usleep(100 * 1000);
	}
	return -1;
}

static uint32_t rng_state = 0x12345678;
static uint8_t next_byte(void)
{
	rng_state ^= rng_state << 13;
	rng_state ^= rng_state >> 17;
	rng_state ^= rng_state << 5;
	return (uint8_t)(rng_state >> 11);
}

static int test_acm(void)
{
	const char *dev = "/dev/ttyACM0";
	if (wait_for(dev, 20))
		fail("acm", "%s did not appear (cdc_acm not bound?)", dev);
	int fd = open(dev, O_RDWR | O_NOCTTY | O_NONBLOCK);
	if (fd < 0)
		fail("acm", "open %s: %s", dev, strerror(errno));
	struct termios t;
	if (tcgetattr(fd, &t))
		fail("acm", "tcgetattr: %s", strerror(errno));
	cfmakeraw(&t);
	cfsetispeed(&t, B115200);
	cfsetospeed(&t, B115200);
	t.c_cflag |= CLOCAL | CREAD;
	t.c_cc[VMIN] = 0;
	t.c_cc[VTIME] = 0;
	if (tcsetattr(fd, TCSANOW, &t))
		fail("acm", "tcsetattr: %s", strerror(errno));
	tcflush(fd, TCIOFLUSH);
	printf("acm: %s open, raw mode, 115200 8N1\n", dev);

	static uint8_t tx[ACM_TOTAL], rx[ACM_TOTAL];
	for (int i = 0; i < ACM_TOTAL; i++)
		tx[i] = next_byte();

	size_t sent = 0, got = 0;
	double t0 = now();
	while (got < ACM_TOTAL) {
		if (now() - t0 > ACM_TIMEOUT_S)
			fail("acm", "timeout after %d s: sent %zu, received %zu of %d bytes", ACM_TIMEOUT_S, sent, got, ACM_TOTAL);
		struct pollfd p = { .fd = fd, .events = POLLIN | (sent < ACM_TOTAL ? POLLOUT : 0) };
		int r = poll(&p, 1, 500);
		if (r < 0 && errno != EINTR)
			fail("acm", "poll: %s", strerror(errno));
		if (p.revents & (POLLERR | POLLHUP | POLLNVAL))
			fail("acm", "tty error/hangup (revents 0x%x)", p.revents);
		if (p.revents & POLLOUT) {
			ssize_t n = write(fd, tx + sent, ACM_TOTAL - sent);
			if (n > 0)
				sent += n;
			else if (n < 0 && errno != EAGAIN && errno != EINTR)
				fail("acm", "write: %s", strerror(errno));
		}
		if (p.revents & POLLIN) {
			ssize_t n = read(fd, rx + got, ACM_TOTAL - got);
			if (n > 0)
				got += n;
			else if (n < 0 && errno != EAGAIN && errno != EINTR)
				fail("acm", "read: %s", strerror(errno));
		}
	}
	double dt = now() - t0;
	for (int i = 0; i < ACM_TOTAL; i++) {
		if (tx[i] != rx[i])
			fail("acm", "byte %d differs: wrote 0x%02x, read 0x%02x", i, tx[i], rx[i]);
	}
	/* nothing extra may be pending */
	struct pollfd p = { .fd = fd, .events = POLLIN };
	if (poll(&p, 1, 200) > 0 && (p.revents & POLLIN))
		fail("acm", "unexpected extra data after the 64 KiB");
	printf("acm: %d bytes written and read back byte-for-byte in %.2f s = %.1f KiB/s each way (%.0f kbit/s)\n",
	       ACM_TOTAL, dt, ACM_TOTAL / 1024.0 / dt, ACM_TOTAL * 8 / 1000.0 / dt);
	close(fd);
	printf("VT-GUEST-TEST PASS acm\n");
	return 0;
}

/* Find the evdev node whose sysfs name looks like an Xbox 360 pad. */
static int find_xpad(char *path, size_t len, char *name, size_t namelen)
{
	for (int i = 0; i < 64; i++) {
		char p[128], buf[128];
		snprintf(p, sizeof p, "/sys/class/input/event%d/device/name", i);
		FILE *f = fopen(p, "r");
		if (!f)
			continue;
		buf[0] = 0;
		if (fgets(buf, sizeof buf, f))
			buf[strcspn(buf, "\n")] = 0;
		fclose(f);
		if (strcasestr(buf, "X-Box 360") || strcasestr(buf, "Xbox 360") || strcasestr(buf, "Xbox360")) {
			snprintf(path, len, "/dev/input/event%d", i);
			snprintf(name, namelen, "%s", buf);
			return 0;
		}
	}
	return -1;
}

static int test_xbox360(void)
{
	char path[64], name[128];
	int found = -1;
	for (int i = 0; i < 200 && found; i++) {
		found = find_xpad(path, sizeof path, name, sizeof name);
		if (found)
			usleep(100 * 1000);
	}
	if (found)
		fail("xbox360", "no evdev node named like an Xbox 360 pad in /sys/class/input (xpad not bound?)");
	if (wait_for(path, 10))
		fail("xbox360", "%s missing", path);
	int fd = open(path, O_RDWR | O_NONBLOCK);
	if (fd < 0)
		fail("xbox360", "open %s: %s", path, strerror(errno));
	printf("xbox360: %s is \"%s\"\n", path, name);

	unsigned long evbits = 0;
	ioctl(fd, EVIOCGBIT(0, sizeof evbits), &evbits);
	if (!(evbits & (1UL << EV_KEY)) || !(evbits & (1UL << EV_ABS)) || !(evbits & (1UL << EV_FF)))
		fail("xbox360", "device lacks EV_KEY/EV_ABS/EV_FF (event bits 0x%lx)", evbits);

	int a_press = 0, a_release = 0, abs_x = 0, other = 0, total = 0;
	int x_min = 32767, x_max = -32768, last_x = 0;
	double t0 = now();
	while (now() - t0 < XBOX_READ_MS / 1000.0) {
		struct pollfd p = { .fd = fd, .events = POLLIN };
		if (poll(&p, 1, 100) <= 0)
			continue;
		struct input_event ev[64];
		ssize_t n = read(fd, ev, sizeof ev);
		if (n < 0) {
			if (errno == EAGAIN || errno == EINTR)
				continue;
			fail("xbox360", "read: %s", strerror(errno));
		}
		for (size_t i = 0; i < n / sizeof ev[0]; i++) {
			total++;
			if (ev[i].type == EV_KEY && ev[i].code == BTN_SOUTH) {
				if (ev[i].value == 1)
					a_press++;
				else if (ev[i].value == 0)
					a_release++;
			} else if (ev[i].type == EV_ABS && ev[i].code == ABS_X) {
				abs_x++;
				last_x = ev[i].value;
				if (last_x < x_min)
					x_min = last_x;
				if (last_x > x_max)
					x_max = last_x;
			} else if (ev[i].type != EV_SYN) {
				other++;
			}
		}
	}
	printf("xbox360: %d s of events: %d total, BTN_SOUTH (A) press=%d release=%d, ABS_X changes=%d (range %d..%d), other=%d\n",
	       XBOX_READ_MS / 1000, total, a_press, a_release, abs_x, abs_x ? x_min : 0, abs_x ? x_max : 0, other);
	if (a_press < 1 || a_release < 1)
		fail("xbox360", "expected BTN_SOUTH press and release events (got %d/%d)", a_press, a_release);
	if (abs_x < 10 || x_max - x_min < 1000)
		fail("xbox360", "expected the left stick to sweep (ABS_X events=%d range %d..%d)", abs_x, x_min, x_max);

	/* force feedback: upload a rumble effect and play it */
	struct ff_effect fx;
	memset(&fx, 0, sizeof fx);
	fx.type = FF_RUMBLE;
	fx.id = -1;
	fx.u.rumble.strong_magnitude = 0xc000;
	fx.u.rumble.weak_magnitude = 0x4000;
	fx.replay.length = 400;
	if (ioctl(fd, EVIOCSFF, &fx) < 0)
		fail("xbox360", "EVIOCSFF: %s", strerror(errno));
	struct input_event play;
	memset(&play, 0, sizeof play);
	play.type = EV_FF;
	play.code = fx.id;
	play.value = 1;
	if (write(fd, &play, sizeof play) != sizeof play)
		fail("xbox360", "write EV_FF play: %s", strerror(errno));
	usleep(300 * 1000);
	printf("xbox360: rumble effect %d uploaded (strong 0xc000, weak 0x4000) and played; server log must show the rumble OUT packet\n", fx.id);
	/* stop it again (also sends a zero-rumble OUT packet) */
	play.value = 0;
	if (write(fd, &play, sizeof play) != sizeof play)
		fail("xbox360", "write EV_FF stop: %s", strerror(errno));
	usleep(200 * 1000);
	ioctl(fd, EVIOCRMFF, fx.id);
	close(fd);
	printf("VT-GUEST-TEST PASS xbox360\n");
	return 0;
}

static int cmdline_test(char *out, size_t len)
{
	FILE *f = fopen("/proc/cmdline", "r");
	if (!f)
		return -1;
	char line[2048];
	if (!fgets(line, sizeof line, f)) {
		fclose(f);
		return -1;
	}
	fclose(f);
	for (char *tok = strtok(line, " \n"); tok; tok = strtok(NULL, " \n")) {
		if (!strncmp(tok, "vt_test=", 8)) {
			snprintf(out, len, "%s", tok + 8);
			return 0;
		}
	}
	return -1;
}

int main(int argc, char **argv)
{
	char which[32] = "";
	if (argc > 1)
		snprintf(which, sizeof which, "%s", argv[1]);
	else if (cmdline_test(which, sizeof which))
		fail("none", "no test given: pass acm|xbox360 or boot with vt_test=...");
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (!strcmp(which, "acm"))
		return test_acm();
	if (!strcmp(which, "xbox360"))
		return test_xbox360();
	fail(which, "unknown test (want acm or xbox360)");
}
