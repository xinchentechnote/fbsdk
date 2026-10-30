package fbsdk

import (
	"os"
	"testing"
	"time"
)

// 真 counter-app 对接验收（fcounter 全链路；不经任何 mock）。
//
// 运行前置：counter-app 已启动且 ingress 可达（无交易所网关亦可——受理确认、
// 查询、本地拒绝均在柜台内闭环）：
//
//	cargo build --release -p counter-app && counter-app --config <conf> &
//	FBSDK_COUNTER_ADDR=127.0.0.1:9100 go test -race -run Live ./fbsdk/
//
// 未设置 FBSDK_COUNTER_ADDR 时跳过。
func TestLiveAgainstCounter(t *testing.T) {
	addr := os.Getenv("FBSDK_COUNTER_ADDR")
	if addr == "" {
		t.Skip("FBSDK_COUNTER_ADDR 未设置，跳过真柜台验收")
	}

	rec := &recorder{}
	api := Create()
	defer api.Close()
	api.RegisterSpi(rec.spi())

	if err := api.Init(addr, Config{ClientID: "go-live"}); err != nil {
		t.Fatalf("Init: %v", err)
	}
	if !waitFor(t, 5*time.Second, func() bool {
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return rec.connected > 0
	}, "未收到 OnFrontConnected") {
		rec.mu.Lock()
		t.Logf("诊断：connected=%d disconnects=%v", rec.connected, rec.disconn)
		rec.mu.Unlock()
		t.Fatal("未连上柜台")
	}

	// ① 下单：真柜台受理 → OrderConfirm（exec_type=0）
	const cl = 800_000_001
	if err := api.ReqOrderInsert(&NewOrderSingle{
		ClOrdID:    cl,
		OrderQty:   100,
		Price:      NewDecimal(17_000_000, -4),
		SecurityID: 600519,
		AccountID:  1,
		Market:     MarketSse,
		Side:       SideBuy,
		OrdType:    OrdTypeLimit,
	}); err != nil {
		t.Fatalf("ReqOrderInsert: %v", err)
	}
	waitFor(t, 5*time.Second, func() bool {
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return len(rec.confirms) >= 1
	}, "未收到受理确认")
	rec.mu.Lock()
	accept := rec.confirms[0]
	if accept.ClOrdID != cl || accept.ExecType != ExecTypeOrderConfirm ||
		accept.OrdStatus != OrdStatusNew || accept.SecurityID != 600519 {
		rec.mu.Unlock()
		t.Fatalf("受理确认字段不符: %+v", accept)
	}
	rec.mu.Unlock()

	// ② 撤单未知订单：真柜台 → CancelReject（0x0020 未知订单）
	if err := api.ReqOrderCancel(&OrderCancel{
		ClOrdID:     800_000_002,
		OrigClOrdID: 999_999_999,
		SecurityID:  600519,
		AccountID:   1,
		Market:      MarketSse,
		Side:        SideBuy,
	}); err != nil {
		t.Fatalf("ReqOrderCancel: %v", err)
	}
	waitFor(t, 5*time.Second, func() bool {
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return len(rec.rejects) >= 1
	}, "未收到撤单拒绝")
	rec.mu.Lock()
	rej := rec.rejects[0]
	if rej.OrigClOrdID != 999_999_999 || rej.CxlRejReason != 0x0020 {
		rec.mu.Unlock()
		t.Fatalf("撤单拒绝字段不符: %+v", rej)
	}
	rec.mu.Unlock()

	// ③ 资金查询：AccountRsp（is_last，金额 = 初始资金）
	if err := api.ReqQueryAccount(1); err != nil {
		t.Fatalf("ReqQueryAccount: %v", err)
	}
	waitFor(t, 5*time.Second, func() bool {
		rec.mu.Lock()
		defer rec.mu.Unlock()
		return len(rec.accounts) >= 1
	}, "未收到资金查询应答")
	rec.mu.Lock()
	acc := rec.accounts[0]
	rec.mu.Unlock()
	if acc.AccountID != 1 || !acc.IsLast || acc.TotalEquity.Mantissa == 0 {
		t.Fatalf("资金应答字段不符: %+v", acc)
	}
}
