# fbsdk — FB-SDK Trader SDK

FB-SDK v0.3 柜台交易 SDK（CTP-like 风格）：Rust 运行时 + C ABI（cdylib）+ Java JNI 绑定。

## 成员

| crate | 说明 |
|---|---|
| `fbsdk-rt` | Trader SDK 运行时：CTP-like Api/Spi，IO/写/回调三线程分离 |
| `fbsdk-ffi` | C ABI cdylib：句柄 API + 回调表 + POD 消息直传；`jni` feature 将 JNI 符号并入同一 cdylib（Java 侧见 `java/com/fbsdk/`） |

## 关键文件

| 文件 | 内容 |
|---|---|
| `fbsdk-ffi/include/fb_sdk.h` / `fb_sdk.hpp` | C/C++ 侧头文件（与 `tests/layout.rs` 的 POD 布局断言互为对拍，结构变更必须两侧同步） |
| `fbsdk-ffi/examples/cpp_demo.cpp` | C++ 接入示例 |
| `java/com/fbsdk/` | Java 绑定：`FbTraderApi` / `TraderSpi` |

## 依赖与验证

协议层经 git tag 消费 [fcp](https://github.com/xinchentechnote/fcp)（`fcp-proto` / `flexbin`，tag `v0.3.0`）。

> fcp 暂为私有仓库（开源排期在前）：本地构建走系统 git 凭证，CI 需对该仓库
> 只读的 fine-grained PAT 配为 secret `XC_READ_TOKEN`（凭证注入步骤与
> `.cargo/config.toml` 的 `git-fetch-with-cli` 为配套项，fcp 开源后一并移除）。

SDK 经 [`log`](https://docs.rs/log) 门面输出日志（连接/断开/重连、回报缺口补发、panic 边界等），
调用方自行安装 logger 实现（如 `env_logger`）；未安装时日志静默。

```sh
./scripts/test.sh            # fmt / clippy / test（与 CI 同一套）
cargo build --release        # LTO profile，产出 cdylib
cargo bench                  # criterion 基准（见下节）
./scripts/build_cpp.sh       # C/C++ 接入产物打包：include + cdylib + demo → dist/
```

## 基准

`cargo bench`（criterion，结果落 `target/criterion/`，对比基线用 `--save-baseline`）：

| 基准 | 覆盖 |
|---|---|
| `fbsdk-rt/benches/pipeline.rs` `encode/*` / `decode/*` | 单帧编解码微基准：请求编码（写线程）、回报解码全路径（frame 定界 → `Frame::decode` → 业务解码，IO 线程） |
| `fbsdk-rt/benches/pipeline.rs` `e2e/*` | 真实 socket + IO/写/回调三线程：`order_roundtrip` 下单回路时延（提交→线上→解码→序号跟踪→回调）、`report_flood` 回报持续接收吞吐 |
| `fbsdk-ffi/benches/pod.rs` `pod/*` | FFI 边界 POD ↔ FB-SDK 消息转换（每条消息过桥开销） |

## 版本

workspace 统一为 `0.3.0`，与协议版本（0.3-draft）绑定标注；消费方经 git tag（`v0.3.0`）锁定自洽快照。

## License

MIT，见 [LICENSE](LICENSE)。
