// SPDX-License-Identifier: MPL-2.0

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
    if (CALL(2, "/mnt/unlinked-marker", 0, 0, 0, 0, 0) != -2) goto fail;
    if (CALL(166, "/mnt", 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "UNLINKED_RECOVERED\n", 19, 0, 0, 0) != 19) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
fail:
    CALL(1, 1, "UNLINKED_RECOVERY_FAILED\n", 25, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
