# fbsdk — FB-SDK Trader SDK

FB-SDK v0.3 柜台交易 SDK（CTP-like 风格）：Rust 运行时 + C ABI（cdylib）+ Java JNI 绑定 + Python 绑定 + Go 绑定（cgo）。

## 成员

| crate/目录 | 说明 |
|---|---|
| `fbsdk-rt` | Trader SDK 运行时：CTP-like Api/Spi，IO/写/回调三线程分离 |
| `fbsdk-ffi` | C ABI cdylib：句柄 API + 回调表 + POD 消息直传；`jni` feature 将 JNI 符号并入同一 cdylib |
| `java` | Java 绑定 Maven 工程：`FbTraderApi` / `TraderSpi`（JNI 桥） |
| `python` | Python 绑定（ctypes，零依赖）：`FbTraderApi` / `TraderSpi`，见 [python/README.md](python/README.md) |
| `go` | Go 绑定（cgo，零第三方依赖）：`TraderApi` / `Spi`，见 [go/README.md](go/README.md) |

## 关键文件

| 文件 | 内容 |
|---|---|
| `fbsdk-ffi/include/fb_sdk.h` / `fb_sdk.hpp` | C/C++ 侧头文件（与 `tests/layout.rs` 的 POD 布局断言互为对拍，结构变更必须两侧同步） |
| `fbsdk-ffi/examples/cpp_demo.cpp` | C++ 接入示例 |
| `fbsdk-ffi/examples/cpp_bench.cpp` | C++ 接入层基准 |
| `fbsdk-ffi/examples/gen_report_fixture.rs` | C++/Java/Python 基准共用的回报模板帧生成器（fcp tag 升级后重跑） |
| `java/src/main/java/com/fbsdk/` | Java 绑定：`FbTraderApi` / `TraderSpi` |
| `java/src/test/java/com/fbsdk/` | JMH 基准 + mock 柜台 |
| `python/fbsdk/` | Python 绑定：ctypes 结构 + 回调跳板（`_ffi.py` 与 `fb_sdk.h` 对拍） |
| `python/tests/mock_exchange.py` | Python mock 柜台（Java 基准 MockExchange 的移植） |
| `go/fbsdk/` | Go 绑定：cgo 桥（回调表 + POD 转换）+ `TraderApi` / `Spi` |
| `go/mockexchange/` | Go mock 柜台（FCP 极简服务端，绑定回环测试用） |
| `python/benches/bench_binding.py` | Python 绑定层基准（与 Java/C++ 三项一一对应） |

## 依赖与验证

协议层经 git tag 消费 [fcp](https://github.com/xinchentechnote/fcp)（`fcp-proto` / `flexbin`，tag `v0.3.0`）。

> fcp 暂为私有仓库（开源排期在前）：本地构建走系统 git 凭证，CI 需对该仓库
> 只读的 fine-grained PAT 配为 secret `XC_READ_TOKEN`（凭证注入步骤与
> `.cargo/config.toml` 的 `git-fetch-with-cli` 为配套项，fcp 开源后一并移除）。

SDK 经 [`log`](https://docs.rs/log) 门面输出日志（连接/断开/重连、回报缺口补发、panic 边界等），
调用方自行安装 logger 实现（如 `env_logger`）；未安装时日志静默。

`fbsdk-rt::FbTraderApi` 的 `Req*` 发送路径使用 channel 与原子序号，但 API 本体还拥有 SPI
和可变生命周期状态，不承诺 `Sync`；跨线程共享同一 Rust 实例仍须由调用方加锁。C ABI
句柄则使用“不透明令牌 → `Arc<Mutex<SdkInner>>`”注册表：同一句柄调用会被同步，destroy
先使令牌失效，再等待已经进入的调用和内部线程退出，因此 C/JNI/ctypes/cgo 绑定不会再
从裸指针构造重叠可变引用。各语言包装对象自身仍不应在成员函数尚未返回时被外部删除。

`fb_sdk_destroy` 已包含停机等待；从 SPI 回调线程调用时，为避免 join 自身，它会先禁止新
回调，再把等待交给后台回收线程。实例是一次性的：`join` 后重新建会话必须创建新实例。

回调异常在各语言边界统一隔离：C++ 跳板 catch，JNI 描述并清除 pending exception，
Python 记录异常，Go 跳板 recover panic。异常不会越过 C ABI 或污染下一次回调。

```sh
./scripts/test.sh            # Rust/C ABI：fmt / clippy / test（与 CI 同一套）
./scripts/test_python.sh     # Python 绑定测试（布局对拍 + mock 柜台端到端）
cd go && make test           # Go 绑定测试（构建 cdylib + 回环全链路，-race；CI 已执行）
cargo build --release        # LTO profile，产出 cdylib
cargo bench                  # Rust 管线基准（见下节）
./scripts/bench_java.sh      # Java 绑定基准（JMH；内部构建 jni cdylib）
./scripts/bench_cpp.sh       # C++ 接入层基准
./scripts/bench_python.sh    # Python 绑定基准（同名三项；标准库直跑无需 venv）
./scripts/build_cpp.sh       # C/C++ 接入产物打包：include + cdylib + demo → dist/
```

## 基准

四层基准测同一套管线，差值即各语言绑定层（Rust 直连 / C ABI / JNI / ctypes）的附加成本：

| 基准 | 覆盖 |
|---|---|
| `cargo bench`（`fbsdk-rt/benches/pipeline.rs`） | `encode/*` / `decode/*` 单帧编解码微基准；`e2e/*` 真实 socket + 三线程的订单回路时延与回报持续吞吐（criterion） |
| `./scripts/bench_cpp.sh`（`fbsdk-ffi/examples/cpp_bench.cpp`） | C ABI 桥：`req_order_insert` 下行、`order_roundtrip` 回路、`report_flood` 回报上行 |
| `./scripts/bench_java.sh`（`java/src/test/java/com/fbsdk/`） | Java JNI 桥：同名三项基准（JMH；参数透传，如 `./scripts/bench_java.sh -f 2`） |
| `./scripts/bench_python.sh`（`python/benches/bench_binding.py`） | Python ctypes 桥：同名三项基准（arg 透传名称过滤，如 `./scripts/bench_python.sh flood`） |

C++/Java/Python 的 e2e 基准由 mock 柜台用「模板帧 + 补丁 seq」驱动真实回报回调路径：
模板与 seq 偏移由 `cargo run -p fbsdk-ffi --example gen_report_fixture` 生成
（fcp tag 升级后须重新生成并同步 C++/Java/Python 三处），三侧 setup 均做投喂自校验——模板过期
即基准失败退出，不会静默测错数据。

CI 亦以 quick 参数跑四层基准冒烟（`cargo bench` 限 sample/time、JMH 限迭代数）：
目的在「跑得通 + fixture 防漂移」而非记录数字——共享 runner 噪声大，
绝对值仅作当日参考，结果随运行写入 workflow summary。

## Go 绑定边界

Go 绑定已覆盖精确 C ABI 版本探测、错误路径、mock 柜台回环、黄金帧对拍、回调 panic
隔离和可选真柜台验收；CI 监听 `go/**` 并执行 `make test`。`TraderApi` 自身协调并发
`Init` / `Req*` / `Join` / `Close`，Rust 句柄层再负责跨 FFI 的所有权同步。

cgo 包含随 Go 模块发布的 `fb_sdk.h` 同步副本，因此每次构建都会执行头文件中的
size/offset 静态断言；`make check-header` 会将副本与权威头文件逐字节对拍。加载动态库时
还要求 `ABIVersion()` 精确匹配，旧版和未来不兼容版都会被拒绝。
Go 目前尚未加入 Rust/C++/Java/Python 的同口径 benchmark；功能与安全测试通过不等同于
性能结论。

## 版本

workspace 统一为 `0.3.0`，与协议版本（0.3-draft）绑定标注；消费方经 git tag（`v0.3.0`）锁定自洽快照。

## License

MIT，见 [LICENSE](LICENSE)。
