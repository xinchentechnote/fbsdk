#!/bin/sh
# C++ 接入层基准：构建 cdylib → 编译 cpp_bench（与 cpp_demo 同一套编译方式）→ 运行。
set -eu
cd "$(dirname "$0")/.."

case "$(uname -s)" in
    Linux*) LIB=libfbsdk_ffi.so ;;
    Darwin*) LIB=libfbsdk_ffi.dylib ;;
    *) echo "unsupported os: $(uname -s)" >&2; exit 1 ;;
esac

cargo build --release -p fbsdk-ffi

mkdir -p target
CXX=${CXX:-c++}
"$CXX" -std=c++17 -Wall -O2 fbsdk-ffi/examples/cpp_bench.cpp \
    -I fbsdk-ffi/include -L target/release -lfbsdk_ffi \
    -Wl,-rpath,"$PWD/target/release" -o target/cpp_bench
exec ./target/cpp_bench
