#!/bin/sh
# 构建并打包 C/C++ 接入产物：include 头文件 + cdylib（.so/.dylib）+ demo，
# 输出 dist/fbsdk-cpp-<版本>-<目标三元组>.tar.gz（CI 亦用此脚本产出工件）。
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TARGET=$(rustc -vV | sed -n 's/^host: //p')
case "$(uname -s)" in
    Linux*) LIB=libfbsdk_ffi.so ;;
    Darwin*) LIB=libfbsdk_ffi.dylib ;;
    *) echo "unsupported os: $(uname -s)" >&2; exit 1 ;;
esac

cargo build --release -p fbsdk-ffi

DIST_NAME="fbsdk-cpp-${VERSION}-${TARGET}"
DIST="dist/${DIST_NAME}"
rm -rf "$DIST"
mkdir -p "$DIST/include" "$DIST/lib"
cp fbsdk-ffi/include/fb_sdk.h fbsdk-ffi/include/fb_sdk.hpp "$DIST/include/"
cp "target/release/${LIB}" "$DIST/lib/"

# 冒烟：demo 对着产物编译链接（本机无 clang++ 则跳过）
if command -v clang++ >/dev/null 2>&1; then
    clang++ -std=c++17 -Wall fbsdk-ffi/examples/cpp_demo.cpp \
        -I"$DIST/include" -L"$DIST/lib" -lfbsdk_ffi -o "$DIST/cpp_demo"
    echo "demo 编译链接 OK: $DIST/cpp_demo"
fi

tar -czf "dist/${DIST_NAME}.tar.gz" -C dist "$DIST_NAME"
echo "打包完成: dist/${DIST_NAME}.tar.gz"
