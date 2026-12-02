#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

work=/tmp/osdk-rust-producers
mkdir -p "$work/cargo" "$work/before" "$work/after"
rustup show active-toolchain > "$work/before/active"
rustup show profile > "$work/before/profile"
rustup component list --installed > "$work/before/components"
rustup target list --installed > "$work/before/targets"
rustup which cargo > "$work/before/cargo-path"
rustc -vV > "$work/before/rustc-version"
cargo -Vv > "$work/before/cargo-full"
rustup -V > "$work/before/rustup-version"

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
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$work/target"}
case "$CARGO_TARGET_DIR" in
    /*) ;;
    *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;;
esac
export CARGO_TARGET_DIR
target=$(rustc --print host-tuple)
(cd "$work/cargo" && CARGO_HOME="$work/cargo-home" cargo build --locked --release --jobs 1 --target "$target" --bin cargo --features vendored-libgit2)
install -m755 "$CARGO_TARGET_DIR/$target/release/cargo" "$work/cargo-candidate"
unset CFG_RELEASE CFG_RELEASE_CHANNEL

rustup_version=$(awk 'NR == 1 && $1 == "rustup" {print $2}' "$work/before/rustup-version")
rustup_revision=$(awk 'NR == 1 && $1 == "rustup" {sub(/^\(/, "", $3); print $3}' "$work/before/rustup-version")
test -n "$rustup_version"
test -n "$rustup_revision"
git clone --depth 1 --branch "$rustup_version" https://github.com/rust-lang/rustup.git "$work/rustup"
rustup_checkout=$(git -C "$work/rustup" rev-parse --short="${#rustup_revision}" HEAD)
test "$rustup_checkout" = "$rustup_revision"
(cd "$work/rustup" && CARGO_HOME="$work/cargo-home" cargo build --locked --release --jobs 1 --target "$target" --bin rustup-init)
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
awk '/ssl:LibreSSL\// { found = 1 } END { exit !found }' "$work/after/cargo-full"
rustup -V > "$work/after/rustup-version"
for phase in before after; do
    awk '/^(cargo |release:|commit-hash:|commit-date:|host:)/' "$work/$phase/cargo-full" > "$work/$phase/cargo-version"
done
for file in active profile components targets cargo-path rustc-version cargo-version rustup-version; do
    diff -u "$work/before/$file" "$work/after/$file"
done
for binary in "$cargo_path" /root/.cargo/bin/rustup; do
    libraries=$(ldd "$binary")
    case "$libraries" in
        *libssl.so*|*libcrypto.so*) printf 'unexpected OpenSSL dependency: %s\n' "$binary" >&2; exit 1 ;;
    esac
done
rm -rf "$work"
