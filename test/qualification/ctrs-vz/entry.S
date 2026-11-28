/* SPDX-License-Identifier: MPL-2.0 */
.section .text
.global _start
_start:
.Limage:
    b entry
    .long 0
    .quad 0x200000
    .quad 4096
    .quad 2
    .quad 0
    .quad 0
    .quad 0
    .long 0x644d5241
    .long 0
entry:
#if EXPECT_ADDRESS
    adr x2, .Limage
    ldr x3, =EXPECT_ADDRESS
    cmp x2, x3
    b.ne wait
#endif
#if EXPECT_EL1
    mrs x2, CurrentEL
    cmp x2, #4
    b.ne wait
#endif
#if EXPECT_FDT
    cbz x0, wait
    ldr w2, [x0]
    ldr w3, =0xedfe0dd0
    cmp w2, w3
    b.ne wait
#endif
    movz x0, #8
    movk x0, #0x8400, lsl #16
    hvc #0
wait:
    b wait
    .ltorg
    .balign 4096
