package fbsdk

// Spi —— SDK 事件回调接口（CTP OnRtnXxx 对应物）。
//
// 语义与 Java TraderSpi / Rust TraderSpi 一致：
//   - 回调由 Rust 核心的专用回调线程经 cgo 触发（非固定 goroutine）——阻塞回调
//     不影响网络收发，但会延迟后续回报；实现内如需跨 goroutine 传递请自行同步；
//   - 查询应答可能多条，IsLast 标记本批结束；
//   - 传入的结构体指针仅在本次回调内有效，需要留存请拷贝。
//   - 回调 panic 会由 cgo 跳板 recover 并记录，当前回调提前结束，后续回调继续。
type Spi interface {
	// OnFrontConnected —— TCP 连接建立（含自动重连成功）。
	OnFrontConnected()
	// OnDisconnected —— 连接断开（reason 为 Rust 侧给出的原因描述）。
	OnDisconnected(reason string)
	// OnOrderConfirm —— 委托确认（受理 / 撤单确认 / 委托拒绝，ExecType 区分）。
	OnOrderConfirm(c *OrderConfirm)
	// OnTrade —— 成交回报。
	OnTrade(t *Trade)
	// OnCancelReject —— 撤单失败。
	OnCancelReject(r *CancelReject)
	// OnQueryAccountRsp —— 资金查询应答。
	OnQueryAccountRsp(r *AccountRsp)
	// OnQueryPositionRsp —— 持仓查询应答。
	OnQueryPositionRsp(r *PositionRsp)
	// OnQueryOrderRsp —— 当日委托查询应答。
	OnQueryOrderRsp(r *OrderQryRsp)
	// OnQueryTradeRsp —— 当日成交查询应答。
	OnQueryTradeRsp(r *TradeQryRsp)
}
