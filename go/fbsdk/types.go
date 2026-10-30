// Package fbsdk —— FB-SDK Go 绑定（CTP-like Trader API）。
//
// 复用 Rust 核心（fbsdk-ffi cdylib，与 Java/Python 绑定同一 C ABI）：
// Api/Spi 分离、断线自动重连、心跳维持、回报序号跟踪与缺口续传均由 Rust 运行时实现。
//
// 生命周期：Create → RegisterSpi → Init(addr, Config) →（交易）→ Join/Close。
package fbsdk

// FB-SDK 消息字段类型与枚举（wire 原始值，与 FCP 协议 §4 一致）。

/// 市场类型。
const (
	MarketSse  uint8 = 1 // 上交所
	MarketSzse uint8 = 2 // 深交所
)

// 买卖方向。
const (
	SideBuy  uint8 = 1
	SideSell uint8 = 2
)

// 订单类型（FB-SDK 统一枚举，柜台映射两市取值）。
const (
	OrdTypeLimit              uint8 = 1 // 限价
	OrdTypeOpponentBest       uint8 = 2 // 对手方最优
	OrdTypeSelfBest           uint8 = 3 // 本方最优
	OrdTypeBestFiveThenLimit  uint8 = 4 // 最优五档即时成交剩余转限价
	OrdTypeImmediateOrCancel  uint8 = 5 // 即时成交剩余撤销
)

// OrderConfirm.ExecType 取值。
const (
	ExecTypeOrderConfirm  uint8 = 0 // 受理确认
	ExecTypeCancelConfirm uint8 = 4 // 撤单确认
	ExecTypeOrderReject   uint8 = 8 // 委托拒绝
)

// 订单状态（回报携带）。
const (
	OrdStatusNew             uint8 = 0
	OrdStatusPartiallyFilled uint8 = 1
	OrdStatusFilled          uint8 = 2
	OrdStatusCancelled       uint8 = 4
	OrdStatusRejected        uint8 = 8
)

// Decimal —— 定点价格（value = mantissa × 10^scale）。
type Decimal struct {
	Mantissa int64
	Scale    int8
}

// NewDecimal 便捷构造。
func NewDecimal(mantissa int64, scale int8) Decimal { return Decimal{Mantissa: mantissa, Scale: scale} }

// NewOrderSingle —— 委托申报。
//
// SeqNum 由 SDK 自动分配（传入值被覆盖）；ClOrdID 为调用方订单号，用于回报/查询关联。
type NewOrderSingle struct {
	SeqNum     uint64
	ClOrdID    uint64
	OrderQty   int64 // 股
	Price      Decimal
	SecurityID uint32
	AccountID  uint32 // 0 = 会话主账户
	Market     uint8
	Side       uint8
	OrdType    uint8
	HasTif     bool
	TimeInForce uint8
}

// OrderCancel —— 撤单请求。SeqNum 由 SDK 自动分配。
type OrderCancel struct {
	SeqNum       uint64
	ClOrdID      uint64 // 本撤单请求编号
	OrigClOrdID  uint64 // 被撤原订单号
	SecurityID   uint32
	AccountID    uint32
	Market       uint8
	Side         uint8 // 原订单方向
}

// OrderConfirm —— 委托确认（三合一：受理 / 撤单确认 / 委托拒绝，ExecType 区分）。
type OrderConfirm struct {
	SeqNum       uint64 // 回报通道序号
	TransactTime int64  // 交易所回报时间（纳秒）
	ClOrdID      uint64
	OrigClOrdID  uint64 // 撤单确认时 = 被撤订单号（0 = 缺失）
	OrderQty     int64
	LeavesQty    int64
	ExecType     uint8
	OrdStatus    uint8
	Market       uint8
	Side         uint8
	HasRejReason bool
	RejReason    uint16
	SecurityID   uint32
}

// Trade —— 成交回报。
type Trade struct {
	SeqNum       uint64
	TransactTime int64 // 纳秒
	ClOrdID      uint64
	ExecID       uint64 // 柜台成交编号
	LastQty      int64
	CumQty       int64
	LeavesQty    int64
	LastPx       Decimal
	SecurityID   uint32
	Market       uint8
	Side         uint8
	OrdStatus    uint8
}

// CancelReject —— 撤单失败。
type CancelReject struct {
	SeqNum       uint64
	TransactTime int64 // 纳秒
	ClOrdID      uint64
	OrigClOrdID  uint64
	CxlRejReason uint16
	OrdStatus    uint8
	Market       uint8
	SecurityID   uint32
}

// AccountRsp —— 资金查询应答（可能多条，IsLast 标记结束）。
type AccountRsp struct {
	SessionStatus uint16
	AccountID     uint32
	Market        uint8
	IsLast        bool
	Available     Decimal
	Frozen        Decimal
	TotalEquity   Decimal
	Currency      string // 空 = 缺省 CNY
}

// PositionRsp —— 持仓查询应答。
type PositionRsp struct {
	SessionStatus uint16
	AccountID     uint32
	SecurityID    uint32
	Market        uint8
	IsLast        bool
	TotalQty      int64
	LeavesQty     int64
	FrozenQty     int64
	CostPrice     Decimal
	HasMarketPx   bool
	MarketPx      Decimal
	HasPnl        bool
	Pnl           Decimal
}

// OrderQryRsp —— 当日委托查询应答。
type OrderQryRsp struct {
	SessionStatus uint16
	ClOrdID       uint64
	SecurityID    uint32
	Market        uint8
	Side          uint8
	OrdStatus     uint8
	IsLast        bool
	Price         Decimal
	OrderQty      int64
	CumQty        int64
	LeavesQty     int64
	TransactTime  int64 // 纳秒
}

// TradeQryRsp —— 当日成交查询应答（柜台应答不携带订单状态）。
type TradeQryRsp struct {
	SessionStatus uint16
	ClOrdID       uint64
	ExecID        uint64
	SecurityID    uint32
	Market        uint8
	Side          uint8
	IsLast        bool
	LastPx        Decimal
	LastQty       int64
	TransactTime  int64 // 纳秒
}
