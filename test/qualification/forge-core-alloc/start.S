.text
.globl _start
.type _start,@function
_start:
    movq (%rsp), %rdi
    movq 16(%rsp), %rsi
    andq $-16, %rsp
    call forge_core_alloc_witness
    movl %eax, %edi
.globl exit_with
.type exit_with,@function
exit_with:
    movl $60, %eax
    syscall
    ud2
.section .note.GNU-stack,"",@progbits
