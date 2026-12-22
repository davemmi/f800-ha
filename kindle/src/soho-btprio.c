/* soho-btprio prio 0|1   mark the audio link as (not) urgent for the BCM4330 (vendor command 0xfc57)
 * soho-btprio afh MHZ|0  ask Bluetooth to stay off the given WLAN channel (0: use all) */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdint.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#define HCI_FILTER 2
struct sa { unsigned short family, dev, channel; };
struct filt { uint32_t type, ev[2]; uint16_t op; };
struct ci { uint16_t handle; uint8_t bdaddr[6]; uint8_t type, out; uint16_t state; uint32_t mode; };
struct { uint16_t dev, num; struct ci c[8]; } cl;
static int s;
static uint8_t r[300];
static int cmd(uint16_t op, const uint8_t *p, int n)
{
	uint8_t b[64] = { 1, op & 255, op >> 8, n };
	struct filt f = { 1 << 4, { (1u << 14) | (1u << 15), 0 }, op };
	struct pollfd pf = { s, POLLIN, 0 };
	int i, l;
	setsockopt(s, 0, HCI_FILTER, &f, sizeof(f));
	memcpy(b + 4, p, n);
	if (write(s, b, n + 4) != n + 4) { perror("write"); return -1; }
	for (i = 0; i < 20 && poll(&pf, 1, 2000) > 0; i++) {
		l = read(s, r, sizeof(r));
		if (l >= 7 && r[1] == 14 && (r[4] | r[5] << 8) == op) return r[6];
		if (l >= 7 && r[1] == 15 && (r[5] | r[6] << 8) == op) return r[3];
	}
	return -2;
}
struct di { uint16_t dev; char name[8]; uint8_t bd[6]; uint32_t flags; uint8_t type, feat[8]; uint32_t pkt, pol, mode;
	uint16_t m[4]; uint32_t st[10]; } di;
int main(int c, char **v)
{
	struct sa a = { 31, 0, 0 };
	int i, x;
	if (c < 3) return 2;
	x = atoi(v[2]);
	s = socket(31, SOCK_RAW | SOCK_CLOEXEC, 1);
	if (s < 0 || bind(s, (void *)&a, sizeof(a))) { perror("hci0"); return 1; }
	if (!strcmp(v[1], "prio")) {
		cl.num = 8;
		if (ioctl(s, _IOR('H', 212, int), &cl)) { perror("connlist"); return 1; }
		for (i = 0; i < cl.num; i++) {
			uint8_t p[3] = { cl.c[i].handle & 255, cl.c[i].handle >> 8, x ? 0xff : 0 };
			if (cl.c[i].type != 1) continue;
			printf("prio %d handle %d link_mode 0x%x: status %d\n", x, cl.c[i].handle, cl.c[i].mode, cmd(0xfc57, p, 3));
		}
	} else if (!strcmp(v[1], "role") || !strcmp(v[1], "qos")) {
		/* role 0|1: become master|slave of the link, 9: only show; qos MICROSECONDS: poll the phone more often */
		cl.num = 8;
		if (ioctl(s, _IOR('H', 212, int), &cl)) { perror("connlist"); return 1; }
		for (i = 0; i < cl.num; i++) {
			uint8_t h[2] = { cl.c[i].handle & 255, cl.c[i].handle >> 8 }, p[20] = { 0 };
			uint32_t q[4] = { 40000, 40000, x, 0xffffffff };
			int st = -1;
			if (cl.c[i].type != 1) continue;
			if (v[1][0] == 'q') {
				memcpy(p, h, 2); p[3] = 2; memcpy(p + 4, q, 16);
				printf("qos %d us: status %d\n", x, cmd(0x0807, p, 20));
				continue;
			}
			if (x < 2) { memcpy(p, cl.c[i].bdaddr, 6); p[6] = x; st = cmd(0x080b, p, 7); usleep(1000000); }
			cmd(0x0809, h, 2);
			printf("role: %s (switch status %d)\n", r[9] ? "slave" : "master", st);
		}
	} else if (!strcmp(v[1], "pk")) {
		if (ioctl(s, _IOR('H', 211, int), &di)) { perror("devinfo"); return 1; }
		printf("%u\n", di.st[5]);
	} else if (!strcmp(v[1], "rx")) {
		if (ioctl(s, _IOR('H', 211, int), &di)) { perror("devinfo"); return 1; }
		printf("%u\n", di.st[8]);
	} else {
		uint8_t m[10];
		memset(m, 255, 10); m[9] = 0x7f;
		if (x) for (i = x - 11 - 2402; i <= x + 11 - 2402; i++)
			if (i >= 0 && i < 79) m[i / 8] &= ~(1 << (i % 8));
		printf("afh %d: status %d\n", x, cmd(0x0c3f, m, 10));
	}
	return 0;
}
