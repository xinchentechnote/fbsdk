# FB-SDK Go 绑定构建与验证（Rust 核心 + cgo）
#
# 前置：仓库根工具链（cargo）。`make test` 先构建 cdylib 再跑 Go 测试。
# 动态库查找：ffi.go 的 #cgo LDFLAGS 注入 -L 与 -rpath（指向 <repo>/target/release），
# 无需外部环境变量。
ROOT := $(patsubst %/,%,$(dir $(abspath $(lastword $(MAKEFILE_LIST)))))/..

export CGO_ENABLED = 1

.PHONY: build-lib test build

build-lib:
	cd $(ROOT) && cargo build -p fbsdk-ffi --release

test: build-lib
	go test -race -v ./...

build: build-lib
	go build ./...
