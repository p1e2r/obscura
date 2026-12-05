#!/bin/sh
# Builds wdi-simple.exe (libwdi, LGPL-3.0, github.com/pbatard/libwdi) for camera-driver.ps1, from Linux
# with MinGW. The patch makes its WinUSB driver use Windows' built-in WinUSB (Windows 8 and later)
# without Microsoft's co-installer files, which only Windows 7 needed.
#   apt install mingw-w64 autoconf automake libtool
set -e
LIBWDI_COMMIT=30df0c0e051b0132c4b9ebed8c054bc8eb3aaaec
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
git clone -q https://github.com/pbatard/libwdi "$work/libwdi"
cd "$work/libwdi"
git checkout -q "$LIBWDI_COMMIT"
git apply "$here/libwdi-no-coinstallers.patch"
# libwdi checks for the co-installers at build time; empty stand-ins satisfy it (they are not used)
for a in x64 x86; do
  mkdir -p "$work/wdk/redist/wdf/$a" "$work/wdk/redist/winusb/$a"
  : > "$work/wdk/redist/wdf/$a/WdfCoInstaller01011.dll"
  : > "$work/wdk/redist/winusb/$a/winusbcoinstaller2.dll"
done
./autogen.sh --help >/dev/null 2>&1 || true
./configure --host=x86_64-w64-mingw32 --disable-32bit --with-wdkdir="$work/wdk" --enable-examples-build --disable-debug >/dev/null
sed -i 's|/\* #undef COINSTALLER_DIR \*/|#define COINSTALLER_DIR "winusb"|; s|/\* #undef X64_DIR \*/|#define X64_DIR "x64"|' config.h
make -j"$(nproc)" >/dev/null
cp examples/wdi-simple.exe "$here/wdi-simple.exe"
echo "built $here/wdi-simple.exe"
