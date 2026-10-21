#!/bin/sh
# Python 绑定验证：布局对拍 + mock 柜台端到端测试（ctypes 绑定无 lint 配置，pytest 即全套）
set -eu
cd "$(dirname "$0")/../python"

# 动态库不存在则先构建（测试需要；布局测试本可跳过，统一构建省一层判断）
if [ ! -f ../target/release/libfbsdk_ffi.dylib ] && [ ! -f ../target/release/libfbsdk_ffi.so ] && [ ! -f ../target/release/fbsdk_ffi.dll ]; then
    echo "=== 构建 cdylib ==="
    cargo build --release -p fbsdk-ffi
fi

if [ ! -x .venv/bin/python ] && [ ! -x .venv/Scripts/python.exe ]; then
    echo "=== 创建 venv + pytest ==="
    python3 -m venv .venv
    ./.venv/bin/pip install --quiet pytest
fi

echo "=== pytest ==="
./.venv/bin/python -m pytest "$@"
