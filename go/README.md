# FB-SDK Go 绑定

FB-SDK 的 Go 语言版本：**cgo 绑定 Rust 核心**（与 Java/Python 共用同一 C ABI cdylib），
Api/Spi 分离、断线自动重连、心跳维持、回报序号跟踪与缺口续传均由 Rust 运行时（`fbsdk-rt`）实现，
Go 侧只做类型安全的封装。零第三方依赖（仅 stdlib + cgo）。

## 构建

前置：Rust 工具链（构建 cdylib）+ Go 1.25+。

```sh
make test        # cargo build -p fbsdk-ffi --release → go test -race ./...
make build       # 同上，go build ./...
```

链接库路径：模块缓存内不含 Rust 产物，使用方须提供 cdylib 位置——
`CGO_LDFLAGS="-L<cdylib 目录>" go build ...`（仓库内 `make test` 已自动注入）；
运行期按链接时记录的 install name 加载（cargo 产物为绝对路径，原地可用），
随包分发时把 `libfbsdk_ffi.dylib/.so` 一并交付或改用 `install -m` 固定目录。
Go 包内随附 `fb_sdk.h` 同步副本供 cgo 使用；`make test/build` 会先用
`check-header` 将它与仓库内权威头文件逐字节对拍。

## 用法

```go
package main

import "github.com/xinchentechnote/fbsdk/go/fbsdk"

type spi struct{}

func (spi) OnFrontConnected()                       {}
func (spi) OnDisconnected(reason string)            {}
func (spi) OnOrderConfirm(c *fbsdk.OrderConfirm)    {} // 受理/撤单确认/拒绝三合一
func (spi) OnTrade(t *fbsdk.Trade)                  {}
func (spi) OnCancelReject(r *fbsdk.CancelReject)    {}
func (spi) OnQueryAccountRsp(r *fbsdk.AccountRsp)   {}
func (spi) OnQueryPositionRsp(r *fbsdk.PositionRsp) {}
func (spi) OnQueryOrderRsp(r *fbsdk.OrderQryRsp)    {}
func (spi) OnQueryTradeRsp(r *fbsdk.TradeQryRsp)    {}

func main() {
	api := fbsdk.Create()
	defer api.Close()
	api.RegisterSpi(spi{})
	_ = api.Init("127.0.0.1:9100", fbsdk.Config{ClientID: "go-strategy"})
	_ = api.ReqOrderInsert(&fbsdk.NewOrderSingle{
		ClOrdID:    1,
		OrderQty:   100,
		Price:      fbsdk.NewDecimal(17_000_000, -4), // 1700.0000
		SecurityID: 600519,
		Market:     fbsdk.MarketSse,
		Side:       fbsdk.SideBuy,
		OrdType:    fbsdk.OrdTypeLimit,
	})
	api.Join()
}
```

## 语义说明（与 Java/Python 对齐）

* **回调线程**：Spi 回调由 Rust 核心的专用回调线程经 cgo 触发（非固定 goroutine）——
  阻塞回调不影响网络收发，但会延迟后续回报；跨 goroutine 传递请自行同步。
* **SeqNum**：出向请求序号由 SDK 自动分配（传入值被覆盖）。
* **断线**：自动重连（指数退避），重连 Logon 携带续传序号；断线期间积压请求作废，
  重连后由调用方重发（`OnDisconnected` 通知）。
* **查询应答**：可能多条，`IsLast` 标记本批结束。
* 生命周期：`Create → RegisterSpi → Init →（交易）→ Join/Close`。`Close` 幂等并释放
  Rust 实例与回调槽位，也可从当前 SPI 回调调用；`Join` 不可在 SPI 回调内调用。
* **并发边界**：`TraderApi` 会协调同一实例的 `Init` / `Req*` / `Join` / `Close`；
  `Close` 阻止新调用，Rust 句柄注册表保证已进入 C ABI 的调用安全结束。
* **回调异常**：cgo 跳板统一 `recover` 用户回调 panic 并记录日志，不让 panic 越过边界。
* **ABI 对拍**：cgo 包含随包 `fb_sdk.h`，构建时执行其中的 size/offset 静态断言，
  `check-header` 保证它与权威文件一致；运行时要求 `ABIVersion() == 3`，不会放过未来不兼容版本。

## 测试

| 测试 | 内容 |
|---|---|
| `TestABIVersion` / `TestNotInitialized` / `TestInitRequiresSpi` | C ABI 契约与错误路径 |
| `TestCallbackPanicIsRecovered` / `TestCloseFromCallback` | 回调 panic 隔离与回调线程内安全关闭 |
| `TestConcurrentCloseAndReq` / `TestCloseIdempotent` | 并发请求/关闭与幂等生命周期 |
| `TestLoopbackOrderFlow` | `mockexchange` 柜台桩回环：登录 → 下单 → 受理确认 + 成交 → 撤单拒绝，逐字段断言 |
| `TestFramesMatchGolden`（mockexchange） | 桩的回包帧与 Rust fcp-proto 生成的**黄金帧逐字节对拍**（防协议漂移） |
| `TestLiveAgainstCounter` | **真 counter-app 全链路验收**（受理确认 / 撤单拒绝 0x0020 / 资金查询），需对端运行 |

`make test` 会启用 Go race detector，并由仓库 CI 在 `go/**` 或桥层变化时执行。

真柜台验收运行方式（fcounter 仓构建 counter-app 后）：

```sh
cargo build --release -p counter-app            # fcounter 仓
./target/release/counter-app --config <conf> &  # ingress 监听就绪
FBSDK_COUNTER_ADDR=127.0.0.1:9100 make test
```

## 已知边界

* `fb_sdk_last_error`（线程局部缓冲）在 goroutine 迁移下不可靠，Go 侧未暴露——
  错误直接以错误码映射为 `error`。
* `mockexchange` 为回环测试桩：仅覆盖 Logon/受理+成交/撤单拒绝最小消息面，
  不用于全链路验收（真柜台验收见 `TestLiveAgainstCounter`；完整自动化编排见
  [fc-e2e](https://github.com/xinchentechnote/fc-e2e)）。
