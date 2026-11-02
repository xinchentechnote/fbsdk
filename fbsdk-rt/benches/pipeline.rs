//! 核心管线基准（criterion）。
//!
//! * `encode/*`：写线程每笔请求的实际工作量（`encode_fastpath_frame`）
//! * `decode/*`：IO 线程每条回报的实际工作量（`frame_len → Frame::decode → fcp_proto::decode`）
//! * `e2e/*`：mock 柜台 ↔ SDK 经真实 socket + IO/写/回调三线程的完整管线吞吐
//!   （订单回路 = 提交→线上→解码→序号跟踪→回调；回报洪泛 = 纯接收路径的持续吞吐）
//!
//! 运行：`cargo bench -p fbsdk-rt`。

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use fbsdk_rt::{FbTraderApi, SdkConfig, TraderSpi};
use fcp_proto::business::new_order_single::NewOrderSingle;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::business::trade::Trade;
use fcp_proto::types::{AccountID, ClOrdID, Market, OrdType, SecurityID, Side};
use fcp_proto::{decode, encode_fastpath_frame, FbSdkMsg, Incoming, SessionMsg};
use flexbin::limit::Limits;
use flexbin::{frame, Decimal};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 端到端基准每次迭代的消息数（保证单次迭代耗时在 ms 量级，压低线程调度噪声占比）。
const E2E_BATCH: u64 = 128;

// ---------------------------------------------------------------- 样本消息

/// 合成一笔限价单（参数量级与集成测试一致）。
fn sample_order(cl_ord_id: u64) -> NewOrderSingle {
    NewOrderSingle {
        seq_num: cl_ord_id,
        cl_ord_id: ClOrdID::new(cl_ord_id),
        order_qty: 100,
        price: Decimal::new(170055, -2),
        security_id: SecurityID::new(600519),
        account_id: AccountID::new(0),
        market: Market::Sse,
        side: Side::Buy,
        ord_type: OrdType::Limit,
        time_in_force: None,
    }
}

fn sample_confirm(seq_num: u64) -> OrderConfirm {
    OrderConfirm {
        seq_num,
        cl_ord_id: ClOrdID::new(seq_num),
        order_qty: 100,
        leaves_qty: 100,
        security_id: SecurityID::new(600519),
        ..Default::default()
    }
}

fn sample_trade(seq_num: u64) -> Trade {
    Trade {
        seq_num,
        cl_ord_id: ClOrdID::new(seq_num),
        last_qty: 100,
        cum_qty: 100,
        last_px: Decimal::new(170055, -2),
        security_id: SecurityID::new(600519),
        ..Default::default()
    }
}

fn encoded(msg: &impl fcp_proto::codec::FastPathEncode) -> Vec<u8> {
    let mut out = Vec::new();
    encode_fastpath_frame(msg, &mut out, false);
    out
}

// ---------------------------------------------------------------- 微基准：编码

fn bench_encode(c: &mut Criterion) {
    let mut g = c.benchmark_group("encode");
    let order = sample_order(1);
    let trade = sample_trade(1);
    let mut out = Vec::with_capacity(256);
    g.bench_function("new_order_single", |b| {
        b.iter(|| {
            out.clear();
            encode_fastpath_frame(std::hint::black_box(&order), &mut out, false);
            std::hint::black_box(out.len());
        })
    });
    g.bench_function("trade", |b| {
        b.iter(|| {
            out.clear();
            encode_fastpath_frame(std::hint::black_box(&trade), &mut out, false);
            std::hint::black_box(out.len());
        })
    });
    g.finish();
}

// ---------------------------------------------------------------- 微基准：解码

/// IO 线程对每条回报的实际工作量：frame_len 定界 → Frame::decode → 业务解码。
fn bench_decode(c: &mut Criterion) {
    let lim = Limits::default();
    let mut g = c.benchmark_group("decode");
    for (name, buf) in [
        ("order_confirm", encoded(&sample_confirm(1))),
        ("trade", encoded(&sample_trade(1))),
    ] {
        g.bench_function(name, |b| {
            b.iter(|| {
                let total = frame::frame_len(std::hint::black_box(&buf))
                    .unwrap()
                    .unwrap();
                let raw: Vec<u8> = buf[..total].to_vec();
                let f = frame::Frame::decode(&raw, &lim).unwrap();
                std::hint::black_box(decode(&f, &lim).unwrap());
            })
        });
    }
    g.finish();
}

// ---------------------------------------------------------------- 端到端基准

/// 回调计数桩：连接标志 + 确认计数（端到端迭代完成判定）。
#[derive(Clone, Default)]
struct CountingSpi {
    connected: Arc<AtomicBool>,
    confirms: Arc<AtomicU64>,
}

impl TraderSpi for CountingSpi {
    fn on_front_connected(&mut self) {
        self.connected.store(true, Ordering::Release);
    }
    fn on_disconnected(&mut self, _reason: &str) {}
    fn on_order_confirm(&mut self, _confirm: &OrderConfirm) {
        self.confirms.fetch_add(1, Ordering::AcqRel);
    }
    fn on_trade(&mut self, _trade: &Trade) {}
    fn on_cancel_reject(&mut self, _reject: &fcp_proto::business::cancel_reject::CancelReject) {}
}

/// 带截止时间的条件等待（基准里不允许无限自旋）。
fn wait_until(deadline: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < deadline,
            "bench wait timed out after {deadline:?}"
        );
        std::hint::spin_loop();
    }
}

fn bench_config() -> SdkConfig {
    SdkConfig {
        client_id: "bench-client".into(),
        token: String::new(),
        heart_bt_int: 0,
        last_report_seq: 0,
    }
}

/// mock 柜台（订单回路）：Logon 后把每笔 NewOrderSingle 回以 OrderConfirm
/// （回报序号本连接内自 1 递增，cl_ord_id 回显）。确认帧攒批落 socket——
/// 与 Java/C++ 侧 mock 同构，逐帧一次 write 的 syscall 开销会反压接收路径，
/// 使测量退化成 mock 自己的写吞吐。客户端断开即退出。
fn spawn_echo_server(listener: TcpListener) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("bench-mock-exchange".into())
        .spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let lim = Limits::default();
            let mut rbuf = Vec::with_capacity(4096);
            let mut out = Vec::with_capacity(32 * 1024);
            let mut report_seq = 0u64;
            let mut tmp = [0u8; 4096];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => rbuf.extend_from_slice(&tmp[..n]),
                }
                while let Ok(Some(total)) = frame::frame_len(&rbuf) {
                    if rbuf.len() < total {
                        break;
                    }
                    let raw: Vec<u8> = rbuf.drain(..total).collect();
                    let Ok(f) = frame::Frame::decode(&raw, &lim) else {
                        continue;
                    };
                    match decode(&f, &lim) {
                        Ok(Incoming::Session(SessionMsg::Logon(_))) => {
                            let rsp = fcp_proto::session::logon_rsp::LogonRsp {
                                session_status: fcp_proto::types::SessionStatus::SUCCESS,
                                trade_date: 20261102,
                                heart_bt_int: 5,
                                account_bindings: Vec::new(),
                                text: None,
                            };
                            fcp_proto::encode_tlv_frame(0x0047, &rsp, &mut out, false);
                        }
                        Ok(Incoming::Business(FbSdkMsg::NewOrderSingle(nos))) => {
                            report_seq += 1;
                            let confirm = OrderConfirm {
                                seq_num: report_seq,
                                cl_ord_id: nos.cl_ord_id,
                                ..sample_confirm(report_seq)
                            };
                            encode_fastpath_frame(&confirm, &mut out, false);
                        }
                        _ => {}
                    }
                }
                if !out.is_empty() && stream.write_all(&out).is_err() {
                    return;
                }
                out.clear();
            }
        })
        .unwrap()
}

/// 订单回路基准：提交→编码→线上→解码→SeqTracker→回调线程→SPI 计数，
/// 每次迭代 E2E_BATCH 笔，报告单笔端到端时延（回压自然平衡）。
fn bench_roundtrip(c: &mut Criterion) {
    let mut g = c.benchmark_group("e2e");
    g.throughput(Throughput::Elements(E2E_BATCH));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = spawn_echo_server(listener);

    let spi = CountingSpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, bench_config()).unwrap();
    wait_until(Duration::from_secs(5), || {
        spi.connected.load(Ordering::Acquire)
    });

    let cl_ord_id = AtomicU64::new(0);
    g.bench_function("order_roundtrip", |b| {
        b.iter(|| {
            let base = spi.confirms.load(Ordering::Acquire);
            for _ in 0..E2E_BATCH {
                let id = cl_ord_id.fetch_add(1, Ordering::Relaxed) + 1;
                api.req_order_insert(sample_order(id)).unwrap();
            }
            wait_until(Duration::from_secs(10), || {
                spi.confirms.load(Ordering::Acquire) >= base + E2E_BATCH
            });
        })
    });

    api.join();
    server.join().unwrap();
    g.finish();
}

/// 回报洪泛基准（纯接收路径）：mock 柜台持续满速推送 OrderConfirm，
/// 每次迭代测「E2E_BATCH 条回报送达回调线程」的耗时 → 解码 + 序号跟踪 +
/// 事件通道 + 回调分发的持续吞吐（条/秒由 criterion 按 Throughput 换算）。
fn bench_report_flood(c: &mut Criterion) {
    let mut g = c.benchmark_group("e2e");
    g.throughput(Throughput::Elements(E2E_BATCH));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = std::thread::Builder::new()
        .name("bench-mock-flood".into())
        .spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut batch = Vec::with_capacity(32 * 1024);
            let mut seq = 0u64;
            loop {
                if batch.len() >= 32 * 1024 - 128 {
                    if stream.write_all(&batch).is_err() {
                        return;
                    }
                    batch.clear();
                }
                seq += 1;
                let confirm = sample_confirm(seq);
                encode_fastpath_frame(&confirm, &mut batch, false);
            }
        })
        .unwrap();

    let spi = CountingSpi::default();
    let mut api = FbTraderApi::create();
    api.register_spi(spi.clone());
    api.init(&addr, bench_config()).unwrap();
    wait_until(Duration::from_secs(5), || {
        spi.connected.load(Ordering::Acquire)
    });

    g.bench_function("report_flood", |b| {
        b.iter(|| {
            let base = spi.confirms.load(Ordering::Acquire);
            wait_until(Duration::from_secs(10), || {
                spi.confirms.load(Ordering::Acquire) >= base + E2E_BATCH
            });
        })
    });

    api.join();
    server.join().unwrap();
    g.finish();
}

criterion_group!(
    benches,
    bench_encode,
    bench_decode,
    bench_roundtrip,
    bench_report_flood
);
criterion_main!(benches);
