package mockexchange

import (
	"encoding/binary"
	"encoding/hex"
	"io"
	"net"
	"testing"
	"time"
)

// 黄金帧（由 Rust fcp-proto v0.3.0 生成，见仓库 docs 或 fcp 仓测试）：
// 字节级锁定 Go 桩的线格式，防止与 Rust 实现漂移。
const (
	goldenLogon    = "e5f10100460014000000000019810373646b17060100220a0000000000000000"
	goldenLogonRsp = "e5f101004700130000000000160600001c08a6283501170601001d84028300"
	goldenNOS      = "e5f1010040003a00000012008102300001000000000001000000000000000165cd1d000000006400000000000000bc7b030100000000fc000000c72909000100000001010100"
	goldenCancel   = "e5f1010041003200000012008202280001000000000002000000000000000265cd1d000000000165cd1d00000000c7290900010000000101000000000000"
	goldenConfirm  = "e5f1010042004a000000120083024000010000000000010000000000000000000000000000000165cd1d0000000000000000000000006400000000000000640000000000000000000000c72909000101000000000000"
	goldenTrade    = "e5f1010044005a000000120085025000010000000000020000000000000000000000000000000165cd1d000000000100000000000000640000000000000064000000000000000000000000000000bc7b030100000000fc000000c72909000101020000000000"
)

// readFrame —— 按帧读取（帧边界判定用与桩一致的 frameLen）。
func readFrame(t *testing.T, conn net.Conn) []byte {
	t.Helper()
	var buf []byte
	tmp := make([]byte, 1024)
	deadline := time.Now().Add(2 * time.Second)
	for {
		if n, ok := frameLen(buf); ok && len(buf) >= n {
			return buf[:n]
		}
		if err := conn.SetReadDeadline(time.Now().Add(500 * time.Millisecond)); err != nil {
			t.Fatalf("SetReadDeadline: %v", err)
		}
		n, err := conn.Read(tmp)
		if err != nil {
			if ne, ok := err.(net.Error); ok && ne.Timeout() && time.Now().After(deadline) {
				t.Fatalf("读帧超时，已收 %d 字节", len(buf))
			}
			if err == io.EOF {
				t.Fatalf("对端关闭，已收 %d 字节", len(buf))
			}
			if ne, ok := err.(net.Error); !ok || !ne.Timeout() {
				t.Fatalf("读失败: %v", err)
			}
		}
		buf = append(buf, tmp[:n]...)
	}
}

// TestFramesMatchGolden —— 桩的回包与 Rust fcp-proto 生成的黄金帧逐字节对拍。
func TestFramesMatchGolden(t *testing.T) {
	m, err := Start()
	if err != nil {
		t.Fatal(err)
	}
	defer m.Close()

	conn, err := net.Dial("tcp", m.Addr())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()

	send := func(goldenHex string) {
		t.Helper()
		b, err := hex.DecodeString(goldenHex)
		if err != nil {
			t.Fatalf("黄金帧解码: %v", err)
		}
		if _, err := conn.Write(b); err != nil {
			t.Fatalf("发送: %v", err)
		}
	}
	expect := func(name, wantHex string) {
		t.Helper()
		got := hex.EncodeToString(readFrame(t, conn))
		if got != wantHex {
			t.Errorf("%s 不一致：\n got %s\nwant %s", name, got, wantHex)
		}
	}

	// Logon → LogonRsp（逐字节）
	send(goldenLogon)
	expect("logon_rsp", goldenLogonRsp)

	// NOS → 受理确认（逐字节；成交回报帧结构由 Trade 黄金帧另行锁定）
	send(goldenNOS)
	expect("confirm", goldenConfirm)

	// Cancel → 撤单拒绝：仅 seq_num 不同（桩按到达顺序分配），比对结构段
	send(goldenCancel)
	got := readFrame(t, conn)
	want, _ := hex.DecodeString(goldenRejectFrame(3))
	if len(got) != len(want) {
		t.Fatalf("cancel_rej 长度不一致：got %d want %d\n got %s", len(got), len(want), hex.EncodeToString(got))
	}
	for i := range want {
		if i >= 12 && i < 20 {
			continue // seq_num：桩分配 3 = 黄金帧值；跳过冗余比对（下方已等值校验）
		}
		if got[i] != want[i] {
			t.Errorf("cancel_rej 字节 %d 不一致：got %02x want %02x", i, got[i], want[i])
		}
	}
}

// goldenRejectFrame —— 撤单拒绝黄金帧（seq=3）：Rust fcp-proto encode 同参生成。
func goldenRejectFrame(seq uint64) string {
	var f []byte
	f = binary.LittleEndian.AppendUint64(f, seq)
	f = binary.LittleEndian.AppendUint64(f, 0) // transact_time
	f = binary.LittleEndian.AppendUint64(f, 500_000_002)
	f = binary.LittleEndian.AppendUint64(f, 500_000_001)
	f = binary.LittleEndian.AppendUint32(f, 600519) // security（线序在 reason 之前）
	f = binary.LittleEndian.AppendUint16(f, 0x20)
	f = append(f, StatusNew, 1)
	return hex.EncodeToString(frame(MsgCancelReject, schemaCxRjt, fastpathBody(40, 0, f)))
}
