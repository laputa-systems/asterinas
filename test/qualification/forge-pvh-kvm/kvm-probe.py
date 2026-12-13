import ctypes
import fcntl
import json
import mmap
import os
import struct

KVMIO = 0xAE


def io(nr: int) -> int:
    return (KVMIO << 8) | nr


def iow(nr: int, size: int) -> int:
    return (1 << 30) | (size << 16) | (KVMIO << 8) | nr


def ior(nr: int, size: int) -> int:
    return (2 << 30) | (size << 16) | (KVMIO << 8) | nr


GET_API_VERSION, CREATE_VM, GET_VCPU_MMAP_SIZE = io(0x00), io(0x01), io(0x04)
CREATE_VCPU, RUN = io(0x41), io(0x80)
SET_USER_MEMORY_REGION = iow(0x46, 32)
GET_REGS, SET_REGS = ior(0x81, 144), iow(0x82, 144)
GET_SREGS, SET_SREGS = ior(0x83, 312), iow(0x84, 312)
EXIT_IO, EXIT_HLT = 2, 5
GUEST_CODE = bytes.fromhex("b042e610f4")
CODE_ADDR, MEMORY_SIZE, PORT, VALUE = 0x1000, 0x10000, 0x10, 0x42

kvm = os.open("/dev/kvm", os.O_RDWR | os.O_CLOEXEC)
api = fcntl.ioctl(kvm, GET_API_VERSION, 0)
vm = fcntl.ioctl(kvm, CREATE_VM, 0)
memory = mmap.mmap(-1, MEMORY_SIZE, mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS)
memory[CODE_ADDR:CODE_ADDR + len(GUEST_CODE)] = GUEST_CODE
host_address = ctypes.addressof(ctypes.c_char.from_buffer(memory))
fcntl.ioctl(vm, SET_USER_MEMORY_REGION, struct.pack("<IIQQQ", 0, 0, 0, MEMORY_SIZE, host_address))
vcpu = fcntl.ioctl(vm, CREATE_VCPU, 0)
run_size = fcntl.ioctl(kvm, GET_VCPU_MMAP_SIZE, 0)
run = mmap.mmap(vcpu, run_size, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE)
sregs = bytearray(312)
fcntl.ioctl(vcpu, GET_SREGS, sregs, True)
struct.pack_into("<Q", sregs, 0, 0)
struct.pack_into("<H", sregs, 12, 0)
fcntl.ioctl(vcpu, SET_SREGS, bytes(sregs))
regs = bytearray(144)
fcntl.ioctl(vcpu, GET_REGS, regs, True)
struct.pack_into("<QQ", regs, 16 * 8, CODE_ADDR, 0x2)
fcntl.ioctl(vcpu, SET_REGS, bytes(regs))
exits: list[dict[str, object]] = []
for _ in range(2):
    fcntl.ioctl(vcpu, RUN, 0)
    reason = struct.unpack_from("<I", run, 8)[0]
    if reason == EXIT_IO:
        direction, size, port, count, data_offset = struct.unpack_from("<BBHIQ", run, 32)
        exits.append({"reason": "KVM_EXIT_IO", "direction": "out" if direction == 1 else "in",
                      "size": size, "port": port, "count": count, "value": run[data_offset]})
    else:
        exits.append({"reason": "KVM_EXIT_HLT" if reason == EXIT_HLT else reason})
fcntl.ioctl(vcpu, GET_REGS, regs, True)
rip = struct.unpack_from("<Q", regs, 16 * 8)[0]
expected = [{"reason": "KVM_EXIT_IO", "direction": "out", "size": 1, "port": PORT, "count": 1, "value": VALUE},
            {"reason": "KVM_EXIT_HLT"}]
result = {"api_version": api, "vm_fd": vm, "vcpu_fd": vcpu, "exits": exits,
          "final_rip": hex(rip), "pass": api == 12 and exits == expected and rip == CODE_ADDR + len(GUEST_CODE)}
print(json.dumps(result, sort_keys=True))
raise SystemExit(0 if result["pass"] else 1)