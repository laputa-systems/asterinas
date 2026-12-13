#!/bin/bash
set -euo pipefail
crate=$1 cap=$2 out=$3 mode=$4
plugin=/mnt/plugin/librustc_codegen_forge.so
cx=${5:-}
bx=${6:-}
source_crate=$crate
case "$crate" in
 core) cap_sha=a4206872de7c829f95aa5f855f8d92bc5162b83a6debc468f7db22f22e8bbf04; [[ -z $cx ]];;
 alloc) cap_sha=5a820f99e6c99c91ce6d0052e6b8b9c6ec80491aaedc40c541f9d62416d98cca; [[ -f $cx && -f $bx ]];;
 compiler_builtins)
  cap_sha=d9ed689e39209f1c6d0731889295e0f33848e631339490673fb762ca1a5996c2
  source_crate=compiler-builtins/compiler-builtins
  [[ $mode == metadata-only && -f $cx && -z $bx ]];;
 *) exit 2;;
esac
[[ ! -e $out ]]
printf '%s  %s\n' "$cap_sha" "$cap/argv.nul" | sha256sum -c -
IFS= read -r cwd < "$cap/cwd"
test "$cwd" = "/work/tc09/lib/rustlib/src/rust/library/$source_crate"
mapfile -d '' argv < "$cap/argv.nul"
test "${argv[0]}" = /work/tc09/bin/rustc
test "$("${argv[0]}" -vV | sed -n 's/^commit-hash: //p')" = 5b7b37aefcb5b2fba3c2392bc9065b9e4602d494
previous= dirs=0 emits=0 sources=0 externs=0
deps=()
for i in "${!argv[@]}"; do
    a=${argv[$i]}
    case "$previous:$a" in
       --out-dir:*) argv[$i]=$out; ((++dirs));;
       *:--emit=dep-info,metadata,link)
           emit="metadata=$out/lib$crate.rmeta"
           [[ $crate == compiler_builtins ]] || emit="$emit,link=$out/lib$crate.rlib"
           argv[$i]="--emit=$emit"; ((++emits));;
       *:"$cwd/src/lib.rs") ((++sources));;
       *:--out-dir=*|*:--emit=*|*:-Zcodegen-backend=*|*:-Cincremental=*|*:incremental=*|*:lto=*|*:-Clto=*) exit 98;;
       --extern:priv:compiler_builtins=*.rmeta) argv[$i]="priv:compiler_builtins=$bx"; deps+=("$bx"); ((++externs));;
       --extern:core=*.rmeta) argv[$i]="core=$cx"; deps+=("$cx"); ((++externs));;
       --extern:*) echo "unapproved dependency: $a" >&2; exit 98;;
    esac
    previous=$a
done
((dirs == 1 && emits == 1 && sources == 1))
case "$crate" in core) ((externs == 0));; alloc) ((externs == 2));; compiler_builtins) ((externs == 1));; esac
case "$mode" in
 forge)
  printf '%s %s\n' 6e2e2933ee9f9df7cbc2df23570e0d97a85478ba3f1c6bca174761f8ee555dbb "$plugin" | sha256sum -c -
  argv+=("-Zcodegen-backend=$plugin"); deps+=("$plugin");;
 llvm-control|metadata-only) :;;
 *) exit 2;;
esac
mkdir "$out"
sha256sum "$cap/argv.nul" "$cwd/src/lib.rs" "${deps[@]}" >"$out/inputs.sha256"
printf '%s\0' "${argv[@]}" >"$out/replay-argv.nul"
out_dir=$(cat "$cap/out-dir")
cd "$cwd"
exec env -i PATH=/work/tc09/bin:/usr/bin:/bin LD_LIBRARY_PATH=/work/tc09/lib \
    OUT_DIR="$out_dir" FORGE_EXPERIMENTAL_X86_NONE=1 FORGE_NO_LLVM_FALLBACK=1 \
    "${argv[@]}" >"$out/stdout" 2>"$out/stderr"
