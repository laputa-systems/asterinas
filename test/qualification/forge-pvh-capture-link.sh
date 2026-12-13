#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Use as -Clinker for the single opt-in x86-64 direct-PVH guest link.
set -eu
export LC_ALL=C
: "${PVH_CAPTURE:?fresh absolute capture directory}" "${PVH_RUST_LLD:?absolute pinned rust-lld}"
case "$PVH_CAPTURE:$PVH_RUST_LLD" in /*:/*) ;; *) exit 2;; esac
sha() { sha256sum -- "$1" | cut -d ' ' -f 1; }
die() { printf 'PVH linker capture: %s\n' "$*" >&2; exit 2; }
stock=0846208dbcb73062d5a47114af46a54734e74fedca78f608459d0604fcbd2036
lld=60af7aeccb86fd2592997a17197ffd2d3f5e121a9d7953459d6825d0f70667e9
linker=$(realpath "$PVH_RUST_LLD")
[ "$(sha "$linker")" = "$lld" ] || die 'not the pinned Nov 9 musl rust-lld'
case "${1:-}:${2:-}" in -flavor:gnu) ;; *) die 'not the GNU rust-lld driver';; esac
for arg do
    case "$arg" in
        ''|*[!a-zA-Z0-9_./=+-]*|-l*|--whole-archive|--start-lib|--reproduce*|--dependency-file*|-Map*|--Map*|--why-extract*) die "unmodeled argument: $arg";;
    esac
done
[ -f x86_64.ld ] && [ "$(sha x86_64.ld)" = 515b7f1d1943e7d8b9eb59b5194c02023bce5c9e021865ddf3ab6815327c833c ] ||
    die 'unexpected generated OSDK linker script'
if grep -Eq '\b(INCLUDE|INPUT|GROUP|SEARCH_DIR)\b' x86_64.ld; then die 'link script can introduce extra inputs'; fi
umask 077
mkdir -- "$PVH_CAPTURE" || die 'capture must be fresh'
dir=$(realpath "$PVH_CAPTURE")
printf '%s\0' "$@" >"$dir/original.argv.nul"
printf '%s\n' "$PWD" >"$dir/cwd"
printf '%s\n' "$linker" >"$dir/linker"
printf '%s\n' "$PATH" >"$dir/PATH"
printf '%s\n' "${LD_LIBRARY_PATH:-}" >"$dir/LD_LIBRARY_PATH"
sha256sum -- "$linker" "$(realpath x86_64.ld)" >"$dir/inputs.sha256"
n=0 out= next=no archive=
for arg do
    if [ "$next" = yes ]; then
        [ -z "$out" ] || die 'multiple output arguments'
        out=$arg next=no
        printf '%s\n' @OUTPUT@ >>"$dir/args"
        continue
    fi
    case "$arg" in
        -o) next=yes;;
        -Tx86_64.ld) n=$((n+1));;
        -T*) die 'unexpected linker script';;
        /*.o)
            number=$(wc -l <"$dir/args" 2>/dev/null || echo 0)
            copy="$dir/transient-$number.o"
            cp -- "$arg" "$copy"
            arg=$copy
            sha256sum -- "$copy" >>"$dir/inputs.sha256";;
        /*.rlib|/*.a)
            input=$(realpath "$arg")
            sha256sum -- "$input" >>"$dir/inputs.sha256"
            case "$arg" in */libcompiler_builtins-*.rlib)
                [ -z "$archive" ] && [ "$(sha "$input")" = "$stock" ] ||
                    die 'not a unique exact stock Nov 9 runtime'
                archive=$input
                printf '%s\n' @RUNTIME@ >>"$dir/args"
                continue;;
            esac
            arg=$input;;
    esac
    printf '%s\n' "$arg" >>"$dir/args"
done
[ "$n" -eq 1 ] && [ -n "$archive" ] && [ -n "$out" ] && [ "$next" = no ] || die 'incomplete PVH link'
printf '%s\n' "$archive" >"$dir/stock-runtime"
sha256sum -- "$dir"/original.argv.nul "$dir"/args "$dir"/cwd "$dir"/linker "$dir"/PATH "$dir"/LD_LIBRARY_PATH "$dir"/stock-runtime >>"$dir/inputs.sha256"
sha "$dir/inputs.sha256" >"$dir/manifest.digest"
exec env -i LC_ALL=C PATH="$PATH" LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}" "$linker" "$@"
