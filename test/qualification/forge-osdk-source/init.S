.global _start
.text
_start:
    mov $39,%eax                     # getpid
    syscall
    cmp $1,%eax
    jne fail
    mov $2,%eax                      # open("/dev/console", O_WRONLY, 0)
    lea console(%rip),%rdi
    mov $1,%esi
    xor %edx,%edx
    syscall
    test %rax,%rax
    js fail
    mov %eax,%edi
    mov $1,%eax                      # write(console, marker, marker_len)
    lea marker(%rip),%rsi
    mov $marker_len,%edx
    syscall
    cmp $marker_len,%rax
    jne fail
    mov $169,%eax                    # reboot(POWER_OFF)
    mov $0xfee1dead,%edi
    mov $0x28121969,%esi
    mov $0x4321fedc,%edx
    xor %r10d,%r10d
    syscall
fail:
    mov $60,%eax                     # exit(97) if any check or poweroff fails
    mov $97,%edi
    syscall
    ud2
.section .rodata
console: .asciz "/dev/console"
marker: .ascii "ASTERINAS_PVH_INIT_PID1_OK\n"
.set marker_len, .-marker
.section .note.GNU-stack,"",@progbits
