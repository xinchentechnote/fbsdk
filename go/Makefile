# FB-SDK Go 绑定构建与验证（Rust 核心 + cgo）
#
# 前置：仓库根工具链（cargo）。`make test` 先构建 cdylib 再跑 Go 测试。
# 链接库路径经环境 CGO_LDFLAGS 注入（-L <repo>/target/release；abspath 展开，
# 无 ".." 分量——macOS 新链接器对含 ".." 的 -L 搜索路径存在兼容性问题）。
ROOT := $(abspath $(CURDIR)/..)

export CGO_ENABLED = 1
export CGO_LDFLAGS = -L$(ROOT)/target/release

.PHONY: build-lib check-header test build

check-header:
	cmp -s fbsdk/fb_sdk.h $(ROOT)/fbsdk-ffi/include/fb_sdk.h

build-lib:
	cd $(ROOT) && cargo build -p fbsdk-ffi --release

test: check-header build-lib
	go test -race -v ./...

build: check-header build-lib
	go build ./...
