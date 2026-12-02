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
    long fd = CALL(2, "/mnt/dirty-marker", 0, 0, 0, 0, 0);
    if (fd < 0) goto fail;
    char data[10];
    const char expected[] = "dirty-xfs\n";
    if (CALL(0, fd, data, sizeof(data), 0, 0, 0) != 10) goto fail;
    for (unsigned i = 0; i < sizeof(data); i++) if (data[i] != expected[i]) goto fail;
    if (CALL(3, fd, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(166, "/mnt", 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "RECOVERED_OK\n", 13, 0, 0, 0) != 13) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
fail:
    CALL(1, 1, "RECOVERY_FAILED\n", 16, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
