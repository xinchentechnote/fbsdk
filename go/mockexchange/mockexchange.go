// Package mockexchange —— 极简 FCP（FB-SDK 协议）柜台服务端测试桩。
//
// 仅覆盖自动化测试所需的最小消息面（对齐 java/src/test/java/com/fbsdk/MockExchange.java
// 的角色）：Logon → LogonRsp；NewOrderSingle → 受理确认 + 全量成交；OrderCancel → 撤单拒绝；
// Heartbeat 忽略。协议常量与线格式以 fcp-proto v0.3.0 为准。
//
// 测试桩用途限定：不用作生产代码。
package mockexchange

import (
	"encoding/binary"
	"net"
	"sync"
	"sync/atomic"
)

// FlexBin 帧常量（flexbin/src/header.rs）。
const (
	magic0, magic1 = 0xE5, 0xF1 // MAGIC 0xF1E5 小端线序
	headerSize     = 12
	verMajor       = 1
	verMinor       = 0

	flagSchemaID uint16 = 1 << 1 // bit1：Optional Context（schema_id varint）
	flagFastpath uint16 = 1 << 4 // bit4：FastPath 模式
)

// FCP 消息类型。
const (
	MsgNewOrderSingle uint16 = 0x0040
	MsgOrderCancel    uint16 = 0x41
	MsgOrderConfirm   uint16 = 0x42
	MsgCancelReject   uint16 = 0x43
	MsgTrade          uint16 = 0x44
	MsgLogon          uint16 = 0x46
	MsgLogonRsp       uint16 = 0x47
	MsgHeartbeat      uint16 = 0x49
)

// 业务消息 schema_id（fcp-proto 各消息文件常量）。
const (
	schemaCnfm  uint64 = 0x103
	schemaCxRjt uint64 = 0x104
	schemaTrade uint64 = 0x105
)

// TLV wire type（flexbin/src/wire.rs）。
const (
	wireU16   = 0x06
	wireU32   = 0x08
	wireArray = 0x84
)

// TLV tag（fcp-proto/src/tags.rs 全局注册表）。
const (
	tagSessionStatus  = 22
	tagHeartBtInt     = 23
	tagTradeDate      = 28
	tagAccountBinding = 29
)

// 动作与订单状态原始值（与 fcp_proto::types 一致）。
const (
	ExecTypeAccept uint8 = 0
	StatusNew      uint8 = 0
	StatusFilled   uint8 = 2
)

// Order —— 桩收到的委托记录（断言用）。
type Order struct {
	ClOrdID    uint64
	SecurityID uint32
	AccountID  uint32
	PriceM     int64
	PriceScale int8
	Qty        int64
	Market     uint8
	Side       uint8
	OrdType    uint8
}

// Cancel —— 桩收到的撤单记录（断言用）。
type Cancel struct {
	ClOrdID     uint64
	OrigClOrdID uint64
	SecurityID  uint32
	Market      uint8
}

// Mock —— 柜台服务端桩。
type Mock struct {
	ln net.Listener

	mu      sync.Mutex
	orders  []Order
	cancels []Cancel

	reportSeq atomic.Int64 // 回报通道序号（连续分配，SDK 侧有缺口检测）
	execSeq   atomic.Int64 // 柜台成交编号
}

// Start —— 在 127.0.0.1 随机端口启动桩服务。
func Start() (*Mock, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	m := &Mock{ln: ln}
	go m.acceptLoop()
	return m, nil
}

// Addr —— 监听地址（供 SDK 连接）。
func (m *Mock) Addr() string { return m.ln.Addr().String() }

// Orders —— 已收委托快照。
func (m *Mock) Orders() []Order {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]Order(nil), m.orders...)
}

// Cancels —— 已收撤单快照。
func (m *Mock) Cancels() []Cancel {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]Cancel(nil), m.cancels...)
}

// Close —— 停止接受新连接（存量连接由 SDK 侧停机收尾）。
func (m *Mock) Close() { m.ln.Close() }

func (m *Mock) acceptLoop() {
	for {
		conn, err := m.ln.Accept()
		if err != nil {
			return
		}
		go m.serve(conn)
	}
}

func (m *Mock) serve(conn net.Conn) {
	defer conn.Close()
	buf := make([]byte, 0, 4096)
	tmp := make([]byte, 4096)
	for {
		n, err := conn.Read(tmp)
		if err != nil {
			return
		}
		buf = append(buf, tmp[:n]...)
		for {
			total, ok := frameLen(buf)
			if !ok || len(buf) < total {
				break
			}
			frame := append([]byte(nil), buf[:total]...)
			buf = buf[total:]
			m.handleFrame(conn, frame)
		}
	}
}

// frameLen —— 从缓冲头部解析整帧长度；头不完整返回 (0,false)。
func frameLen(buf []byte) (int, bool) {
	if len(buf) < headerSize {
		return 0, false
	}
	if buf[0] != magic0 || buf[1] != magic1 {
		return 0, false // 坏 magic：测试桩直接丢弃（不做重同步）
	}
	body := int(binary.LittleEndian.Uint32(buf[6:10]))
	flags := binary.LittleEndian.Uint16(buf[10:12])
	crc := 0
	if flags&0x08 != 0 { // CRC bit3
		crc = 4
	}
	return headerSize + body + crc, true
}

func (m *Mock) handleFrame(conn net.Conn, frame []byte) {
	msgType := binary.LittleEndian.Uint16(frame[4:6])
	flags := binary.LittleEndian.Uint16(frame[10:12])
	body := frame[headerSize:]
	if flags&flagSchemaID != 0 {
		_, n := uvarint(body) // 剥离 schema_id varint（桩按 msg_type 分派，不校验值）
		body = body[n:]
	}
	switch msgType {
	case MsgLogon:
		m.reply(conn, logonRspFrame())
	case MsgNewOrderSingle:
		m.onNewOrder(conn, body)
	case MsgOrderCancel:
		m.onCancel(conn, body)
	case MsgHeartbeat:
		// 忽略
	}
}

func (m *Mock) onNewOrder(conn net.Conn, body []byte) {
	if len(body) < 8+48 {
		return
	}
	f := body[8:] // FastPath 前缀：block u16 + schema_ver u16 + bitmap u32
	o := Order{
		ClOrdID:    binary.LittleEndian.Uint64(f[8:16]),
		Qty:        int64(binary.LittleEndian.Uint64(f[16:24])),
		PriceM:     int64(binary.LittleEndian.Uint64(f[24:32])),
		PriceScale: int8(f[32]),
		SecurityID: binary.LittleEndian.Uint32(f[36:40]),
		AccountID:  binary.LittleEndian.Uint32(f[40:44]),
		Market:     f[44],
		Side:       f[45],
		OrdType:    f[46],
	}
	m.mu.Lock()
	m.orders = append(m.orders, o)
	m.mu.Unlock()

	seq := m.reportSeq.Add(2) - 2 // 受理 + 成交各占一个回报序号
	execID := m.execSeq.Add(1)
	m.reply(conn, confirmFrame(uint64(seq+1), o.ClOrdID, uint64(o.Qty), uint64(o.Qty), 0,
		ExecTypeAccept, StatusNew, o.SecurityID, o.Market, o.Side))
	m.reply(conn, tradeFrame(uint64(seq+2), o.ClOrdID, uint64(execID), o.Qty, o.Qty, 0,
		o.PriceM, o.PriceScale, o.SecurityID, o.Market, o.Side, StatusFilled))
}

func (m *Mock) onCancel(conn net.Conn, body []byte) {
	if len(body) < 8+40 {
		return
	}
	f := body[8:]
	c := Cancel{
		ClOrdID:     binary.LittleEndian.Uint64(f[8:16]),
		OrigClOrdID: binary.LittleEndian.Uint64(f[16:24]),
		SecurityID:  binary.LittleEndian.Uint32(f[24:28]),
		Market:      f[32],
	}
	m.mu.Lock()
	m.cancels = append(m.cancels, c)
	m.mu.Unlock()
	m.reply(conn, cancelRejectFrame(uint64(m.reportSeq.Add(1)), c.ClOrdID, c.OrigClOrdID,
		0x20, StatusNew, c.Market, c.SecurityID))
}

func (m *Mock) reply(conn net.Conn, frame []byte) {
	_, _ = conn.Write(frame)
}

// ---------------------------------------------------------------- 帧组装

// frame —— FlexBin 组帧（无 CRC）：Header + [schema_id varint] + Body。
func frame(msgType uint16, schemaID uint64, body []byte) []byte {
	var payload []byte
	if schemaID != 0 {
		payload = appendUvarint(payload, schemaID) // Optional Context 紧跟 Header
	}
	payload = append(payload, body...)
	flags := uint16(0)
	if schemaID != 0 {
		flags = flagSchemaID | flagFastpath
	}
	out := make([]byte, headerSize, headerSize+len(payload))
	binary.LittleEndian.PutUint16(out[0:2], 0xF1E5)
	out[2] = verMajor
	out[3] = verMinor
	binary.LittleEndian.PutUint16(out[4:6], msgType)
	// body_length 覆盖 Context + Body
	binary.LittleEndian.PutUint32(out[6:10], uint32(len(payload)))
	binary.LittleEndian.PutUint16(out[10:12], flags)
	return append(out, payload...)
}

func appendUvarint(out []byte, v uint64) []byte {
	for v >= 0x80 {
		out = append(out, byte(v)|0x80)
		v >>= 7
	}
	return append(out, byte(v))
}

func uvarint(b []byte) (uint64, int) {
	var v uint64
	for i, x := range b {
		if x < 0x80 {
			return v | uint64(x)<<uint(i*7), i + 1
		}
		v |= uint64(x&0x7f) << uint(i*7)
	}
	return 0, 0
}

// fastpathBody —— 组 FastPath 体：8B 前缀（block/schema_ver/bitmap）+ 字段区。
func fastpathBody(blockLen int, bitmap uint32, fields []byte) []byte {
	var b []byte
	b = binary.LittleEndian.AppendUint16(b, uint16(blockLen))
	b = binary.LittleEndian.AppendUint16(b, 1) // schema_version
	b = binary.LittleEndian.AppendUint32(b, bitmap)
	return append(b, fields...)
}

// logonRspFrame —— LogonRsp：session_status=0 / trade_date / heart_bt_int=1 / 空绑定表。
func logonRspFrame() []byte {
	var b []byte
	b = tlvU16(b, tagSessionStatus, 0)
	b = tlvU32(b, tagTradeDate, 20_261_030)
	b = tlvU16(b, tagHeartBtInt, 1)
	// ARRAY<OBJECT>：payload = elem_wire u8 + count varint（空表 = 2 字节）
	b = append(b, tagAccountBinding, wireArray)
	b = appendUvarint(b, 2)
	b = append(b, 0x83, 0x00)
	return frame(MsgLogonRsp, 0, b)
}

func tlvU16(b []byte, tag uint64, v uint16) []byte {
	b = appendUvarint(b, tag)
	b = append(b, wireU16)
	return binary.LittleEndian.AppendUint16(b, v)
}

func tlvU32(b []byte, tag uint64, v uint32) []byte {
	b = appendUvarint(b, tag)
	b = append(b, wireU32)
	return binary.LittleEndian.AppendUint32(b, v)
}

// confirmFrame —— OrderConfirm fastpath（block 64；optional：orig bit0 / rej bit1，均缺省）。
func confirmFrame(seq, cl, qty, leaves, orig uint64, exec, status uint8, security uint32, market, side uint8) []byte {
	var f []byte
	f = binary.LittleEndian.AppendUint64(f, seq)
	f = binary.LittleEndian.AppendUint64(f, 0) // transact_time（桩不填）
	f = binary.LittleEndian.AppendUint64(f, cl)
	f = binary.LittleEndian.AppendUint64(f, orig) // optional 占位
	f = binary.LittleEndian.AppendUint64(f, qty)
	f = binary.LittleEndian.AppendUint64(f, leaves)
	f = binary.LittleEndian.AppendUint16(f, 0) // rej_reason optional 占位
	f = append(f, exec, status)
	f = binary.LittleEndian.AppendUint32(f, security)
	f = append(f, market, side)
	f = append(f, make([]byte, 6)...) // pad(6)
	return frame(MsgOrderConfirm, schemaCnfm, fastpathBody(64, 0, f))
}

// tradeFrame —— Trade fastpath（block 80）。
func tradeFrame(seq, cl, exec uint64, lastQty, cum, leaves int64, pxM int64, pxScale int8, security uint32, market, side, status uint8) []byte {
	var f []byte
	f = binary.LittleEndian.AppendUint64(f, seq)
	f = binary.LittleEndian.AppendUint64(f, 0) // transact_time
	f = binary.LittleEndian.AppendUint64(f, cl)
	f = binary.LittleEndian.AppendUint64(f, exec)
	f = binary.LittleEndian.AppendUint64(f, uint64(lastQty))
	f = binary.LittleEndian.AppendUint64(f, uint64(cum))
	f = binary.LittleEndian.AppendUint64(f, uint64(leaves))
	f = binary.LittleEndian.AppendUint64(f, uint64(pxM)) // decimal mantissa
	f = append(f, byte(pxScale))                         // decimal scale
	f = append(f, 0, 0, 0)                               // pad(3)
	f = binary.LittleEndian.AppendUint32(f, security)
	f = append(f, market, side, status)
	f = append(f, make([]byte, 5)...) // pad(5)
	return frame(MsgTrade, schemaTrade, fastpathBody(80, 0, f))
}

// cancelRejectFrame —— CancelReject fastpath（block 40；线序：security 在 reason 之前，
// 与 fcp-proto FIELD_SPEC 一致——按 POD 序写会被 SDK 解码成交错字段）。
func cancelRejectFrame(seq, cl, orig uint64, reason uint16, status, market uint8, security uint32) []byte {
	var f []byte
	f = binary.LittleEndian.AppendUint64(f, seq)
	f = binary.LittleEndian.AppendUint64(f, 0) // transact_time
	f = binary.LittleEndian.AppendUint64(f, cl)
	f = binary.LittleEndian.AppendUint64(f, orig)
	f = binary.LittleEndian.AppendUint32(f, security)
	f = binary.LittleEndian.AppendUint16(f, reason)
	f = append(f, status, market)
	return frame(MsgCancelReject, schemaCxRjt, fastpathBody(40, 0, f))
}
