// SPDX-License-Identifier: MPL-2.0

/* Makes files that share blocks: two and three owners, a partly shared file, many shared blocks between others, many in one extent, and
   a file that maps a block twice. */

typedef unsigned long u64;
static long call6(long n, long a, long b, long c, long d, long e, long f) {
    register long r10 __asm__("r10") = d, r8 __asm__("r8") = e, r9 __asm__("r9") = f;
    long ret;
    __asm__ volatile("syscall" : "=a"(ret) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return ret;
}
#define CALL(n,a,b,c,d,e,f) call6(n,(long)(a),(long)(b),(long)(c),(long)(d),(long)(e),(long)(f))
#define BLOCK 4096UL
struct range { long source; u64 source_offset, length, offset; };
static unsigned char data[BLOCK];

/* Each sector holds one value that depends on its position, or `fixed` if that is not zero. */
static long create(const char *path, u64 size, unsigned char fixed) {
    long fd = CALL(2, path, 66, 0644, 0, 0, 0);
    for (u64 offset = 0; fd >= 0 && offset < size; offset += BLOCK) {
        for (u64 i = 0; i < BLOCK; i++) data[i] = fixed ? fixed : 1 + (offset + i) / 512 % 251;
        long length = size - offset < BLOCK ? size - offset : BLOCK;
        if (CALL(1, fd, data, length, 0, 0, 0) != length) return -1;
    }
    return fd < 0 || CALL(74, fd, 0, 0, 0, 0, 0) ? -1 : fd;
}
static long share(long source, u64 block, u64 blocks, long target, u64 target_block) {
    struct range range = { source, block * BLOCK, blocks * BLOCK, target_block * BLOCK };
    return CALL(16, target, 0x4020940d, &range, 0, 0, 0);
}
void _start(void) {
    long result = CALL(165, "devtmpfs", "/dev", "devtmpfs", 0, 0, 0);
    if (result && result != -16) goto fail;
    if (CALL(165, "/dev/vda", "/mnt", "xfs", 0, 0, 0)) goto fail;
    long source = create("/mnt/source", 64 * BLOCK - 1000, 0), clone = create("/mnt/clone", 0, 0);
    if (source < 0 || clone < 0 || CALL(16, clone, 0x40049409, source, 0, 0, 0)) goto fail;
    long part = create("/mnt/part", 64 * BLOCK, 0xee);
    if (part < 0 || share(source, 16, 32, part, 16)) goto fail;
    long many = create("/mnt/many", 1600 * BLOCK, 0), other = create("/mnt/many-clone", 0, 0);
    if (many < 0 || other < 0 || CALL(77, other, 1600 * BLOCK, 0, 0, 0, 0)) goto fail;
    for (u64 block = 0; block < 1600; block += 2) if (share(many, block, 1, other, block)) goto fail;
    long wide = create("/mnt/wide", 2000 * BLOCK, 0), whole = create("/mnt/wide-clone", 0, 0);
    if (wide < 0 || whole < 0 || CALL(16, whole, 0x40049409, wide, 0, 0, 0)) goto fail;
    /* Block 4 of `twice` is also its block 5, which begins a run of five blocks with two owners. */
    long donor = create("/mnt/donor", 5 * BLOCK, 0), twice = create("/mnt/twice", 12 * BLOCK, 0xaa);
    if (donor < 0 || twice < 0 || share(donor, 0, 1, twice, 4) || share(donor, 0, 5, twice, 5)) goto fail;
    for (u64 i = 0; i < BLOCK; i++) data[i] = 0x55;
    if (CALL(18, donor, data, BLOCK, 0, 0, 0) != (long)BLOCK || CALL(74, donor, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(3, donor, 0, 0, 0, 0, 0) || CALL(3, twice, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(3, wide, 0, 0, 0, 0, 0) || CALL(3, whole, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(3, source, 0, 0, 0, 0, 0) || CALL(3, clone, 0, 0, 0, 0, 0) || CALL(3, part, 0, 0, 0, 0, 0)) goto fail;
    if (CALL(3, many, 0, 0, 0, 0, 0) || CALL(3, other, 0, 0, 0, 0, 0) || CALL(166, "/mnt", 0, 0, 0, 0, 0)) goto fail;
    if (CALL(1, 1, "SHARED_READY\n", 13, 0, 0, 0) != 13) goto fail;
    CALL(169, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
fail:
    CALL(1, 1, "SHARED_FAILED\n", 14, 0, 0, 0);
    for (;;) CALL(34, 0, 0, 0, 0, 0, 0);
}
