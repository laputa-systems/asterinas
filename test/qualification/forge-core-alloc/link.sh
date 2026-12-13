#!/usr/bin/env bash
# Exact six-input executable qualification. Extra input is allowed only as the
# negative control, where LLD must report it and the audit must refuse it.
set -euo pipefail
export LC_ALL=C
fail() { echo "core/alloc qualification: $*" >&2; exit 1; }
[[ $# == 10 || $# == 11 ]] || fail 'usage: MODE PINNED_LLD EXPECTED_INPUTS START WITNESS ALLOCATOR CORE ALLOC MEMORY FRESH_OUT [LLVM_COMPETITOR_FOR_NEGATIVE]'
mode=$1
lld=$(realpath "$2")
expected=$(realpath "$3")
shift 3
args=()
for x in "${@:1:6}"; do
    f=$(realpath "$x")
    [[ -f $f && $f =~ ^/[a-zA-Z0-9_./-]+$ ]] || fail "unsafe input path: $f"
    args+=("$f")
done
out=$7
competitor=${8:-}
case "$mode" in
 forge) [[ "${args[2]}" == *.o ]] || fail 'Forge allocator marker must be a native ELF object';;
 llvm-control) [[ "${args[2]}" == *.bc && -z $competitor ]] || fail 'LLVM control must use its own allocator bitcode';;
 *) fail 'unknown mode';;
esac
[[ $(sha256sum "$lld" | cut -d' ' -f1) == 60af7aeccb86fd2592997a17197ffd2d3f5e121a9d7953459d6825d0f70667e9 ]] || fail 'LLD pin mismatch'
manifest() {
    local i=0 item
    for item in start witness allocator core alloc memory; do
        printf '%s  %s\n' "$(sha256sum "${args[i]}" | cut -d' ' -f1)" "$item"
        ((++i))
    done
}
mkdir -m 700 "$out"
cd "$out"
manifest >inputs.sha256
cmp -s "$expected" inputs.sha256 || fail 'sealed input digest mismatch'
printf '%s\n' "${args[@]}" >expected-deps.txt

link() {
    local n=$1; shift
    "${RUST_LLD_LAUNCH:-$lld}" -flavor gnu -static --gc-sections --no-undefined --error-limit=0 \
        --dependency-file="$n.deps" --why-extract="$n.why" "-Map=$n.map" \
        -o "$n.elf" "$@" >"$n.link.log" 2>&1
}
read_deps() {
    awk 'NR == 1 { if ($1 !~ /:$/) exit 1; next } NF == 0 { exit } { print $1 }' "$1"
}
deps_match() { read_deps "$1" | cmp -s - expected-deps.txt; }

link verified "${args[@]}" || { cat verified.link.log >&2; exit 1; }
deps_match verified.deps || fail 'unexpected LLD dependency list'
[[ -z $(nm -u verified.elf) ]] || fail 'undefined runtime symbol'
readelf -lW verified.elf >headers.txt
if grep -Eq '^\s*(INTERP|DYNAMIC)\s' headers.txt; then fail 'dynamic loader found'; fi

core_symbol=$(nm -g --defined-only "${args[3]}" 2>/dev/null | awk '$3 ~ /Ipv4Addr11parse_ascii$/ {print $3}')
alloc_symbol=$(nm -g --defined-only "${args[4]}" 2>/dev/null | awk '$3 ~ /String15from_utf8_lossy$/ {print $3}')
check_owner() {
    local file=$1 name=$2
    [[ -n $name && $name != *$'\n'* ]] || fail 'missing or ambiguous map symbol'
    awk -v f="$file" -v key="(.text.$name)" \
        '$5 == f ":" key || (index($5, f "(") == 1 && index($5, "):" key) != 0) {n++} END {exit !(n == 1)}' verified.map ||
        fail "expected exactly one map owner for $name: $file"
}
check_owner "${args[3]}" "$core_symbol"
check_owner "${args[4]}" "$alloc_symbol"
for sym in memcpy memset memcmp strlen; do check_owner "${args[5]}" "$sym"; done
marker=$(nm -g --defined-only verified.elf | awk '$3 ~ /__rust_no_alloc_shim_is_unstable_v2$/ {print $3}')
if [[ $mode == forge ]]; then check_owner "${args[2]}" "$marker"; fi

run() {
    local name=$1 expected_status=$2 rc=0; shift 2
    timeout -k 2 10 ./verified.elf "$@" || rc=$?
    printf '%s\t%s\n' "$name" "$rc" >>exit.tsv
    [[ $rc == "$expected_status" ]] || fail "$name exit $rc (wanted $expected_status)"
}
run success 0 198.51.100.17
run missing-argv 41
run invalid-ip 42 198.51.100.999
run wrong-address 43 198.51.100.18

miss() {
    local slot=$1 name=$2 symptom=$3
    local omitted=("${args[@]}")
    unset "omitted[$slot]"
    if link "$name" "${omitted[@]}"; then fail "$name linked without necessary input"; fi
    grep -Eq "$symptom" "$name.link.log" || fail "$name failed for an unrelated reason"
    test ! -e "$name.elf"
}
miss 3 missing-core 'undefined symbol: .*Ipv4Addr.*parse_ascii'
miss 4 missing-alloc 'undefined symbol: .*String.*from_utf8_lossy'
miss 5 missing-memory 'undefined symbol: (strlen|memcmp|memcpy|memset)$'
miss 2 missing-allocator 'undefined symbol: .*__rust_no_alloc_shim_is_unstable_v2'

if [[ -n $competitor ]]; then
    competitor=$(realpath "$competitor")
    [[ -f $competitor && $competitor =~ ^/[a-zA-Z0-9_./-]+$ ]] || fail 'bad competing archive'
    link competing-llvm "${args[@]}" "$competitor" || fail 'competing LLVM archive did not give a link for the negative control'
    grep -Fq "$competitor" competing-llvm.deps || fail 'LLD did not report the competitor'
    if deps_match competing-llvm.deps; then fail 'unapproved competing LLVM archive passed'; fi
    sha256sum "$competitor" >rejected-competitor.sha256
fi
manifest | cmp -s - inputs.sha256 || fail 'an input changed during qualification'
sha256sum verified.elf
