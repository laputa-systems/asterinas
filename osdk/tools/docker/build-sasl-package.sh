#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

source_version=$(dpkg-query -W -f '${source:Version}' libsasl2-2)
test -n "$source_version"
sed 's/^Types: deb$/Types: deb-src/' /etc/apt/sources.list.d/ubuntu.sources > /etc/apt/sources.list.d/osdk-sasl-source.sources
apt-get update
apt-get install -y --no-install-recommends ca-certificates dpkg-dev
apt-get build-dep -y "cyrus-sasl2=$source_version"
mkdir -p /tmp/osdk-sasl-build /out
cd /tmp/osdk-sasl-build
apt-get source "cyrus-sasl2=$source_version"
set -- cyrus-sasl2-*/debian/changelog
test "$#" -eq 1
source_dir=${1%/debian/changelog}
cd "$source_dir"
actual_version=$(dpkg-parsechangelog -SVersion)
test "$actual_version" = "$source_version"
revision="${source_version}+osdk1"
date_rfc=$(dpkg-parsechangelog -SDate)
{
    printf 'cyrus-sasl2 (%s) noble; urgency=medium\n\n' "$revision"
    printf '  * Link the SASL library with LibreSSL.\n\n'
    printf ' -- OSDK image build <osdk@localhost>  %s\n\n' "$date_rfc"
    cat debian/changelog
} > debian/changelog.new
mv debian/changelog.new debian/changelog
cp /usr/local/share/doc/cargo-udeps/libressl-COPYING debian/libressl-COPYING
printf '%s\n' debian/libressl-COPYING >> debian/libsasl2-2.docs
export DEB_BUILD_MAINT_OPTIONS=hardening=+all
base_cppflags=$(dpkg-buildflags --get CPPFLAGS)
base_ldflags=$(dpkg-buildflags --get LDFLAGS)
export CPPFLAGS="$base_cppflags -I/tmp/libressl/include"
export LDFLAGS="$base_ldflags -Wl,-z,defs -L/tmp/libressl/lib -Wl,--exclude-libs,libcrypto.a -Wl,-t"
export DEB_BUILD_OPTIONS=parallel=2
if dpkg-buildpackage --build=binary --no-sign -j2 > /tmp/osdk-sasl-build/build.log 2>&1; then
    :
else
    tail -n 100 /tmp/osdk-sasl-build/build.log
    exit 1
fi
awk '/\/tmp\/libressl\/lib\/libcrypto\.a/ { found = 1 } END { exit !found }' /tmp/osdk-sasl-build/build.log
cd ..
set -- libsasl2-2_*_*.deb
test "$#" -eq 1
package=$1
package_name=$(dpkg-deb -f "$package" Package)
package_version=$(dpkg-deb -f "$package" Version)
test "$package_name" = libsasl2-2
test "$package_version" = "$revision"
depends=$(dpkg-deb -f "$package" Depends)
case "$depends" in
    *libssl*|*libcrypto*) printf '%s\n' "unexpected package dependency: $depends" >&2; exit 1 ;;
esac
mkdir unpacked
dpkg-deb -x "$package" unpacked
set -- unpacked/usr/lib/*/libsasl2.so.2.*
test "$#" -eq 1
dynamic=$(readelf -d "$1")
case "$dynamic" in
    *libssl.so*|*libcrypto.so*) printf '%s\n' 'unexpected OpenSSL library dependency' >&2; exit 1 ;;
esac
case "$dynamic" in
    *'Library soname: [libsasl2.so.2]'*) ;;
    *) printf '%s\n' 'unexpected SASL library SONAME' >&2; exit 1 ;;
esac
versions=$(readelf -V "$1")
case "$versions" in
    *SASL2*) ;;
    *) printf '%s\n' 'missing SASL2 symbol version' >&2; exit 1 ;;
esac
readelf --dyn-syms --wide "$1" > symbols
awk '$7 != "UND" && $8 ~ /^(OPENSSL_|EVP_|MD5_)/ { exit 1 }' symbols
cp "$package" /out/libsasl2-2.deb
set -- libsasl2-modules-db_*_*.deb
test "$#" -eq 1
db_package=$1
db_name=$(dpkg-deb -f "$db_package" Package)
db_version=$(dpkg-deb -f "$db_package" Version)
test "$db_name" = libsasl2-modules-db
test "$db_version" = "$revision"
db_depends=$(dpkg-deb -f "$db_package" Depends)
case "$db_depends" in
    *libssl*|*libcrypto*) printf '%s\n' "unexpected package dependency: $db_depends" >&2; exit 1 ;;
esac
mkdir unpacked-db
dpkg-deb -x "$db_package" unpacked-db
set -- unpacked-db/usr/lib/*/sasl2/libsasldb.so.2.*
test "$#" -eq 1
db_dynamic=$(readelf -d "$1")
case "$db_dynamic" in
    *libssl.so*|*libcrypto.so*) printf '%s\n' 'unexpected database plugin dependency' >&2; exit 1 ;;
esac
cp "$db_package" /out/libsasl2-modules-db.deb
