package fbsdk

import (
	"errors"
	"sync"
	"testing"
	"time"

	"github.com/xinchentechnote/fbsdk/go/mockexchange"
)

// recorder —— 线程安全的事件采集（回调在 Rust 回调线程触发）。
type recorder struct {
	mu        sync.Mutex
	connected int
	disconn   []string
	confirms  []*OrderConfirm
	trades    []*Trade
	rejects   []*CancelReject
	accounts  []*AccountRsp
}

func (r *recorder) spi() Spi { return r }

func (r *recorder) OnFrontConnected() {
	r.mu.Lock()
	r.connected++
	r.mu.Unlock()
}
func (r *recorder) OnDisconnected(reason string) {
	r.mu.Lock()
	r.disconn = append(r.disconn, reason)
	r.mu.Unlock()
}
func (r *recorder) OnOrderConfirm(c *OrderConfirm) {
	cp := *c
	r.mu.Lock()
	r.confirms = append(r.confirms, &cp)
	r.mu.Unlock()
}
func (r *recorder) OnTrade(t *Trade) {
	cp := *t
	r.mu.Lock()
	r.trades = append(r.trades, &cp)
	r.mu.Unlock()
}
func (r *recorder) OnCancelReject(x *CancelReject) {
	cp := *x
	r.mu.Lock()
	r.rejects = append(r.rejects, &cp)
	r.mu.Unlock()
}
func (r *recorder) OnQueryAccountRsp(x *AccountRsp) {
	cp := *x
	r.mu.Lock()
	r.accounts = append(r.accounts, &cp)
	r.mu.Unlock()
}
func (r *recorder) OnQueryPositionRsp(*PositionRsp) {}
func (r *recorder) OnQueryOrderRsp(*OrderQryRsp)    {}
func (r *recorder) OnQueryTradeRsp(*TradeQryRsp)    {}

func (r *recorder) snapshot() (conns int, confirms, trades int) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.connected, len(r.confirms), len(r.trades)
}

func waitFor(t *testing.T, timeout time.Duration, cond func() bool, msg string) bool {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if cond() {
			return true
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Logf("等待超时：%s", msg)
	return false
}

// TestABIVersion —— C ABI 与 Go 绑定精确匹配。
func TestABIVersion(t *testing.T) {
	if v := ABIVersion(); v != abiVersion {
		t.Fatalf("ABI 版本 %d != %d（先 cargo build -p fbsdk-ffi --release）", v, abiVersion)
	}
}

type panicSpi struct{ recorder }

func (p *panicSpi) OnFrontConnected() { panic("expected callback panic") }

type closeFromCallbackSpi struct {
	recorder
	api  *TraderApi
	done chan struct{}
}

func (s *closeFromCallbackSpi) OnFrontConnected() {
	s.api.Close()
	close(s.done)
}

func TestCallbackPanicIsRecovered(t *testing.T) {
	st := &apiState{spiImpl: &panicSpi{}}
	p := slotNew(st)
	defer slotFree(p)
	go_on_front_connected(p)
}

func TestCloseFromCallback(t *testing.T) {
	m, err := mockexchange.Start()
	if err != nil {
		t.Fatalf("mock 柜台启动失败: %v", err)
	}
	defer m.Close()

	api := Create()
	done := make(chan struct{})
	api.RegisterSpi(&closeFromCallbackSpi{api: api, done: done})
	if err := api.Init(m.Addr(), Config{ClientID: "go-close-callback"}); err != nil {
		t.Fatalf("Init: %v", err)
	}
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		t.Fatal("回调内 Close 超时")
	}
	if err := api.ReqQueryAccount(0); !errors.Is(err, ErrClosed) {
		t.Fatalf("回调内关闭后请求应返回 ErrClosed，得到 %v", err)
	}
}

// TestNotInitialized —— 未 Init 的请求返回 ErrNotInitialized。
func TestNotInitialized(t *testing.T) {
	api := Create()
	defer api.Close()
	if err := api.ReqQueryAccount(0); err != ErrNotInitialized {
		t.Fatalf("期望 ErrNotInitialized，得到 %v", err)
	}
}

// TestInitRequiresSpi —— 未注册回调时 Init 失败。
func TestInitRequiresSpi(t *testing.T) {
	api := Create()
	defer api.Close()
	if err := api.Init("127.0.0.1:1", Config{ClientID: "go-test"}); err == nil {
		t.Fatal("未 RegisterSpi 时 Init 应失败")
	}
}

// TestLoopbackOrderFlow —— 全链路回环：真 Rust 核心 ↔ mock 柜台桩。
// 连接登录 → 下单 → 受理确认 + 成交回报 → 撤单拒绝，逐字段断言。
func TestLoopbackOrderFlow(t *testing.T) {
	m, err := mockexchange.Start()
	if err != nil {
		t.Fatalf("mock 柜台启动失败: %v", err)
	}
	defer m.Close()

	rec := &recorder{}
	api := Create()
	defer api.Close()
	api.RegisterSpi(rec.spi())

	if err := api.Init(m.Addr(), Config{ClientID: "go-test"}); err != nil {
		t.Fatalf("Init: %v", err)
	}
	waitFor(t, 3*time.Second, func() bool {
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return rec.connected > 0
	}, "未收到 OnFrontConnected")

	const cl = 500_000_001
	if err := api.ReqOrderInsert(&NewOrderSingle{
		ClOrdID:    cl,
		OrderQty:   100,
		Price:      NewDecimal(17_005_500, -4), // 1700.55
		SecurityID: 600519,
		AccountID:  1,
		Market:     MarketSse,
		Side:       SideBuy,
		OrdType:    OrdTypeLimit,
	}); err != nil {
		t.Fatalf("ReqOrderInsert: %v", err)
	}
	if err := api.ReqOrderCancel(&OrderCancel{
		ClOrdID:     500_000_002,
		OrigClOrdID: cl,
		SecurityID:  600519,
		AccountID:   1,
		Market:      MarketSse,
		Side:        SideBuy,
	}); err != nil {
		t.Fatalf("ReqOrderCancel: %v", err)
	}

	// 受理确认 + 成交 + 撤单拒绝
	if !waitFor(t, 5*time.Second, func() bool {
		_, c, tr := rec.snapshot()
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return c >= 1 && tr >= 1 && len(rec.rejects) >= 1
	}, "回报不全") {
		rec.mu.Lock()
		t.Logf("诊断：connected=%d disconnects=%v confirms=%+v trades=%+v rejects=%+v mock_orders=%+v mock_cancels=%+v",
			rec.connected, rec.disconn, rec.confirms, rec.trades, rec.rejects, m.Orders(), m.Cancels())
		rec.mu.Unlock()
		t.Fatal("回报不全")
	}

	// 受理确认（exec_type=0）
	accept := rec.confirms[0]
	if accept.ClOrdID != cl || accept.ExecType != ExecTypeOrderConfirm ||
		accept.OrderQty != 100 || accept.LeavesQty != 100 || accept.SecurityID != 600519 {
		t.Fatalf("受理确认字段不符: %+v", accept)
	}
	// 成交回报（全量成交，价格回显）
	trade := rec.trades[0]
	if trade.ClOrdID != cl || trade.LastQty != 100 || trade.CumQty != 100 ||
		trade.LastPx.Mantissa != 17_005_500 || trade.LastPx.Scale != -4 ||
		trade.OrdStatus != OrdStatusFilled || trade.ExecID == 0 {
		t.Fatalf("成交回报字段不符: %+v", trade)
	}
	// 撤单拒绝（桩：未知单撤单 → 0x20）
	rej := rec.rejects[0]
	if rej.OrigClOrdID != cl || rej.CxlRejReason != 0x20 {
		t.Fatalf("撤单失败字段不符: %+v", rej)
	}
	// 桩侧确已收到委托与撤单
	if len(m.Orders()) != 1 || m.Orders()[0].ClOrdID != cl {
		t.Fatalf("桩收单不符: %+v", m.Orders())
	}
	if len(m.Cancels()) != 1 || m.Cancels()[0].OrigClOrdID != cl {
		t.Fatalf("桩收撤单不符: %+v", m.Cancels())
	}
}

// TestCloseIdempotent —— Close 幂等，重复调用不崩。
func TestCloseIdempotent(t *testing.T) {
	api := Create()
	api.RegisterSpi(&recorder{})
	if err := api.Init("127.0.0.1:1", Config{ClientID: "go-test"}); err != nil {
		t.Fatalf("Init: %v", err)
	}
	api.Close()
	api.Close()
	if err := api.ReqQueryAccount(1); err != ErrClosed {
		t.Fatalf("关闭后请求应返回 ErrClosed，得到 %v", err)
	}
}

// TestConcurrentCloseAndReq —— 请求与 Close 竞争时只返回稳定错误，不发生竞态或崩溃。
func TestConcurrentCloseAndReq(t *testing.T) {
	api := Create()
	var wg sync.WaitGroup
	for range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 1_000 {
				err := api.ReqQueryAccount(0)
				if !errors.Is(err, ErrNotInitialized) && !errors.Is(err, ErrClosed) {
					t.Errorf("并发请求返回意外错误: %v", err)
					return
				}
			}
		}()
	}
	api.Close()
	wg.Wait()
}
