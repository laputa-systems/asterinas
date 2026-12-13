#!/usr/bin/env bash
# RUSTC_WRAPPER for the exact Nov 9 OSDK guest compile. Normal core/builtins
# compilation in this capture pass supplies LLVM-control metadata, not a
# native claim. We deliberately stop before alloc codegen in this pass.
set -euo pipefail
if (( $# >= 3 )) && [[ $2 == --crate-name && $3 =~ ^(core|alloc|compiler_builtins)$ ]]; then
    if printf '%s\n' "$@" | grep -Fx x86_64-unknown-none >/dev/null; then
        test "$1" = /work/tc09/bin/rustc
        capture_dir=$FORGE_SYSROOT_CAPTURE_DIR/$3
        mkdir "$capture_dir"
        printf '%s\0' "$@" >"$capture_dir/argv.nul"
        pwd >"$capture_dir/cwd"
        printenv OUT_DIR >"$capture_dir/out-dir" || printf '\n' >"$capture_dir/out-dir"
        printf 'captured OSDK guest argv for %s\n' "$3" >&2
        [[ $3 != alloc ]] || exit 99
    fi
fi
exec "$@"
