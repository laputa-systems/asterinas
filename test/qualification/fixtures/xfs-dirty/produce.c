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
    result = CALL(165, "/dev/vda", "/mnt", "xfs", 0, 0, 0);
    if (result) goto fail;
    long fd = CALL(2, "/mnt/dirty-marker", 65, 0644, 0, 0, 0);
    if (fd < 0) goto fail;
    if (CALL(1, fd, "dirty-xfs\n", 10, 0, 0, 0) != 10) goto fail;
    if (CALL(74, fd, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "DIRTY_READY\n", 12, 0, 0, 0) != 12) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
fail:
    CALL(1, 1, "DIRTY_FAILED\n", 13, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
