#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

native=${1:?expected the Graviola native library prefix}
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
work=/tmp/osdk-rust-producers
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_fork=https://github.com/laputa-systems/rustup.git
rustup_fork_revision=c162cc6c769c10a16ecd1d803de378bc614a1acf
ssh2_rs_revision=a28a636341453f76fec15439a3fd4af887998899
ssh2_rs_sha256=94fa81ffb1fc35af08b31f0c65f2f68123f517acb234192b1ce23b92747fa0ce
cargo_udeps_version=0.1.61
cargo_udeps_sha256=8a7585dcd1017057d7be57f4ab419f8d0c0b6f940c46419c2a07e4d1c64d67ba

export PKG_CONFIG_PATH="$native/lib/pkgconfig"
export PATH="$native/bin:$PATH"
export LIBCURL_STATIC=1 LIBGIT2_NO_VENDOR=1 LIBGIT2_STATIC=1 LIBSSH2_SYS_USE_PKG_CONFIG=1 LIBSSH2_STATIC=1

fetch() {
    curl -fsSL --retry 3 -o "$3" "$1" </dev/null
    printf '%s  %s\n' "$2" "$3" | sha256sum -c -
}

locked_checksum() {
    awk -v name="$2" '
        /^\[\[package\]\]$/ { in_package = 0 }
        /^name = / { in_package = ($3 == "\"" name "\"") }
        in_package && /^version = / { gsub(/"/, "", $3); version = $3 }
        in_package && /^checksum = / { gsub(/"/, "", $3); rows++; print version, $3 }
        END { exit rows != 1 }
    ' "$1"
}

unpack_locked_crate() {
    crate=$(locked_checksum "$1" "$2")
    version=${crate% *}
    mkdir -p "$3"
    fetch "https://static.crates.io/crates/$2/$2-$version.crate" "${crate#* }" "$work/$2-$version.crate"
    tar -xzf "$work/$2-$version.crate" -C "$3" --strip-components=1
}

disable_default_features() {
    awk -v section="[dependencies.$2]" -v features="$3" '
        { print }
        $0 == section {
            found++
            print "default-features = false"
            if (features != "") print "features = " features
        }
        END { exit found != 1 }
    ' "$1" > "$1.graviola"
    mv "$1.graviola" "$1"
}

locked_registry_packages() {
    packages=$(awk '
        /^\[\[package\]\]$/ { if (source != "") print name, version, source; name = version = source = "" }
        /^name = / { name = $3 }
        /^version = / { version = $3 }
        /^source = / { source = $3 }
        END { if (source != "") print name, version, source }
    ' "$1")
    printf '%s\n' "$packages" | sort
}

resolve_patched_lock() {
    locked_registry_packages "$1/Cargo.lock" > "$work/lock-before"
    (cd "$1" && CARGO_HOME="$work/cargo-home" cargo update -p libssh2-sys --precise "$libssh2_sys_version")
    (cd "$1" && CARGO_HOME="$work/cargo-home" cargo fetch)
    locked_registry_packages "$1/Cargo.lock" > "$work/lock-after"
    comm -13 "$work/lock-before" "$work/lock-after" > "$work/lock-added"
    if [ -s "$work/lock-added" ]; then
        echo 'patching the TLS backends changed locked registry packages:' >&2
        cat "$work/lock-added" >&2
        exit 1
    fi
}

reject_foreign_tls() {
    workspace=$1
    shift
    tree=$(cd "$workspace" && CARGO_HOME="$work/cargo-home" cargo tree --locked --target "$target" -e normal --prefix none --format '{p}' "$@")
    if printf '%s\n' "$tree" | awk '$1 ~ /^(openssl|openssl-sys|openssl-src|aws-lc-rs|aws-lc-sys|ring|native-tls|boring|boring-sys)$/ { print; found = 1 } END { exit !found }'; then
        printf 'unexpected TLS provider in %s\n' "$workspace" >&2
        exit 1
    fi
}

patch_tls_crates() {
    unpack_locked_crate "$1/Cargo.lock" git2-curl "$work/patches/git2-curl"
    disable_default_features "$work/patches/git2-curl/Cargo.toml" curl ''
    unpack_locked_crate "$1/Cargo.lock" libgit2-sys "$work/patches/libgit2-sys"
    disable_default_features "$work/patches/libgit2-sys/Cargo.toml" libssh2-sys '["graviola"]'
}

rm -rf "$work"
mkdir -p "$work/cargo" "$work/before" "$work/after" "$work/patches"
target=$(rustc --print host-tuple)
rustup show active-toolchain > "$work/before/active"
rustup show profile > "$work/before/profile"
rustup component list --installed > "$work/before/components"
rustup target list --installed > "$work/before/targets"
rustup which cargo > "$work/before/cargo-path"
rustc -vV > "$work/before/rustc-version"
cargo -Vv > "$work/before/cargo-full"
rustup -V > "$work/before/rustup-version"

mkdir "$work/patches/ssh2-rs"
fetch "https://codeload.github.com/laputa-systems/ssh2-rs/tar.gz/$ssh2_rs_revision" "$ssh2_rs_sha256" "$work/ssh2-rs.tar.gz"
tar -xzf "$work/ssh2-rs.tar.gz" -C "$work/patches/ssh2-rs" --strip-components=1
libssh2_sys_version=$(awk -F'"' '/^version = / { print $2; exit }' "$work/patches/ssh2-rs/libssh2-sys/Cargo.toml")
test -n "$libssh2_sys_version"

cargo_revision=$(awk '/^commit-hash:/ {print $2}' "$work/before/cargo-full")
CFG_RELEASE=$(awk '/^release:/ {print $2}' "$work/before/cargo-full")
case "$CFG_RELEASE" in
    *-nightly*) CFG_RELEASE_CHANNEL=nightly ;;
    *-beta*) CFG_RELEASE_CHANNEL=beta ;;
    *) CFG_RELEASE_CHANNEL=stable ;;
esac
test -n "$cargo_revision"
test -n "$CFG_RELEASE"
export CFG_RELEASE CFG_RELEASE_CHANNEL

git -C "$work/cargo" init -q
git -C "$work/cargo" remote add origin https://github.com/rust-lang/cargo.git
git -C "$work/cargo" fetch --depth 1 origin "$cargo_revision"
git -C "$work/cargo" checkout --detach FETCH_HEAD
cargo_checkout=$(git -C "$work/cargo" rev-parse HEAD)
test "$cargo_checkout" = "$cargo_revision"
awk '/^commit-hash:/ {print $2; print substr($2,1,9)} /^commit-date:/ {print $2}' \
    "$work/before/cargo-full" > "$work/cargo/git-commit-info"
patch --batch --forward -p1 -d "$work/cargo" -i "$script_dir/cargo-graviola.patch"
patch_tls_crates "$work/cargo"
cat >> "$work/cargo/Cargo.toml" <<EOF

[patch.crates-io]
git2-curl = { path = "$work/patches/git2-curl" }
libgit2-sys = { path = "$work/patches/libgit2-sys" }
libssh2-sys = { path = "$work/patches/ssh2-rs/libssh2-sys" }
EOF
resolve_patched_lock "$work/cargo"
reject_foreign_tls "$work/cargo" -p cargo
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$work/target"}
case "$CARGO_TARGET_DIR" in
    /*) ;;
    *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;;
esac
export CARGO_TARGET_DIR
(cd "$work/cargo" && CARGO_HOME="$work/cargo-home" cargo build --locked --release --jobs 1 --target "$target" --bin cargo)
install -m755 "$CARGO_TARGET_DIR/$target/release/cargo" "$work/cargo-candidate"
unset CFG_RELEASE CFG_RELEASE_CHANNEL

rustup_version=$(awk 'NR == 1 && $1 == "rustup" {print $2}' "$work/before/rustup-version")
test -n "$rustup_version"
git -C "$work" init -q rustup
git -C "$work/rustup" fetch --depth 2 "$rustup_fork" "$rustup_fork_revision" "refs/tags/$rustup_version:refs/tags/$rustup_version"
git -C "$work/rustup" checkout -q --detach FETCH_HEAD
rustup_checkout=$(git -C "$work/rustup" rev-parse HEAD)
test "$rustup_checkout" = "$rustup_fork_revision"
git -C "$work/rustup" merge-base --is-ancestor "$rustup_version" HEAD
rustup_features=reqwest-rustls-graviola,no-self-update
reject_foreign_tls "$work/rustup" --no-default-features --features "$rustup_features"
(cd "$work/rustup" && CARGO_HOME="$work/cargo-home" cargo build --locked --release --jobs 1 --target "$target" --bin rustup-init --no-default-features --features "$rustup_features")
install -m755 "$CARGO_TARGET_DIR/$target/release/rustup-init" "$work/rustup-init"

"$work/rustup-init" -y --no-modify-path --default-toolchain none
cargo_path=$(cat "$work/before/cargo-path")
install -m755 "$work/cargo-candidate" "$cargo_path"
rustup show active-toolchain > "$work/after/active"
rustup show profile > "$work/after/profile"
rustup component list --installed > "$work/after/components"
rustup target list --installed > "$work/after/targets"
rustup which cargo > "$work/after/cargo-path"
rustc -vV > "$work/after/rustc-version"
cargo -Vv > "$work/after/cargo-full"
awk '
    /^libcurl: .*ssl:rustls-ffi\/[^ ]*\/graviola\)$/ { curl = 1 }
    /^libgit2: .* system\)$/ { git = 1 }
    /^ssl:/ { foreign = 1 }
    END { exit !curl || !git || foreign }
' "$work/after/cargo-full"
rustup -V > "$work/after/rustup-version"
awk -v version="$rustup_version" -v revision="$rustup_fork_revision" '
    NR == 1 {
        for (i = 3; i <= NF; i++) if ($i ~ /^\(/) commit = substr($i, 2)
        ok = $1 == "rustup" && $2 == version && length(commit) >= 7 && index(revision, commit) == 1
    }
    END { exit !ok }
' "$work/after/rustup-version"
for phase in before after; do
    awk '/^(cargo |release:|commit-hash:|commit-date:|host:)/' "$work/$phase/cargo-full" > "$work/$phase/cargo-version"
    sed 1d "$work/$phase/rustup-version" > "$work/$phase/rustup-info"
done
for file in active profile components targets cargo-path rustc-version cargo-version rustup-info; do
    diff -u "$work/before/$file" "$work/after/$file"
done

mkdir "$work/cargo-udeps"
fetch "https://static.crates.io/crates/cargo-udeps/cargo-udeps-$cargo_udeps_version.crate" "$cargo_udeps_sha256" "$work/cargo-udeps.crate"
tar -xzf "$work/cargo-udeps.crate" -C "$work/cargo-udeps" --strip-components=1
unpack_locked_crate "$work/cargo-udeps/Cargo.lock" cargo "$work/patches/cargo"
disable_default_features "$work/patches/cargo/Cargo.toml" curl ''
disable_default_features "$work/patches/cargo/Cargo.toml" curl-sys ''
disable_default_features "$work/patches/cargo/Cargo.toml" git2 '["ssh"]'
unpack_locked_crate "$work/cargo-udeps/Cargo.lock" crates-io "$work/patches/crates-io"
disable_default_features "$work/patches/crates-io/Cargo.toml" curl ''
rm -rf "$work/patches/git2-curl" "$work/patches/libgit2-sys"
patch_tls_crates "$work/cargo-udeps"
cat >> "$work/cargo-udeps/Cargo.toml" <<EOF

[patch.crates-io]
cargo = { path = "$work/patches/cargo" }
crates-io = { path = "$work/patches/crates-io" }
git2-curl = { path = "$work/patches/git2-curl" }
libgit2-sys = { path = "$work/patches/libgit2-sys" }
libssh2-sys = { path = "$work/patches/ssh2-rs/libssh2-sys" }
EOF
resolve_patched_lock "$work/cargo-udeps"
reject_foreign_tls "$work/cargo-udeps"
# Fat LTO internalizes std, so the copy of std bundled in librustls.a is linked again and its symbols collide.
CARGO_PROFILE_RELEASE_LTO=false CARGO_HOME="$work/cargo-home" cargo install --locked --jobs 2 --root "$cargo_home" --path "$work/cargo-udeps"

for binary in "$cargo_path" "$cargo_home/bin/rustup" "$cargo_home/bin/cargo-udeps"; do
    libraries=$(ldd "$binary")
    case "$libraries" in
        *libssl.so*|*libcrypto.so*) printf 'unexpected OpenSSL dependency: %s\n' "$binary" >&2; exit 1 ;;
    esac
done
rm -rf "$work"
