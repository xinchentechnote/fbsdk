#!/bin/sh
# 本地全量验证：fmt / clippy / 单测+集成测（与 CI 同一套检查）
set -eu
cd "$(dirname "$0")/.."

echo "=== 1/3 rustfmt ==="
cargo fmt --all --check

echo "=== 2/3 clippy ==="
cargo clippy --workspace --all-targets -- -D warnings

echo "=== 3/3 cargo test ==="
cargo test --workspace
echo "ALL GREEN"
