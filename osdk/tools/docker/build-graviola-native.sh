#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

prefix=${1:?expected installation prefix}
: "${TMPDIR:=/tmp}"
work=$(mktemp -d "$TMPDIR/graviola-native.XXXXXX")
stuff=https://raw.githubusercontent.com/laputa-systems/stuff/87578306a9602ae417330b136045e2de362fc036/docker/musl
jobs=2
target=$(rustc --print host-tuple)
export CARGO_HOME="$work/cargo-home" PKG_CONFIG_PATH="$prefix/lib/pkgconfig"

fetch() {
    curl -fsSL --retry 3 -o "$3" "$1" </dev/null
    printf '%s  %s\n' "$2" "$3" | sha256sum -c -
}

apply_patches() {
    while read -r name sum; do
        fetch "$stuff/$2/$name.patch" "$sum" "$work/$2-$name.patch"
        patch --batch --forward -p1 -d "$1" -i "$work/$2-$name.patch" </dev/null
    done
}

mkdir "$work/rustls-ffi"
fetch https://static.crates.io/crates/rustls-ffi/rustls-ffi-0.15.7.crate \
    5caaf00113ba0819fba5a07cb6d68dee02c836f55a99789500939239c9953e5d "$work/rustls-ffi.crate"
tar -xzf "$work/rustls-ffi.crate" -C "$work/rustls-ffi" --strip-components=1
apply_patches "$work/rustls-ffi" rustls <<'EOF'
0001-graviola-provider 075fbd023017323c602d28abb1ae40a61fb6bf63d1f62b8cf4e638745e46dc5c
0002-rustls-delegated-verifier 3b7e34ee8717367c6d5087555419620016499eea94dbb3597b741becf9e49851
0003-client-config-clone 63ada31eabbe3fd54d932ac5431022282da87fea99030e8290b34fa4c87f6001
0004-graviola-streaming-sha256 431eab49db1148e827c888ec6e3a5698781ef31eec627a9ee46b8d6c74769533
EOF
cd "$work/rustls-ffi"
cargo tree --locked --no-default-features --features graviola --target "$target" \
    -e normal --prefix none --format '{p}' > "$work/rustls-tree"
if awk '$1 ~ /^(aws-lc-rs|aws-lc-sys|ring|openssl|openssl-sys|native-tls)$/ { print; found = 1 } END { exit !found }' "$work/rustls-tree"; then
    echo 'rustls-ffi depends on a crypto provider other than Graviola' >&2
    exit 1
fi
RUSTFLAGS="--print native-static-libs -Zstaticlib-rename-internal-symbols" cargo build --locked --release --no-default-features --features graviola \
    --target "$target" --jobs "$jobs" > "$work/rustls-build.log" 2>&1 || { cat "$work/rustls-build.log" >&2; exit 1; }
native_libs=$(awk '/native-static-libs:/ { sub(/^.*native-static-libs: /, ""); libs = $0 } END { print libs }' "$work/rustls-build.log")
test -n "$native_libs"
mkdir -p "$prefix/include" "$prefix/lib/pkgconfig"
cat src/rustls.h src/rustls_graviola.h > "$prefix/include/rustls.h"
install -m644 "target/$target/release/librustls_ffi.a" "$prefix/lib/librustls.a"
cat > "$prefix/lib/pkgconfig/rustls.pc" <<EOF
prefix=$prefix
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: rustls
Description: rustls-ffi with the Graviola crypto provider
Version: 0.15.7
Cflags: -I\${includedir}
Libs: -L\${libdir} -lrustls $native_libs
EOF

mkdir "$work/curl"
fetch https://curl.se/download/curl-8.23.0.tar.xz \
    8dadd7d2536a314f982ad05a651b713f426bf7d02cc2c76cffb9796f2218e6c5 "$work/curl.tar.xz"
tar -xJf "$work/curl.tar.xz" -C "$work/curl" --strip-components=1
apply_patches "$work/curl" curl <<'EOF'
0001-rustls-capath bc0930aa464cdc98679252a21e7162b2fb1ed41a0baff45fa0b20f0d11229920
0002-rustls-capath-parse-errors 6af0346c2ca580e6c5c9bfe1c12b3048b90faa9de325949ec1d8717edf3a827d
0003-rustls-public-key-pins 2b710d4f63d6b49e40d8e1c2df0f5c1b0c8b7120a82393fe070279cf96b1e1ee
0004-rustls-session-cache dc046fe58cbb0f9831c165a3c0004cde2985fbf58dbf974bd9b49823ed51627e
0005-rustls-graviola-streaming-sha256 242f350701c494e1cd1028647cf33be61627bef89622c812f5acf3633ed5aa7d
EOF
cd "$work/curl"
./configure --prefix="$prefix" --disable-shared --enable-static --with-pic \
    --with-rustls="$prefix" --with-nghttp2 --with-zlib \
    --without-brotli --without-zstd --without-libpsl --without-libidn2 --without-libssh2 \
    --disable-ldap --disable-docs \
    --with-ca-bundle=/etc/ssl/certs/ca-certificates.crt --with-ca-path=/etc/ssl/certs
make -j"$jobs"
make install
test "$("$prefix/bin/curl-config" --ssl-backends)" = Rustls
curl_features=$("$prefix/bin/curl-config" --features)
case "$curl_features" in
    *HTTP2*) ;;
    *) echo 'libcurl lacks HTTP/2 support' >&2; exit 1 ;;
esac

mkdir "$work/libssh2"
fetch https://codeload.github.com/laputa-systems/libssh2/tar.gz/891fed4e00b47940f63b9703dc715cab315aa3f4 \
    6bff80327c89ecd68990c34150dbcb388afaa2191938e18be0e2d5eddf0bae1f "$work/libssh2.tar.gz"
tar -xzf "$work/libssh2.tar.gz" -C "$work/libssh2" --strip-components=1
RUSTFLAGS=-Zstaticlib-rename-internal-symbols cargo build --locked --release --target "$target" --jobs "$jobs" \
    --manifest-path "$work/libssh2/graviola-bridge/Cargo.toml" --target-dir "$work/libssh2-bridge"
cmake -S "$work/libssh2" -B "$work/libssh2-build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    -DCRYPTO_BACKEND=Graviola \
    -DGRAVIOLA_BRIDGE_LIBRARY="$work/libssh2-bridge/$target/release/libgraviola_ssh2_bridge.a" \
    -DBUILD_STATIC_LIBS=ON \
    -DBUILD_SHARED_LIBS=OFF \
    -DBUILD_EXAMPLES=OFF \
    -DBUILD_TESTING=OFF
cmake --build "$work/libssh2-build" --parallel "$jobs"
cmake --install "$work/libssh2-build"

mkdir "$work/libgit2"
gcc_s=$(cc -print-file-name=libgcc_s.so)
test -e "$gcc_s"
fetch https://codeload.github.com/laputa-systems/libgit2/tar.gz/2d3712b1645f20bf50ea5bb03b4f07679bc5ef05 \
    5dcb3b9604cf326ae46f395ec4f5fa2b7dafaa3eddcdff896fa63344a778fb01 "$work/libgit2.tar.gz"
tar -xzf "$work/libgit2.tar.gz" -C "$work/libgit2" --strip-components=1
cmake -S "$work/libgit2" -B "$work/libgit2-build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    -DCMAKE_LIBRARY_PATH="${gcc_s%/*}" \
    -DBUILD_SHARED_LIBS=OFF \
    -DBUILD_TESTS=OFF \
    -DBUILD_CLI=OFF \
    -DBUILD_EXAMPLES=OFF \
    -DUSE_HTTPS=Rustls-Graviola \
    -DUSE_SHA256=Rustls-Graviola \
    -DUSE_SSH=libssh2 \
    -DUSE_NTLMCLIENT=OFF \
    -DUSE_BUNDLED_ZLIB=OFF \
    -DEXPERIMENTAL_SHA256=OFF
awk -F= '$1 ~ /^HAVE_LIBSSH2_MEMORY_CREDENTIALS:/ && $2 == "1" { found = 1 } END { exit !found }' \
    "$work/libgit2-build/CMakeCache.txt"
cmake --build "$work/libgit2-build" --parallel "$jobs"
cmake --install "$work/libgit2-build"

pkg-config --static --libs libcurl libgit2 > "$work/link-flags"
for library in -lcurl -lrustls -lgit2 -lssh2 -lgraviola_ssh2_bridge; do
    grep -qF -- "$library" "$work/link-flags"
done
if grep -E -e '-l(ssl|crypto|tls|gnutls|mbedtls|mbedcrypto)([[:space:]]|$)' "$work/link-flags"; then
    echo 'the native TLS closure links a crypto provider other than Graviola' >&2
    exit 1
fi
cd /
rm -rf "$work"
