// SPDX-License-Identifier: MPL-2.0

/* Changes files that share blocks and stops without an unmount. Linux allocates more blocks for such a change than it writes, so the
   volume keeps blocks that no file has. One of the files is deleted but still open. */

typedef unsigned long u64;
static long call6(long n, long a, long b, long c, long d, long e, long f) {
    register long r10 __asm__("r10") = d, r8 __asm__("r8") = e, r9 __asm__("r9") = f;
    long ret;
    __asm__ volatile("syscall" : "=a"(ret) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return ret;
}
#define CALL(n,a,b,c,d,e,f) call6(n,(long)(a),(long)(b),(long)(c),(long)(d),(long)(e),(long)(f))
#define BLOCK 4096UL
#define BLOCKS 200UL
static unsigned char data[BLOCK];

static long create(const char *path) { return CALL(2, path, 66, 0644, 0, 0, 0); }
/* Returns a file that shares all blocks of `source`, except for one that this changes. */
static long changed_clone(const char *path, long source, u64 block) {
    long fd = create(path);
    if (fd < 0 || CALL(16, fd, 0x40049409, source, 0, 0, 0)) return -1;
    for (u64 i = 0; i < BLOCK; i++) data[i] = 0x55;
    return CALL(18, fd, data, BLOCK, block * BLOCK, 0, 0) != (long)BLOCK || CALL(74, fd, 0, 0, 0, 0, 0) ? -1 : fd;
}
void _start(void) {
    long result = CALL(165, "devtmpfs", "/dev", "devtmpfs", 0, 0, 0);
    if (result && result != -16) goto fail;
    if (CALL(165, "/dev/vda", "/mnt", "xfs", 0, 0, 0)) goto fail;
    long source = create("/mnt/source");
    if (source < 0) goto fail;
    for (u64 block = 0; block < BLOCKS; block++) {
        /* Each sector holds one value that depends on its position. */
        for (u64 i = 0; i < BLOCK; i++) data[i] = 1 + (block * BLOCK + i) / 512 % 251;
        if (CALL(1, source, data, BLOCK, 0, 0, 0) != (long)BLOCK) goto fail;
    }
    if (CALL(74, source, 0, 0, 0, 0, 0)) goto fail;
    long first = changed_clone("/mnt/first", source, 3), second = changed_clone("/mnt/second", source, 100);
    long deleted = changed_clone("/mnt/deleted", source, 40);
    if (first < 0 || second < 0 || deleted < 0 || CALL(87, "/mnt/deleted", 0, 0, 0, 0, 0)) goto fail;
    long root = CALL(2, "/mnt", 0200000, 0, 0, 0, 0);
    if (root < 0 || CALL(74, root, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "STAGING_READY\n", 14, 0, 0, 0) != 14) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x1234567, 0, 0, 0);
fail:
    CALL(1, 1, "STAGING_FAILED\n", 15, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
