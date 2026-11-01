package fbsdk

/*
// 库路径由使用方经环境提供（模块缓存内不含 Rust 产物）：
//   CGO_LDFLAGS="-L<fbsdk-ffi cdylib 所在目录>"
// 仓库内开发用 make test（已自动注入）。
#cgo LDFLAGS: -lfbsdk_ffi
#cgo CFLAGS: -I${SRCDIR}
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include "fb_sdk.h"

// POD、配置、回调表和导出函数全部取自权威 fb_sdk.h；其中的
// FB_SDK_STATIC_ASSERT 会在每次 cgo 构建时执行。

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

*/
import "C"

import (
	"errors"
	"fmt"
	"log"
	"sync"
	"sync/atomic"
	"unsafe"
)

// 错误码（fbsdk-ffi/lib.rs 常量）。
const (
	rcOK             = 0
	rcNullHandle     = -1
	rcNotInitialized = -2
	rcAlreadyInit    = -3
	rcSendFailed     = -4
	rcPanic          = -99
)

// ABI 精确版本（fbsdk-ffi FB_SDK_ABI_VERSION；3 = 增加 fb_sdk_config_t）。
const abiVersion = 3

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

// ABIVersion —— 返回 Rust 核心 C ABI 版号（Go 绑定要求精确匹配 3）。
func ABIVersion() uint32 { return uint32(C.fb_sdk_abi_version()) }

// ---------------------------------------------------------------- 槽位表：C user_data → Go 状态

var (
	slotSeq   atomic.Int64
	slotTable sync.Map // int64 → *apiState
)

func slotNew(st *apiState) unsafe.Pointer {
	p := C.malloc(C.size_t(unsafe.Sizeof(C.int64_t(0))))
	if p == nil {
		return nil
	}
	id := slotSeq.Add(1)
	slotTable.Store(id, st)
	// C 内存：回调可能晚于 Go 对象释放到达前销毁，不传 Go 指针。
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
	if p == nil {
		return nil
	}
	v, ok := slotTable.Load(*(*int64)(p))
	if !ok {
		return nil
	}
	return v.(*apiState)
}

func recoverCallback(name string) {
	if value := recover(); value != nil {
		log.Printf("fbsdk: %s callback panic recovered: %v", name, value)
	}
}

// ---------------------------------------------------------------- Go 桥（Rust 回调线程 → Spi）

//export go_on_front_connected
func go_on_front_connected(userData unsafe.Pointer) {
	defer recoverCallback("OnFrontConnected")
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnFrontConnected()
		}
	}
}

//export go_on_disconnected
func go_on_disconnected(userData unsafe.Pointer, reason *C.char) {
	defer recoverCallback("OnDisconnected")
	if st := slotState(userData); st != nil {
		if spi := st.spi(); spi != nil {
			spi.OnDisconnected(C.GoString(reason))
		}
	}
}

//export go_on_order_confirm
func go_on_order_confirm(userData unsafe.Pointer, confirm *C.fb_confirm_t) {
	defer recoverCallback("OnOrderConfirm")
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
	defer recoverCallback("OnTrade")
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
	defer recoverCallback("OnCancelReject")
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
	defer recoverCallback("OnQueryAccountRsp")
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
	defer recoverCallback("OnQueryPositionRsp")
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
	defer recoverCallback("OnQueryOrderRsp")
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
	defer recoverCallback("OnQueryTradeRsp")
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
	mu      sync.Mutex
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

// TraderApi —— FB-SDK Trader API（Api/Spi 分离，CTP-like）。
//
// 断线自动重连、心跳维持、回报序号跟踪与缺口续传由 Rust 核心实现；
// 断线期间积压的请求作废，重连后由调用方重发。
// 生命周期与请求调用可从多个 goroutine 并发发起；Close 会阻止新调用并等待
// 已进入原生层的调用安全退出。用完必须 Close，释放 Rust 实例与回调槽位。
type TraderApi struct {
	mu       sync.Mutex
	handle   C.fb_sdk_handle
	userData unsafe.Pointer
	state    *apiState
	joined   bool
	closed   bool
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
	a.mu.Lock()
	defer a.mu.Unlock()
	if !a.closed && a.state != nil {
		a.state.setSpi(spi)
	}
}

// Init —— 启动（连接 → 登录 → 交易循环），立即返回；
// 连接结果经 OnFrontConnected / OnDisconnected 通知。
func (a *TraderApi) Init(addr string, cfg Config) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.closed || a.joined {
		return ErrClosed
	}
	if a.state == nil {
		return errors.New("fbsdk: 实例未由 Create 创建")
	}
	if a.state.spi() == nil {
		return errors.New("fbsdk: 必须先 RegisterSpi")
	}
	if a.userData != nil {
		return ErrAlreadyInit
	}
	if version := ABIVersion(); version != abiVersion {
		return fmt.Errorf("fbsdk: C ABI 版本不匹配（动态库 %d，Go 绑定 %d），请重新构建 fbsdk-ffi",
			version, abiVersion)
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
	if a.userData == nil {
		return errors.New("fbsdk: 分配回调槽位失败")
	}
	table := C.make_spi_table(a.userData)
	rc := C.fb_sdk_init(a.handle, cAddr, &cCfg, &table)
	if rc != rcOK {
		slotFree(a.userData)
		a.userData = nil
		return errFor(rc)
	}
	return nil
}

// Join —— 停止 SDK 并等待内部线程退出。不可在 Spi 回调内调用；原生层会拒绝并记日志。
func (a *TraderApi) Join() {
	a.mu.Lock()
	if a.closed {
		a.mu.Unlock()
		return
	}
	a.joined = true
	handle := a.handle
	a.mu.Unlock()
	if handle != nil {
		C.fb_sdk_join(handle)
	}
}

// Close —— Join 并销毁 Rust 实例（幂等；Join 后调用亦安全）。
func (a *TraderApi) Close() {
	a.mu.Lock()
	if a.closed {
		a.mu.Unlock()
		return
	}
	a.closed = true
	a.joined = true
	handle := a.handle
	userData := a.userData
	a.handle = nil
	a.userData = nil
	a.mu.Unlock()
	if handle != nil {
		C.fb_sdk_destroy(handle)
	}
	slotFree(userData)
}

// req —— 获取稳定句柄后进入 C ABI；Rust 句柄层协调并发请求与销毁。
func (a *TraderApi) req(call func(C.fb_sdk_handle) C.int) error {
	a.mu.Lock()
	if a.closed || a.joined || a.handle == nil {
		a.mu.Unlock()
		return ErrClosed
	}
	handle := a.handle
	a.mu.Unlock()
	rc := call(handle)
	if rc == rcNullHandle {
		a.mu.Lock()
		closed := a.closed || a.joined
		a.mu.Unlock()
		if closed {
			return ErrClosed
		}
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
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_order_insert(handle, &c)
	})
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
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_order_cancel(handle, &cc)
	})
}

// ReqQueryAccount —— 资金查询（accountID=0 全部）。
func (a *TraderApi) ReqQueryAccount(accountID uint32) error {
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_query_account(handle, C.uint32_t(accountID))
	})
}

// ReqQueryPosition —— 持仓查询。
func (a *TraderApi) ReqQueryPosition(accountID, securityID uint32) error {
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_query_position(handle, C.uint32_t(accountID), C.uint32_t(securityID))
	})
}

// ReqQueryOrder —— 当日委托查询。
func (a *TraderApi) ReqQueryOrder(clOrdID uint64) error {
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_query_order(handle, C.uint64_t(clOrdID))
	})
}

// ReqQueryTrade —— 当日成交查询。
func (a *TraderApi) ReqQueryTrade(clOrdID, execID uint64) error {
	return a.req(func(handle C.fb_sdk_handle) C.int {
		return C.fb_sdk_req_query_trade(handle, C.uint64_t(clOrdID), C.uint64_t(execID))
	})
}

func goDecimal(d Decimal) C.fb_decimal_t {
	return C.fb_decimal_t{
		mantissa: C.int64_t(d.Mantissa),
		scale:    C.int8_t(d.Scale),
	}
}
