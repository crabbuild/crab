#!/usr/bin/env bash
# Run in a writable copy of git/source. Install into its parent directory.
set -euo pipefail
prefix=$(cd .. && pwd)
mkdir build
cd build
tar -xf ../git-*.tar.xz
core="$prefix/libexec/git-core"
mkdir -p "$prefix/bin" "$core" "$prefix/share/git-core"
options=(prefix=/crab-git RUNTIME_PREFIX=1 CFLAGS=-O2 NO_RUST=1 NO_PERL=1
  NO_GETTEXT=1 NO_TCLTK=1 NO_PYTHON=1 NO_OPENSSL=1 NO_EXPAT=1)
ext=
credential=""
case $(uname -s) in
  Darwin)
    # Match Electron’s minimum macOS version even on a newer build host.
    export MACOSX_DEPLOYMENT_TARGET=13.0
    options+=(USE_HOMEBREW_LIBICONV= NEEDS_GOOD_LIBICONV=)
    credential=contrib/credential/osxkeychain/git-credential-osxkeychain
    ;;
  MINGW*|MSYS*|UCRT*)
    ext=.exe
    tar -xf ../zlib-*.tar.gz
    tar -xf ../curl-*.tar.xz
    cp zlib-*/LICENSE "$prefix/zlib-LICENSE"
    cp curl-*/COPYING "$prefix/curl-COPYING"
    tar -xf ../busybox-w32.tar.gz
    cp busybox-w32-*/LICENSE "$prefix/busybox-LICENSE"
    # Use the native MSYS2 toolchain for the shell used by Git hooks and filters.
    make -C busybox-w32-* CROSS_COMPILE= mingw64_defconfig
    make -C busybox-w32-* CROSS_COMPILE= -j4 busybox.exe
    cp busybox-w32-*/busybox.exe "$prefix/bin/sh.exe"

    # Link only the two supplied libraries and Windows system APIs (Schannel).
    build_static() {
      local src=$1
      shift
      cmake -S "$src" -B "$src/build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX="$(pwd -W)/deps" -DCMAKE_INSTALL_LIBDIR=lib \
        -DCMAKE_DISABLE_FIND_PACKAGE_PkgConfig=TRUE "$@"
      cmake --build "$src/build" --parallel 4
      cmake --install "$src/build"
    }
    build_static zlib-* -DZLIB_BUILD_SHARED=OFF -DZLIB_BUILD_TESTING=OFF
    cp deps/lib/libzs.a deps/lib/libz.a
    build_static curl-* -DBUILD_SHARED_LIBS=OFF -DBUILD_CURL_EXE=OFF -DBUILD_TESTING=OFF \
      -DBUILD_EXAMPLES=OFF -DBUILD_LIBCURL_DOCS=OFF -DBUILD_MISC_DOCS=OFF -DHTTP_ONLY=ON \
      -DCURL_USE_SCHANNEL=ON -DCURL_USE_OPENSSL=OFF -DCURL_USE_LIBPSL=OFF -DCURL_USE_LIBSSH2=OFF \
      -DUSE_NGHTTP2=OFF -DCURL_BROTLI=OFF -DCURL_ZSTD=OFF -DCURL_ZLIB=OFF -DUSE_LIBIDN2=OFF \
      -DUSE_WIN32_IDN=ON -DCURL_DISABLE_LDAP=ON -DCURL_USE_LIBUV=OFF
    # Git must find its own prefix after installation, outside MSYS2.
    unset MSYSTEM MINGW_PREFIX
    options+=(uname_S=MINGW NO_ICONV=1 USE_LIBPCRE2= LDFLAGS=-static ZLIB_PATH=../deps
      "CURL_CFLAGS=-I../deps/include -DCURL_STATICLIB"
      "CURL_LDFLAGS=../deps/lib/libcurl.a -lws2_32 -lcrypt32 -lsecur32 -lbcrypt -ladvapi32 -liphlpapi -lnormaliz")
    make -C git-*/contrib/credential/wincred LDFLAGS=-static
    credential=contrib/credential/wincred/git-credential-wincred.exe
    ;;
esac

cd git-*/
helpers=(git-sh-setup git-sh-i18n "git-sh-i18n--envsubst$ext" git-submodule
  git-merge-octopus git-merge-one-file git-merge-resolve git-difftool--helper git-mergetool git-mergetool--lib)
make -j4 "${options[@]}" git$ext git-remote-http$ext "${helpers[@]}" ${credential:+"$credential"}
make -C templates
cp COPYING "$prefix"
cp -R templates/blt "$prefix/share/git-core/templates"
cp -R mergetools "$core/"
# Artifact uploads lose symlinks. Git dispatches local transports by argv[0].
for command in git git-upload-pack git-receive-pack git-upload-archive; do
  cp git$ext "$prefix/bin/$command$ext"
done
cp "${helpers[@]}" ${credential:+"$credential"} "$core/"
for protocol in http https; do
  cp git-remote-http$ext "$core/git-remote-$protocol$ext"
done
cd ../..
rm -rf build
