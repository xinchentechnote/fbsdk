//! 会话级集成测试：mock TCP 柜台 ↔ fbsdk-rt 全链路（真实 socket + 线程模型）。
//!
//! mock 柜台用 fcp-proto 编码合成线帧，覆盖：携带认证配置的 Logon、
//! 下单请求/回报回路、回报缺口检测与 ReportSync 补发回放。

use fbsdk_rt::{FbTraderApi, SdkConfig, TraderSpi};
use fcp_proto::business::new_order_single::NewOrderSingle;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::session::logon_rsp::LogonRsp;
use fcp_proto::types::{AccountID, ClOrdID, Market, OrdType, SecurityID, SessionStatus, Side};
use fcp_proto::{decode, encode_fastpath_frame, FbSdkMsg, Incoming, SessionMsg};
use flexbin::limit::Limits;
use flexbin::{frame, Decimal};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 回调收集桩：事件转字符串入列表，供断言。
#[derive(Clone, Default)]
struct SpySpi {
    events: Arc<Mutex<Vec<String>>>,
}

impl SpySpi {
    fn has(&self, want: &str) -> bool {
        self.events.lock().unwrap().iter().any(|e| e == want)
    }
}

impl TraderSpi for SpySpi {
    fn on_front_connected(&mut self) {
        self.events.lock().unwrap().push("connected".into());
    }
    fn on_disconnected(&mut self, reason: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("disconnected:{reason}"));
    }
    fn on_order_confirm(&mut self, c: &OrderConfirm) {
        self.events
            .lock()
            .unwrap()
            .push(format!("confirm:{}", c.cl_ord_id.get()));
    }
    fn on_trade(&mut self, t: &fcp_proto::business::trade::Trade) {
        self.events
            .lock()
            .unwrap()
            .push(format!("trade:{}", t.seq_num));
    }
    fn on_cancel_reject(&mut self, r: &fcp_proto::business::cancel_reject::CancelReject) {
        self.events
            .lock()
            .unwrap()
            .push(format!("cancel_reject:{}", r.seq_num));
    }
}

/// 流式帧读取：跨调用保留半包缓冲（同一 TCP 段内的多帧不会被截断丢弃）。
struct FrameReader<'a> {
    stream: &'a mut TcpStream,
    buf: Vec<u8>,
}

impl<'a> FrameReader<'a> {
    fn new(stream: &'a mut TcpStream) -> Self {
        FrameReader {
            stream,
            buf: Vec::new(),
        }
    }

    /// 读出下一帧原始字节；对端关闭返回 None。
    fn next_raw(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Ok(Some(total)) = frame::frame_len(&self.buf) {
                if self.buf.len() >= total {
                    return Some(self.buf.drain(..total).collect());
                }
            }
            let mut tmp = [0u8; 4096];
            let n = self.stream.read(&mut tmp).ok()?;
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    /// 读出下一帧指定类型的帧（跳过心跳等穿插帧），返回原始字节，由调用方解码。
    fn next_of_type(&mut self, want_msg_type: u16) -> Option<Vec<u8>> {
        let lim = Limits::default();
        loop {
            let raw = self.next_raw()?;
            if let Ok(f) = frame::Frame::decode(&raw, &lim) {
                if f.header.msg_type == want_msg_type {
                    return Some(raw);
                }
            }
        }
    }
}

/// 轮询等待条件成立（最多 ~4s），避免测试里写睡眠。
fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn test_config() -> SdkConfig {
    SdkConfig {
        client_id: "it-client".into(),
        token: "tok-123".into(),
        heart_bt_int: 5,
        last_report_seq: 0,
    }
}

fn send_logon_rsp(stream: &mut TcpStream, status: SessionStatus) {
    let rsp = LogonRsp {
        session_status: status,
        trade_date: 20261102,
        heart_bt_int: 5,
        account_bindings: Vec::new(),
        text: (status != SessionStatus::SUCCESS).then_some("logon rejected"),
    };
    let mut out = Vec::new();
    fcp_proto::encode_tlv_frame(0x0047, &rsp, &mut out, false);
    stream.write_all(&out).unwrap();
}

#[test]
fn logon_auth_and_order_confirm_roundtrip() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let lim = Limits::default();
        let mut fr = FrameReader::new(&mut stream);

        // 首帧必须是携带认证配置的 Logon
        let raw = fr
            .next_of_type(fcp_proto::session::logon::MSG_TYPE)
            .expect("logon frame");
        let f = frame::Frame::decode(&raw, &lim).unwrap();
        match decode(&f, &lim).unwrap() {
            Incoming::Session(SessionMsg::Logon(l)) => {
                assert_eq!(l.client_id, "it-client");
                assert_eq!(l.token, Some(&b"tok-123"[..]));
                assert_eq!(l.heart_bt_int, Some(5));
            }
            other => panic!("expect logon, got {other:?}"),
        }
        send_logon_rsp(&mut *fr.stream, SessionStatus::SUCCESS);

        // 收到两笔下单请求（fastpath 业务帧）：seq_num 应由 SDK 自动分配为 1、2
        for (want_seq, want_cl_ord_id) in [(1u64, 100000001u64), (2, 100000002)] {
            let raw = fr
                .next_of_type(fcp_proto::business::new_order_single::MSG_TYPE)
                .expect("order frame");
            let f = frame::Frame::decode(&raw, &lim).unwrap();
            match decode(&f, &lim).unwrap() {
                Incoming::Business(FbSdkMsg::NewOrderSingle(nos)) => {
                    assert_eq!(nos.seq_num, want_seq, "seq_num should be sdk-assigned");
                    assert_eq!(nos.cl_ord_id.get(), want_cl_ord_id);
                    assert_eq!(nos.order_qty, 100);
                }
                other => panic!("expect new_order_single, got {other:?}"),
            }
        }
        let confirm = OrderConfirm {
            seq_num: 1,
            cl_ord_id: ClOrdID::new(100000001),
            order_qty: 100,
            leaves_qty: 100,
            security_id: SecurityID::new(600519),
            ..Default::default()
        };
        let mut out = Vec::new();
        encode_fastpath_frame(&confirm, &mut out, false);
        stream.write_all(&out).unwrap();

        // 客户端 drop → EOF
        let mut tmp = [0u8; 64];
        assert!(matches!(stream.read(&mut tmp), Ok(0) | Err(_)));
    });

    let spi = SpySpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, test_config()).unwrap();
    assert!(
        wait_for(|| spi.has("connected")),
        "should receive on_front_connected"
    );

    for cl_ord_id in [100000001u64, 100000002] {
        api.req_order_insert(NewOrderSingle {
            seq_num: 0, // SDK 自动分配
            cl_ord_id: ClOrdID::new(cl_ord_id),
            order_qty: 100,
            price: Decimal::new(170055, -2),
            security_id: SecurityID::new(600519),
            account_id: AccountID::new(0),
            market: Market::Sse,
            side: Side::Buy,
            ord_type: OrdType::Limit,
            time_in_force: None,
        })
        .unwrap();
    }

    assert!(
        wait_for(|| spi.has("confirm:100000001")),
        "should receive on_order_confirm, events={:?}",
        spi.events.lock().unwrap()
    );

    drop(api); // Drop 触发关停 → 服务端读到 EOF
    server.join().unwrap();
}

#[test]
fn report_gap_requests_resync_then_replays() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let lim = Limits::default();

        FrameReader::new(&mut stream)
            .next_of_type(fcp_proto::session::logon::MSG_TYPE)
            .expect("logon frame");
        send_logon_rsp(&mut stream, SessionStatus::SUCCESS);

        // 先发 seq=2（跳过 1，制造缺口）
        let confirm2 = OrderConfirm {
            seq_num: 2,
            cl_ord_id: ClOrdID::new(2),
            ..Default::default()
        };
        let mut out = Vec::new();
        encode_fastpath_frame(&confirm2, &mut out, false);
        stream.write_all(&out).unwrap();

        // 客户端必须请求从 1 补发（ReportSync）
        let mut fr = FrameReader::new(&mut stream);
        let raw = fr
            .next_of_type(fcp_proto::session::report_sync::MSG_TYPE)
            .expect("report_sync frame");
        let f = frame::Frame::decode(&raw, &lim).unwrap();
        match decode(&f, &lim).unwrap() {
            Incoming::Session(SessionMsg::ReportSync(r)) => assert_eq!(r.from_seq_num, 1),
            other => panic!("expect report_sync, got {other:?}"),
        }

        // 补发 seq=1 → 客户端应按序回放 1、2
        let confirm1 = OrderConfirm {
            seq_num: 1,
            cl_ord_id: ClOrdID::new(1),
            ..Default::default()
        };
        let mut out = Vec::new();
        encode_fastpath_frame(&confirm1, &mut out, false);
        stream.write_all(&out).unwrap();

        let mut tmp = [0u8; 64];
        let _ = stream.read(&mut tmp); // 等客户端退出
    });

    let spi = SpySpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, test_config()).unwrap();
    assert!(wait_for(|| spi.has("connected")));

    let replayed = wait_for(|| {
        let ev = spi.events.lock().unwrap();
        match (
            ev.iter().position(|e| e == "confirm:1"),
            ev.iter().position(|e| e == "confirm:2"),
        ) {
            (Some(a), Some(b)) => a < b,
            _ => false,
        }
    });
    assert!(
        replayed,
        "gap should replay confirm:1 then confirm:2, events={:?}",
        spi.events.lock().unwrap()
    );

    drop(api);
    server.join().unwrap();
}

#[test]
fn reconnect_resumes_report_seq() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let server = std::thread::spawn(move || {
        let lim = Limits::default();

        // 第一跳：Logon 续传序号应为配置初值 0，发 seq=1 后断开
        let (mut c1, _) = listener.accept().unwrap();
        let mut fr1 = FrameReader::new(&mut c1);
        let raw = fr1
            .next_of_type(fcp_proto::session::logon::MSG_TYPE)
            .expect("logon#1");
        let f = frame::Frame::decode(&raw, &lim).unwrap();
        match decode(&f, &lim).unwrap() {
            Incoming::Session(SessionMsg::Logon(l)) => assert_eq!(l.last_report_seq, 0),
            other => panic!("expect logon, got {other:?}"),
        }
        send_logon_rsp(&mut c1, SessionStatus::SUCCESS);
        let confirm1 = OrderConfirm {
            seq_num: 1,
            cl_ord_id: ClOrdID::new(1),
            ..Default::default()
        };
        let mut out = Vec::new();
        encode_fastpath_frame(&confirm1, &mut out, false);
        c1.write_all(&out).unwrap();
        drop(c1); // 断开第一跳 → 触发客户端自动重连

        // 第二跳：Logon 应携带已连续应用的回报序号 1，随后补发 seq=2
        let (mut c2, _) = listener.accept().unwrap();
        let mut fr2 = FrameReader::new(&mut c2);
        let raw = fr2
            .next_of_type(fcp_proto::session::logon::MSG_TYPE)
            .expect("logon#2");
        let f = frame::Frame::decode(&raw, &lim).unwrap();
        match decode(&f, &lim).unwrap() {
            Incoming::Session(SessionMsg::Logon(l)) => assert_eq!(l.last_report_seq, 1),
            other => panic!("expect logon, got {other:?}"),
        }
        send_logon_rsp(&mut c2, SessionStatus::SUCCESS);
        let confirm2 = OrderConfirm {
            seq_num: 2,
            cl_ord_id: ClOrdID::new(2),
            ..Default::default()
        };
        let mut out = Vec::new();
        encode_fastpath_frame(&confirm2, &mut out, false);
        c2.write_all(&out).unwrap();

        let mut tmp = [0u8; 64];
        let _ = c2.read(&mut tmp); // 等客户端退出
    });

    let spi = SpySpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, test_config()).unwrap();

    assert!(wait_for(|| spi.has("confirm:1")), "first session confirm:1");
    assert!(
        wait_for(|| spi
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.starts_with("disconnected:"))),
        "disconnect should be reported"
    );
    assert!(
        wait_for(|| spi
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.as_str() == "connected")
            .count()
            >= 2),
        "should reconnect, events={:?}",
        spi.events.lock().unwrap()
    );
    assert!(
        wait_for(|| spi.has("confirm:2")),
        "resumed session should deliver confirm:2, events={:?}",
        spi.events.lock().unwrap()
    );

    drop(api);
    server.join().unwrap();
}

#[test]
fn logon_rejection_is_fatal_without_false_connected() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        FrameReader::new(&mut stream)
            .next_of_type(fcp_proto::session::logon::MSG_TYPE)
            .expect("logon frame");
        send_logon_rsp(&mut stream, SessionStatus::AUTH_FAILED);
        std::thread::sleep(Duration::from_millis(300));
        listener.set_nonblocking(true).unwrap();
        assert!(
            matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "认证拒绝后不应自动重连"
        );
    });

    let spi = SpySpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, test_config()).unwrap();
    assert!(wait_for(|| {
        spi.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("logon rejected: status=1"))
    }));
    assert!(!spi.has("connected"), "认证失败不得暴露假就绪");

    api.join();
    server.join().unwrap();
}
