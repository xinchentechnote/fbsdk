package fbsdk

/*
#cgo LDFLAGS: -L${SRCDIR}/../../target/release -lfbsdk_ffi
#cgo darwin LDFLAGS: -Wl,-rpath,${SRCDIR}/../../target/release
#cgo linux LDFLAGS: -Wl,-rpath,${SRCDIR}/../../target/release
#include <stdlib.h>
#include <stdint.h>
#include <string.h>

// ===== POD 结构（与 fbsdk-ffi/src/pod.rs 的 #[repr(C)] 定义逐一对应）=====
// 布局断言由 Rust 侧 tests/layout.rs 锁定；Go 侧一律字段级赋值，不依赖填充。

typedef struct { int64_t mantissa; int8_t scale; uint8_t _pad[7]; } fb_decimal_t;

typedef struct {
    uint64_t seq_num;
    uint64_t cl_ord_id;
    int64_t  order_qty;
    fb_decimal_t price;
    uint32_t security_id;
    uint32_t account_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_type;
    uint8_t  has_tif;
    uint8_t  time_in_force;
    uint8_t  _reserved[6];
} fb_new_order_t;

typedef struct {
    uint64_t seq_num;
    int64_t  transact_time;
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;
    int64_t  order_qty;
    int64_t  leaves_qty;
    uint8_t  exec_type;
    uint8_t  ord_status;
    uint8_t  market;
    uint8_t  side;
    uint8_t  has_rej_reason;
    uint16_t rej_reason;
    uint32_t security_id;
    uint8_t  _pad[4];
} fb_confirm_t;

typedef struct {
    uint64_t seq_num;
    int64_t  transact_time;
    uint64_t cl_ord_id;
    uint64_t exec_id;
    int64_t  last_qty;
    int64_t  cum_qty;
    int64_t  leaves_qty;
    fb_decimal_t last_px;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_status;
    uint8_t  _pad[1];
} fb_trade_t;

typedef struct {
    uint64_t seq_num;
    int64_t  transact_time;
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;
    uint16_t cxl_rej_reason;
    uint8_t  ord_status;
    uint8_t  market;
    uint32_t security_id;
    uint8_t  _pad[4];
} fb_cancel_reject_t;

typedef struct {
    uint64_t seq_num;
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;
    uint32_t security_id;
    uint32_t account_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  _pad[6];
} fb_cancel_t;

typedef struct {
    uint16_t session_status;
    uint32_t account_id;
    uint8_t  market;
    uint8_t  is_last;
    fb_decimal_t available;
    fb_decimal_t frozen;
    fb_decimal_t total_equity;
    uint8_t  currency[16];
} fb_account_rsp_t;

typedef struct {
    uint16_t session_status;
    uint32_t account_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  is_last;
    int64_t  total_qty;
    int64_t  leaves_qty;
    int64_t  frozen_qty;
    fb_decimal_t cost_price;
    uint8_t  has_market_px;
    fb_decimal_t market_px;
    uint8_t  has_pnl;
    fb_decimal_t pnl;
    uint8_t  _pad[4];
} fb_position_rsp_t;

typedef struct {
    uint16_t session_status;
    uint64_t cl_ord_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_status;
    uint8_t  is_last;
    fb_decimal_t price;
    int64_t  order_qty;
    int64_t  cum_qty;
    int64_t  leaves_qty;
    int64_t  transact_time;
} fb_order_qry_rsp_t;

typedef struct {
    uint16_t session_status;
    uint64_t cl_ord_id;
    uint64_t exec_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_status;
    uint8_t  is_last;
    fb_decimal_t last_px;
    int64_t  last_qty;
    int64_t  transact_time;
} fb_trade_qry_rsp_t;

// ===== 会话配置与回调表（与 fbsdk-ffi/src/lib.rs 的 #[repr(C)] 一致）=====

typedef struct {
    const char* client_id;
    const char* token;
    uint64_t last_report_seq;
    uint16_t heart_bt_int;
    uint8_t  _pad[6];
} fb_sdk_config_t;

typedef struct fb_sdk_spi_t {
    void* user_data;
    void (*on_front_connected)(void* user_data);
    void (*on_disconnected)(void* user_data, const char* reason);
    void (*on_order_confirm)(void* user_data, const fb_confirm_t* confirm);
    void (*on_trade)(void* user_data, const fb_trade_t* trade);
    void (*on_cancel_reject)(void* user_data, const fb_cancel_reject_t* reject);
    void (*on_query_account_rsp)(void* user_data, const fb_account_rsp_t* rsp);
    void (*on_query_position_rsp)(void* user_data, const fb_position_rsp_t* rsp);
    void (*on_query_order_rsp)(void* user_data, const fb_order_qry_rsp_t* rsp);
    void (*on_query_trade_rsp)(void* user_data, const fb_trade_qry_rsp_t* rsp);
} fb_sdk_spi_t;

// Go 桥函数（//export 生成，见 _cgo_export.h；cgo 导出为非 const 指针签名）
void go_on_front_connected(void* user_data);
void go_on_disconnected(void* user_data, char* reason);
void go_on_order_confirm(void* user_data, fb_confirm_t* confirm);
void go_on_trade(void* user_data, fb_trade_t* trade);
void go_on_cancel_reject(void* user_data, fb_cancel_reject_t* reject);
void go_on_query_account_rsp(void* user_data, fb_account_rsp_t* rsp);
void go_on_query_position_rsp(void* user_data, fb_position_rsp_t* rsp);
void go_on_query_order_rsp(void* user_data, fb_order_qry_rsp_t* rsp);
void go_on_query_trade_rsp(void* user_data, fb_trade_qry_rsp_t* rsp);

// const 适配包装：Rust 回调表形参为 const 指针，桥函数为非 const——
// 中转一层完成类型匹配（Rust 侧仅读取，去 const 无副作用）。
static void spi_on_front_connected(void* ud) { go_on_front_connected(ud); }
static void spi_on_disconnected(void* ud, const char* r) { go_on_disconnected(ud, (char*)r); }
static void spi_on_order_confirm(void* ud, const fb_confirm_t* p) { go_on_order_confirm(ud, (fb_confirm_t*)p); }
static void spi_on_trade(void* ud, const fb_trade_t* p) { go_on_trade(ud, (fb_trade_t*)p); }
static void spi_on_cancel_reject(void* ud, const fb_cancel_reject_t* p) { go_on_cancel_reject(ud, (fb_cancel_reject_t*)p); }
static void spi_on_query_account_rsp(void* ud, const fb_account_rsp_t* p) { go_on_query_account_rsp(ud, (fb_account_rsp_t*)p); }
static void spi_on_query_position_rsp(void* ud, const fb_position_rsp_t* p) { go_on_query_position_rsp(ud, (fb_position_rsp_t*)p); }
static void spi_on_query_order_rsp(void* ud, const fb_order_qry_rsp_t* p) { go_on_query_order_rsp(ud, (fb_order_qry_rsp_t*)p); }
static void spi_on_query_trade_rsp(void* ud, const fb_trade_qry_rsp_t* p) { go_on_query_trade_rsp(ud, (fb_trade_qry_rsp_t*)p); }

// 组装回调表：C 侧持有 Go 导出符号，user_data 为 malloc 的 int64 槽位指针
static fb_sdk_spi_t make_spi_table(void* user_data) {
    fb_sdk_spi_t s;
    memset(&s, 0, sizeof s);
    s.user_data = user_data;
    s.on_front_connected   = spi_on_front_connected;
    s.on_disconnected      = spi_on_disconnected;
    s.on_order_confirm     = spi_on_order_confirm;
    s.on_trade             = spi_on_trade;
    s.on_cancel_reject     = spi_on_cancel_reject;
    s.on_query_account_rsp = spi_on_query_account_rsp;
    s.on_query_position_rsp = spi_on_query_position_rsp;
    s.on_query_order_rsp   = spi_on_query_order_rsp;
    s.on_query_trade_rsp   = spi_on_query_trade_rsp;
    return s;
}

// SDK 实例句柄（不透明指针）
typedef void* fb_sdk_handle;

uint32_t fb_sdk_abi_version(void);
fb_sdk_handle fb_sdk_create(void);
void fb_sdk_destroy(fb_sdk_handle h);
int fb_sdk_init(fb_sdk_handle h, const char* addr, const fb_sdk_config_t* cfg, const fb_sdk_spi_t* spi);
void fb_sdk_join(fb_sdk_handle h);
int fb_sdk_req_order_insert(fb_sdk_handle h, const fb_new_order_t* order);
int fb_sdk_req_order_cancel(fb_sdk_handle h, const fb_cancel_t* cancel);
int fb_sdk_req_query_account(fb_sdk_handle h, uint32_t account_id);
int fb_sdk_req_query_position(fb_sdk_handle h, uint32_t account_id, uint32_t security_id);
int fb_sdk_req_query_order(fb_sdk_handle h, uint64_t cl_ord_id);
int fb_sdk_req_query_trade(fb_sdk_handle h, uint64_t cl_ord_id, uint64_t exec_id);
*/
import "C"

import (
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"unsafe"
)

// 错误码（fbsdk-ffi/lib.rs 常量）。
const (
	rcOK              = 0
	rcNullHandle      = -1
	rcNotInitialized  = -2
	rcAlreadyInit     = -3
	rcSendFailed      = -4
	rcPanic           = -99
)

// ABI 兼容要求（fbsdk-ffi FB_SDK_ABI_VERSION；3 = 增加 fb_sdk_config_t）。
const minABIVersion = 3

var (
	// ErrNotInitialized —— SDK 未初始化（先 Init）。
	ErrNotInitialized = errors.New("fbsdk: SDK 未初始化（先 Init）")
	// ErrAlreadyInit —— 重复初始化。
	ErrAlreadyInit = errors.New("fbsdk: 重复初始化")
	// ErrSendFailed —— 发送失败（连接断开/通道关闭）。
	ErrSendFailed = errors.New("fbsdk: 发送失败")
	// ErrClosed —— 实例已 Join/Close。
	ErrClosed = errors.New("fbsdk: 实例已关闭")
)

func errFor(rc C.int) error {
	switch rc {
	case rcOK:
		return nil
	case rcNullHandle:
		return errors.New("fbsdk: 空句柄（内部错误）")
	case rcNotInitialized:
		return ErrNotInitialized
	case rcAlreadyInit:
		return ErrAlreadyInit
	case rcSendFailed:
		return ErrSendFailed
	default:
		return fmt.Errorf("fbsdk: 未知错误码 %d", int32(rc))
	}
}

// ABIVersion —— 返回 Rust 核心 C ABI 版号（Go 绑定要求 ≥ 3）。
func ABIVersion() uint32 { return uint32(C.fb_sdk_abi_version()) }

// ---------------------------------------------------------------- 槽位表：C user_data → Go 状态

var (
	slotSeq   atomic.Int64
	slotTable sync.Map // int64 → *apiState
)

func slotNew(st *apiState) unsafe.Pointer {
	id := slotSeq.Add(1)
	slotTable.Store(id, st)
	p := C.malloc(8) // C 内存：回调可能晚于 Go 对象释放到达前销毁，不传 Go 指针
	*(*C.int64_t)(p) = C.int64_t(id)
	return p
}

func slotFree(p unsafe.Pointer) {
	if p == nil {
		return
	}
	id := *(*int64)(p)
	slotTable.Delete(id)
	C.free(p)
}

func slotState(p unsafe.Pointer) *apiState {
	v, ok := slotTable.Load(*(*int64)(p))
	if !ok {
		return nil
	}
	return v.(*apiState)
}

// ---------------------------------------------------------------- Go 桥（Rust 回调线程 → Spi）

//export go_on_front_connected
func go_on_front_connected(userData unsafe.Pointer) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnFrontConnected()
		}
	}
}

//export go_on_disconnected
func go_on_disconnected(userData unsafe.Pointer, reason *C.char) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnDisconnected(C.GoString(reason))
		}
	}
}

//export go_on_order_confirm
func go_on_order_confirm(userData unsafe.Pointer, confirm *C.fb_confirm_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnOrderConfirm(&OrderConfirm{
				SeqNum:       uint64(confirm.seq_num),
				TransactTime: int64(confirm.transact_time),
				ClOrdID:      uint64(confirm.cl_ord_id),
				OrigClOrdID:  uint64(confirm.orig_cl_ord_id),
				OrderQty:     int64(confirm.order_qty),
				LeavesQty:    int64(confirm.leaves_qty),
				ExecType:     uint8(confirm.exec_type),
				OrdStatus:    uint8(confirm.ord_status),
				Market:       uint8(confirm.market),
				Side:         uint8(confirm.side),
				HasRejReason: confirm.has_rej_reason != 0,
				RejReason:    uint16(confirm.rej_reason),
				SecurityID:   uint32(confirm.security_id),
			})
		}
	}
}

//export go_on_trade
func go_on_trade(userData unsafe.Pointer, trade *C.fb_trade_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnTrade(&Trade{
				SeqNum:       uint64(trade.seq_num),
				TransactTime: int64(trade.transact_time),
				ClOrdID:      uint64(trade.cl_ord_id),
				ExecID:       uint64(trade.exec_id),
				LastQty:      int64(trade.last_qty),
				CumQty:       int64(trade.cum_qty),
				LeavesQty:    int64(trade.leaves_qty),
				LastPx:       cDecimal(trade.last_px),
				SecurityID:   uint32(trade.security_id),
				Market:       uint8(trade.market),
				Side:         uint8(trade.side),
				OrdStatus:    uint8(trade.ord_status),
			})
		}
	}
}

//export go_on_cancel_reject
func go_on_cancel_reject(userData unsafe.Pointer, reject *C.fb_cancel_reject_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnCancelReject(&CancelReject{
				SeqNum:       uint64(reject.seq_num),
				TransactTime: int64(reject.transact_time),
				ClOrdID:      uint64(reject.cl_ord_id),
				OrigClOrdID:  uint64(reject.orig_cl_ord_id),
				CxlRejReason: uint16(reject.cxl_rej_reason),
				OrdStatus:    uint8(reject.ord_status),
				Market:       uint8(reject.market),
				SecurityID:   uint32(reject.security_id),
			})
		}
	}
}

//export go_on_query_account_rsp
func go_on_query_account_rsp(userData unsafe.Pointer, rsp *C.fb_account_rsp_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnQueryAccountRsp(&AccountRsp{
				SessionStatus: uint16(rsp.session_status),
				AccountID:     uint32(rsp.account_id),
				Market:        uint8(rsp.market),
				IsLast:        rsp.is_last != 0,
				Available:     cDecimal(rsp.available),
				Frozen:        cDecimal(rsp.frozen),
				TotalEquity:   cDecimal(rsp.total_equity),
				Currency:      C.GoString((*C.char)(unsafe.Pointer(&rsp.currency[0]))),
			})
		}
	}
}

//export go_on_query_position_rsp
func go_on_query_position_rsp(userData unsafe.Pointer, rsp *C.fb_position_rsp_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnQueryPositionRsp(&PositionRsp{
				SessionStatus: uint16(rsp.session_status),
				AccountID:     uint32(rsp.account_id),
				SecurityID:    uint32(rsp.security_id),
				Market:        uint8(rsp.market),
				IsLast:        rsp.is_last != 0,
				TotalQty:      int64(rsp.total_qty),
				LeavesQty:     int64(rsp.leaves_qty),
				FrozenQty:     int64(rsp.frozen_qty),
				CostPrice:     cDecimal(rsp.cost_price),
				HasMarketPx:   rsp.has_market_px != 0,
				MarketPx:      cDecimal(rsp.market_px),
				HasPnl:        rsp.has_pnl != 0,
				Pnl:           cDecimal(rsp.pnl),
			})
		}
	}
}

//export go_on_query_order_rsp
func go_on_query_order_rsp(userData unsafe.Pointer, rsp *C.fb_order_qry_rsp_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnQueryOrderRsp(&OrderQryRsp{
				SessionStatus: uint16(rsp.session_status),
				ClOrdID:       uint64(rsp.cl_ord_id),
				SecurityID:    uint32(rsp.security_id),
				Market:        uint8(rsp.market),
				Side:          uint8(rsp.side),
				OrdStatus:     uint8(rsp.ord_status),
				IsLast:        rsp.is_last != 0,
				Price:         cDecimal(rsp.price),
				OrderQty:      int64(rsp.order_qty),
				CumQty:        int64(rsp.cum_qty),
				LeavesQty:     int64(rsp.leaves_qty),
				TransactTime:  int64(rsp.transact_time),
			})
		}
	}
}

//export go_on_query_trade_rsp
func go_on_query_trade_rsp(userData unsafe.Pointer, rsp *C.fb_trade_qry_rsp_t) {
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnQueryTradeRsp(&TradeQryRsp{
				SessionStatus: uint16(rsp.session_status),
				ClOrdID:       uint64(rsp.cl_ord_id),
				ExecID:        uint64(rsp.exec_id),
				SecurityID:    uint32(rsp.security_id),
				Market:        uint8(rsp.market),
				Side:          uint8(rsp.side),
				IsLast:        rsp.is_last != 0,
				LastPx:        cDecimal(rsp.last_px),
				LastQty:       int64(rsp.last_qty),
				TransactTime:  int64(rsp.transact_time),
			})
		}
	}
}

func cDecimal(d C.fb_decimal_t) Decimal {
	return Decimal{Mantissa: int64(d.mantissa), Scale: int8(d.scale)}
}

// ---------------------------------------------------------------- TraderApi

// apiState —— 一路 SDK 实例的 Go 侧状态（slot 表持有）。
type apiState struct {
	mu  sync.Mutex
	spiImpl Spi
}

func (s *apiState) spi() Spi {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.spiImpl
}

func (s *apiState) setSpi(spi Spi) {
	s.mu.Lock()
	s.spiImpl = spi
	s.mu.Unlock()
}

// Config —— 会话配置。
type Config struct {
	// ClientID —— SDK/策略实例标识（不可为空）。
	ClientID string
	// Token —— 认证凭据（空串 = 匿名登录）。
	Token string
	// LastReportSeq —— 上次连续收到的最大回报序号（断线恢复）。
	LastReportSeq uint64
	// HeartBtInt —— 建议心跳间隔（秒；0 = 使用柜台协商值）。
	HeartBtInt uint16
}

// TraderApi —— FB-SDK Trader API（线程安全；Api/Spi 分离，CTP-like）。
//
// 断线自动重连、心跳维持、回报序号跟踪与缺口续传由 Rust 核心实现；
// 断线期间积压的请求作废，重连后由调用方重发。
// 用完必须 Close（或 Join 后不再使用）——释放 Rust 实例与回调槽位。
type TraderApi struct {
	handle   C.fb_sdk_handle
	userData unsafe.Pointer
	state    *apiState
	closed   atomic.Bool
}

// Create —— 创建 API 实例（此后 RegisterSpi → Init）。
func Create() *TraderApi {
	return &TraderApi{
		handle: C.fb_sdk_create(),
		state:  &apiState{},
	}
}

// RegisterSpi —— 注册回调（Init 之前调用）。
func (a *TraderApi) RegisterSpi(spi Spi) {
	a.state.setSpi(spi)
}

// Init —— 启动（连接 → 登录 → 交易循环），立即返回；
// 连接结果经 OnFrontConnected / OnDisconnected 通知。
func (a *TraderApi) Init(addr string, cfg Config) error {
	if a.closed.Load() {
		return ErrClosed
	}
	if a.state == nil {
		return errors.New("fbsdk: 实例未由 Create 创建")
	}
	if a.state.spi() == nil {
		return errors.New("fbsdk: 必须先 RegisterSpi")
	}
	if ABIVersion() < minABIVersion {
		return fmt.Errorf("fbsdk: C ABI 版本过旧（%d < %d），请重新构建 fbsdk-ffi",
			ABIVersion(), minABIVersion)
	}
	cAddr := C.CString(addr)
	defer C.free(unsafe.Pointer(cAddr))
	cClient := C.CString(cfg.ClientID)
	defer C.free(unsafe.Pointer(cClient))
	var cToken *C.char
	if cfg.Token != "" {
		cToken = C.CString(cfg.Token)
		defer C.free(unsafe.Pointer(cToken))
	}
	cCfg := C.fb_sdk_config_t{
		client_id:       cClient,
		token:           cToken,
		last_report_seq: C.uint64_t(cfg.LastReportSeq),
		heart_bt_int:    C.uint16_t(cfg.HeartBtInt),
	}
	a.userData = slotNew(a.state)
	table := C.make_spi_table(a.userData)
	rc := C.fb_sdk_init(a.handle, cAddr, &cCfg, &table)
	if rc != rcOK {
		slotFree(a.userData)
		a.userData = nil
		return errFor(rc)
	}
	return nil
}

// Join —— 停止 SDK 并等待内部线程退出（不可在 Spi 回调内调用——死锁）。
func (a *TraderApi) Join() {
	if a.closed.Swap(true) {
		return
	}
	if a.handle != nil {
		C.fb_sdk_join(a.handle)
	}
}

// Close —— Join 并销毁 Rust 实例（幂等；Join 后调用亦安全）。
func (a *TraderApi) Close() {
	a.Join()
	if a.handle != nil {
		C.fb_sdk_destroy(a.handle)
		a.handle = nil
	}
	slotFree(a.userData)
	a.userData = nil
}

// req —— with_api 语义的统一入口。
func (a *TraderApi) req(rc C.int) error {
	if a.closed.Load() {
		return ErrClosed
	}
	return errFor(rc)
}

// ReqOrderInsert —— 下单（SeqNum 自动分配）。
func (a *TraderApi) ReqOrderInsert(o *NewOrderSingle) error {
	var c C.fb_new_order_t
	c.seq_num = C.uint64_t(o.SeqNum)
	c.cl_ord_id = C.uint64_t(o.ClOrdID)
	c.order_qty = C.int64_t(o.OrderQty)
	c.price = goDecimal(o.Price)
	c.security_id = C.uint32_t(o.SecurityID)
	c.account_id = C.uint32_t(o.AccountID)
	c.market = C.uint8_t(o.Market)
	c.side = C.uint8_t(o.Side)
	c.ord_type = C.uint8_t(o.OrdType)
	if o.HasTif {
		c.has_tif = 1
		c.time_in_force = C.uint8_t(o.TimeInForce)
	}
	return a.req(C.fb_sdk_req_order_insert(a.handle, &c))
}

// ReqOrderCancel —— 撤单（SeqNum 自动分配）。
func (a *TraderApi) ReqOrderCancel(c *OrderCancel) error {
	var cc C.fb_cancel_t
	cc.seq_num = C.uint64_t(c.SeqNum)
	cc.cl_ord_id = C.uint64_t(c.ClOrdID)
	cc.orig_cl_ord_id = C.uint64_t(c.OrigClOrdID)
	cc.security_id = C.uint32_t(c.SecurityID)
	cc.account_id = C.uint32_t(c.AccountID)
	cc.market = C.uint8_t(c.Market)
	cc.side = C.uint8_t(c.Side)
	return a.req(C.fb_sdk_req_order_cancel(a.handle, &cc))
}

// ReqQueryAccount —— 资金查询（accountID=0 全部）。
func (a *TraderApi) ReqQueryAccount(accountID uint32) error {
	return a.req(C.fb_sdk_req_query_account(a.handle, C.uint32_t(accountID)))
}

// ReqQueryPosition —— 持仓查询。
func (a *TraderApi) ReqQueryPosition(accountID, securityID uint32) error {
	return a.req(C.fb_sdk_req_query_position(a.handle, C.uint32_t(accountID), C.uint32_t(securityID)))
}

// ReqQueryOrder —— 当日委托查询。
func (a *TraderApi) ReqQueryOrder(clOrdID uint64) error {
	return a.req(C.fb_sdk_req_query_order(a.handle, C.uint64_t(clOrdID)))
}

// ReqQueryTrade —— 当日成交查询。
func (a *TraderApi) ReqQueryTrade(clOrdID, execID uint64) error {
	return a.req(C.fb_sdk_req_query_trade(a.handle, C.uint64_t(clOrdID), C.uint64_t(execID)))
}

func goDecimal(d Decimal) C.fb_decimal_t {
	return C.fb_decimal_t{
		mantissa: C.int64_t(d.Mantissa),
		scale:    C.int8_t(d.Scale),
	}
}
