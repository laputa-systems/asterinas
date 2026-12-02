// SPDX-License-Identifier: MPL-2.0

typedef unsigned long u64;
static long call6(long n, long a, long b, long c, long d, long e, long f) {
    register long r10 __asm__("r10") = d, r8 __asm__("r8") = e, r9 __asm__("r9") = f;
    long ret;
    __asm__ volatile("syscall" : "=a"(ret) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return ret;
}
#define CALL(n,a,b,c,d,e,f) call6(n,(long)(a),(long)(b),(long)(c),(long)(d),(long)(e),(long)(f))
void _start(void) {
    long result = CALL(165, "devtmpfs", "/dev", "devtmpfs", 0, 0, 0);
    if (result && result != -16) goto fail;
    if (CALL(165, "/dev/vda", "/mnt", "xfs", 0, 0, 0)) goto fail;
    long fd = CALL(2, "/mnt/unlinked-marker", 65, 0644, 0, 0, 0);
    if (fd < 0) goto fail;
    if (CALL(1, fd, "open-unlinked\n", 14, 0, 0, 0) != 14) goto fail;
    if (CALL(74, fd, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(87, "/mnt/unlinked-marker", 0, 0, 0, 0, 0)) goto fail;
    long dir = CALL(2, "/mnt", 0x10000, 0, 0, 0, 0);
    if (dir < 0 || CALL(74, dir, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "UNLINKED_READY\n", 15, 0, 0, 0) != 15) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
fail:
    CALL(1, 1, "UNLINKED_FAILED\n", 16, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
