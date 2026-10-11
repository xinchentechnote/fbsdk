# fbsdk — FB-SDK Trader SDK 独立仓库

FB-SDK v0.3-draft 柜台交易 SDK（CTP-like 风格）：Rust 运行时 + C ABI（cdylib）+ Java JNI 绑定。

自 [flex-bin](https://github.com/xinchentechnote/flex-bin) 拆分而来（来源 commit，2026-10；协议层同期拆分至 [fcp](https://github.com/xinchentechnote/fcp)）。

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

## 与 flex-bin 的测试分工

- **本仓库**：SDK 自身测试（POD 布局锁、src 内单测）
- **flex-bin 仓库 `fbsdk-interop` crate**：SDK ↔ 柜台互测集成测试（full_loop / query_loop / latency_sim / latency_app / ffi_loop，
  需 counter 的 mock/ingress/core/risk 组件，故留在 flex-bin；`scripts/latency_e2e.sh`、`latency_m4.sh` 亦在彼处）

## 依赖与验证

协议层经 git tag 消费私有仓库 [fcp](https://github.com/xinchentechnote/fcp)（`fcp-proto` / `flexbin`，tag `v0.3.0` 起）。

```sh
./scripts/test.sh            # fmt / clippy / test（与 CI 同一套）
cargo build --release        # LTO profile，产出 cdylib
```

**私有 fcp 的拉取凭证**：本地走系统 git 凭证（`rust` 工程惯例 `git-fetch-with-cli`）；CI 需对该仓库只读的
fine-grained PAT 配为 secret `FCP_READ_TOKEN`（本仓库 CI 已内置 insteadOf 改写步骤）。

## 版本

workspace 统一从 `0.3.0` 起步，与协议版本（0.3-draft）绑定标注；消费方经 git tag（`v0.3.0`）锁定自洽快照。
