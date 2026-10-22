#!/bin/sh
# Python 绑定层基准：构建 cdylib → 运行 python/benches/bench_binding.py。
# 基准只用标准库（ctypes），直接系统 python3 运行，无需 venv。
#
# 用法：
#   ./scripts/bench_python.sh              # 全部基准
#   ./scripts/bench_python.sh req          # 按名过滤（正则：req|roundtrip|flood）
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p fbsdk-ffi

exec python3 python/benches/bench_binding.py "$@"
