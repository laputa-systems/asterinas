#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
# Opt-in Firecracker input for the x86-64 Linux PVH qualification host.
set -eu
umask 077
fail() { printf 'setup-firecracker: %s\n' "$*" >&2; exit 1; }
[ "$#" -eq 2 ] || fail 'usage: sh setup-firecracker.sh ABS_BUILDLIB_CHECKOUT ABS_PRIVATE_CACHE'
[ "$(uname -s):$(uname -m)" = Linux:x86_64 ] || fail 'requires Linux x86-64'
case "$1:$2" in /*:/*) ;; *) fail 'both paths must be absolute';; esac
builder=$(cd "$1" && pwd -P)
mkdir -p "$2"
cache=$(cd "$2" && pwd -P)
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
buildlib_rev=c7f060e8352fee25a262134ee8f0d3d50e29f7b9
[ "$(git -C "$builder" rev-parse HEAD)" = "$buildlib_rev" ] || fail "expected Buildlib $buildlib_rev"
[ -z "$(git -C "$builder" status --porcelain)" ] || fail 'Buildlib checkout must be clean'
unset PYTHONHOME PYTHONPATH
export BUILDLIB_CACHE="$cache/bootstrap-cache"
export BUILDLIB_SRC="$builder/src"
exe=$(sh "$builder/bootstrap/buildlib-run" -- - "$here/firecracker.sources.lock.json" "$cache" <<'PY'
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from buildlib.archive import extract
from buildlib.locks import fetch_input, load_sources

pin = load_sources(Path(sys.argv[1])).get("firecracker-linux-x86_64")
root = Path(sys.argv[2])
archive = root / "sources" / pin.sha256 / "firecracker.tgz"
archive.parent.mkdir(parents=True, exist_ok=True)
fetch_input(pin, archive)
parent = root / "installed"
parent.mkdir(exist_ok=True)
payload = parent / pin.sha256
member = Path(f"release-v{pin.version}-x86_64") / f"firecracker-v{pin.version}-x86_64"
if not payload.exists():
    with TemporaryDirectory(dir=parent) as tmp:
        staging = Path(tmp) / "payload"
        staging.mkdir()
        extract(archive, staging)
        try:
            staging.rename(payload)
        except FileExistsError:
            pass
exe = payload / member
if not exe.is_file() or exe.is_symlink() or not exe.resolve().is_relative_to(root):
    sys.exit("missing expected regular Firecracker archive member")
print(exe)
PY
)
[ -x "$exe" ] || fail 'Firecracker archive member is not executable'
expected=b33f46cd6d88834cf6a4f8d184f08f219809c636236bffd286d233a60602a2ba
actual=$(sha256sum "$exe")
[ "${actual%% *}" = "$expected" ] || fail 'Firecracker binary SHA-256 mismatch'
LC_ALL=C readelf -hW "$exe" | grep -q 'Advanced Micro Devices X86-64' || fail 'wrong Firecracker architecture'
program_headers=$(LC_ALL=C readelf -lW "$exe")
dynamic=$(LC_ALL=C readelf -dW "$exe")
if printf '%s\n' "$program_headers" | grep -q '^[[:space:]]*INTERP[[:space:]]'; then fail 'unexpected ELF interpreter'; fi
if printf '%s\n' "$dynamic" | grep -q '(NEEDED)'; then fail 'unexpected ELF dynamic dependency'; fi
output=$("$exe" --version)
version=$(printf '%s\n' "$output" | sed -n '1p')
[ "$version" = 'Firecracker v1.18.0' ] || fail 'unexpected Firecracker version'
printf '%s\n' "$exe"
