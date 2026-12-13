#!/bin/sh
# Exact reviewed metadata-only carrier. This is not a compiler_builtins build.
set -eu
export LC_ALL=C
expected=e8e848e84f64c74ac120226668a1b18d625bc1b21bac3077a8c2caa6fa7a7d32
[ "$#" -eq 2 ] || { echo 'usage: INPUT_PAIRED_BUILTINS_RMETA FRESH_OUTPUT_DIR' >&2; exit 2; }
input=$(realpath "$1")
[ "$(sha256sum "$input" | cut -d' ' -f1)" = "$expected" ] || { echo 'unexpected paired rmeta SHA-256' >&2; exit 2; }
mkdir -m 700 "$2"
cd "$2"
objcopy -I binary -O elf64-x86-64 -B i386:x86-64 \
    --rename-section .data=.rmeta,readonly,contents,exclude --strip-all "$input" lib.rmeta
objcopy --dump-section .rmeta=roundtrip.rmeta lib.rmeta copy.o
cmp "$input" roundtrip.rmeta
[ -z "$(nm -g lib.rmeta 2>/dev/null)" ]
readelf -hSW lib.rmeta >carrier.txt
grep -E '^ *Machine: .*X86-64' carrier.txt >/dev/null
grep -E '^ *Type: *REL ' carrier.txt >/dev/null
grep -E '\.rmeta +PROGBITS.* E ' carrier.txt >/dev/null
[ "$(grep -Ec '^ *\[ *[0-9]+\] ' carrier.txt)" -eq 3 ]
name=libcompiler_builtins-ec5498c06180fc36.rlib
ar crD "$name" lib.rmeta
[ "$(ar t "$name")" = lib.rmeta ]
ar p "$name" lib.rmeta | cmp - lib.rmeta
sha256sum "$name"
