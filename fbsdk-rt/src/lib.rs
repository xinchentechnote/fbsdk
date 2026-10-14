//! # fbsdk-rt
//!
//! FB-SDK Trader SDK 运行时（CTP-like）。
//!
//! * **Api/Spi 分离**：`FbTraderApi`（线程安全请求接口）+ `TraderSpi`（用户回调 trait）
//! * **IO/回调线程隔离**：IO 线程只做网络读写，回调线程只做 Spi 分发
//! * 生命周期：`create → register_spi → init(addr, config) →（交易）→ join`
//!
//! 实现形态：同步阻塞 IO + mpsc 双通道（请求→IO / 事件→回调），保持最简正确结构。

#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod spi;

pub use spi::{
    QueryAccountRspOwned, QueryOrderRspOwned, QueryPositionRspOwned, QueryTradeRspOwned, TraderSpi,
};

use fcp_proto::business::cancel_reject::CancelReject;
use fcp_proto::business::new_order_single::NewOrderSingle;
use fcp_proto::business::order_cancel::OrderCancel;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::business::trade::Trade;
use fcp_proto::codec::encode_fastpath_frame;
use fcp_proto::session::heartbeat::Heartbeat;
use fcp_proto::session::logon::Logon;
use fcp_proto::session::query_account::QueryAccount;
use fcp_proto::session::query_order::QueryOrder;
use fcp_proto::session::query_position::QueryPosition;
use fcp_proto::session::query_trade::QueryTrade;
use fcp_proto::session::report_sync::ReportSync;

use fcp_proto::{decode, FbSdkMsg, Incoming, SessionMsg};
use flexbin::frame::{self, Frame};
use flexbin::limit::Limits;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// SDK 配置。
#[derive(Clone, Debug, Default)]
pub struct SdkConfig {
    /// SDK/策略实例标识（不可为空）
    pub client_id: String,
    /// 认证凭据（空串 = 不携带，匿名登录）
    pub token: String,
    /// 建议心跳间隔（秒；0 = 使用柜台协商值）
    pub heart_bt_int: u16,
    /// 上次连续收到的最大回报序号（断线恢复）
    pub last_report_seq: u64,
}

/// 请求消息（任意线程 → IO 线程）。
enum Req {
    Order(NewOrderSingle),
    Cancel(OrderCancel),
    QueryAccount(u32),
    QueryPosition(u32, u32),
    QueryOrder(u64),
    QueryTrade(u64, u64),
}

/// 事件（IO 线程 → 回调线程）。
#[derive(Clone)]
enum Evt {
    Connected,
    Disconnected(String),
    OrderConfirm(OrderConfirm),
    Trade(Trade),
    CancelReject(CancelReject),
    QueryAccountRsp(QueryAccountRspOwned),
    QueryPositionRsp(QueryPositionRspOwned),
    QueryOrderRsp(QueryOrderRspOwned),
    QueryTradeRsp(QueryTradeRspOwned),
}

/// FB-SDK Trader API（CTP-like，线程安全）。
pub struct FbTraderApi {
    req_tx: Option<std::sync::mpsc::Sender<Req>>,
    shutdown: Arc<AtomicBool>,
    io: Option<std::thread::JoinHandle<()>>,
    writer: Option<std::thread::JoinHandle<()>>,
    cb: Option<std::thread::JoinHandle<()>>,
    seq: Arc<AtomicU64>,
    spi: Option<Box<dyn TraderSpi>>,
}

impl FbTraderApi {
    /// 创建 API 实例。
    pub fn create() -> Self {
        FbTraderApi {
            req_tx: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            io: None,
            writer: None,
            cb: None,
            seq: Arc::new(AtomicU64::new(0)),
            spi: None,
        }
    }

    /// 注册回调（init 之前）。
    pub fn register_spi(&mut self, spi: impl TraderSpi) {
        self.spi = Some(Box::new(spi));
    }

    /// 是否已 init（join/drop 之后为 false，可重新 register + init）。
    pub fn is_initialized(&self) -> bool {
        self.req_tx.is_some()
    }

    /// 启动（连接 → 登录 → 交易循环）。**立即返回**，不阻塞；
    /// 连接结果经 `on_front_connected` / `on_disconnected` 回调通知。
    pub fn init(&mut self, addr: &str, config: SdkConfig) -> Result<(), String> {
        if self.is_initialized() {
            return Err("已初始化，禁止重复 init".into());
        }
        if config.client_id.is_empty() {
            return Err("client_id 不能为空".into());
        }
        let addr = addr.to_string();
        let spi = self.spi.take().ok_or("必须先 register_spi")?;
        let (req_tx, req_rx) = std::sync::mpsc::channel::<Req>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<Evt>();
        let shutdown = Arc::clone(&self.shutdown);

        let writer_slot: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));
        let io = std::thread::Builder::new()
            .name("fbsdk-io".to_string())
            .spawn({
                let writer_slot = Arc::clone(&writer_slot);
                move || io_loop(&addr, config, req_rx, evt_tx, &shutdown, &writer_slot)
            })
            .map_err(|e| e.to_string())?;
        let writer = writer_slot.lock().unwrap().take();

        let cb = std::thread::Builder::new()
            .name("fbsdk-cb".to_string())
            .spawn(move || cb_loop(spi, evt_rx))
            .map_err(|e| e.to_string())?;

        self.io = Some(io);
        self.writer = writer;
        self.cb = Some(cb);
        self.req_tx = Some(req_tx);
        Ok(())
    }

    /// 阻塞等待会话结束（CTP Join 同款：**被动**等待断线/对端关闭，不主动停止
    /// SDK）。主动停止请直接 drop 实例（Drop 内部触发关停）。
    ///
    /// 不可在 SPI 回调线程上调用——会 join 回调线程自身而死锁。
    pub fn join(&mut self) {
        if let Some(t) = self.io.take() {
            let _ = t.join();
        }
        // io 已退出：关闭请求通道令写线程退出
        self.req_tx = None;
        if let Some(t) = self.writer.take() {
            let _ = t.join();
        }
        if let Some(t) = self.cb.take() {
            let _ = t.join();
        }
    }

    /// 下单。
    pub fn req_order_insert(&self, order: NewOrderSingle) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::Order(order))
            .map_err(|e| e.to_string())
    }

    /// 撤单。
    pub fn req_order_cancel(&self, cancel: OrderCancel) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::Cancel(cancel))
            .map_err(|e| e.to_string())
    }

    /// 下一出向序号。
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 资金查询（account_id=0 全部）。
    pub fn req_query_account(&self, account_id: u32) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::QueryAccount(account_id))
            .map_err(|e| e.to_string())
    }

    /// 持仓查询。
    pub fn req_query_position(&self, account_id: u32, security_id: u32) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::QueryPosition(account_id, security_id))
            .map_err(|e| e.to_string())
    }

    /// 当日委托查询。
    pub fn req_query_order(&self, cl_ord_id: u64) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::QueryOrder(cl_ord_id))
            .map_err(|e| e.to_string())
    }

    /// 当日成交查询。
    pub fn req_query_trade(&self, cl_ord_id: u64, exec_id: u64) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::QueryTrade(cl_ord_id, exec_id))
            .map_err(|e| e.to_string())
    }
}

impl Drop for FbTraderApi {
    fn drop(&mut self) {
        // 触发关停但不 join：可能正在回调线程上被 drop，join 自身会死锁；
        // 各线程在 shutdown 置位/请求通道关闭后随即自行退出。
        self.shutdown.store(true, Ordering::Release);
        self.req_tx = None;
    }
}

// ---------------------------------------------------------------- IO 线程

/// 回报序号跟踪器：缺口检测 + 有界 holdback 按序回放（协议 §9.7）。
/// 缺口长时间未补齐（holdback 超过 [`MAX_HOLDBACK`]）标记 overflow，由 IO 线程断开。
struct SeqTracker {
    last_applied: u64,
    holdback: std::collections::BTreeMap<u64, Evt>,
    /// holdback 超限标记（只置位不清除；置位后应由上层断开会话）
    overflowed: bool,
}

/// holdback 缓存上限：柜台长时间不补缺口说明会话已异常，继续缓存只会堆积内存。
const MAX_HOLDBACK: usize = 4096;

impl SeqTracker {
    fn new() -> Self {
        SeqTracker {
            last_applied: 0,
            holdback: std::collections::BTreeMap::new(),
            overflowed: false,
        }
    }
    /// 投喂回报事件：返回**可按序分发**的事件序列。
    /// 重复（≤last）→ 空；缺口 → 缓存并要求发 ReportSync(last+1)。
    fn feed(&mut self, seq: u64, evt: Evt) -> (Vec<Evt>, Option<u64>) {
        if seq <= self.last_applied {
            return (Vec::new(), None); // 重复丢弃
        }
        self.holdback.insert(seq, evt);
        let mut out = Vec::new();
        while let Some(next) = self.holdback.remove(&(self.last_applied + 1)) {
            self.last_applied += 1;
            out.push(next);
        }
        if self.holdback.len() > MAX_HOLDBACK {
            self.overflowed = true;
        }
        let sync = if !out.is_empty() {
            None // 补齐了
        } else {
            Some(self.last_applied + 1) // 真缺口：请求补发
        };
        (out, sync)
    }
    /// 是否存在未补齐的缺口。
    fn has_gap(&self) -> bool {
        !self.holdback.is_empty()
    }
    /// 缺口待补的起始序号。
    fn next_needed(&self) -> u64 {
        self.last_applied + 1
    }
}

/// 连接 + 读循环；返回出向写线程句柄（连接失败时为 None）。
///
/// 读/写分线程：请求经 mpsc 由写线程直接落 socket，不等读超时轮询窗口。
fn io_loop(
    addr: &str,
    cfg: SdkConfig,
    req_rx: std::sync::mpsc::Receiver<Req>,
    evt_tx: std::sync::mpsc::Sender<Evt>,
    shutdown: &Arc<AtomicBool>,
    writer_slot: &Mutex<Option<std::thread::JoinHandle<()>>>,
) {
    // 心跳间隔（秒）：Logon 协商 heart_bt_int，未协商（0）取默认；发送侧取 2 倍宽限
    let hb_secs = if cfg.heart_bt_int == 0 {
        SDK_HEARTBEAT_SECS
    } else {
        (cfg.heart_bt_int as u64) * 2
    };
    let mut stream = match TcpStream::connect(addr) {
        Ok(s) => s,
        Err(e) => {
            let _ = evt_tx.send(Evt::Disconnected(format!("connect: {e}")));
            return;
        }
    };
    stream.set_nodelay(true).ok();
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .ok();
    let _ = evt_tx.send(Evt::Connected);

    let lim = Limits::default();
    let mut rbuf = Vec::with_capacity(4096);
    let mut seq_tracker = SeqTracker::new();

    // 发送 Logon（登录帧先于写线程启动落盘，保证线上首帧为 Logon）
    let logon = Logon {
        client_id: cfg.client_id.as_str(),
        token: if cfg.token.is_empty() {
            None
        } else {
            Some(cfg.token.as_bytes())
        },
        heart_bt_int: if cfg.heart_bt_int == 0 {
            None
        } else {
            Some(cfg.heart_bt_int)
        },
        client_version: None,
        last_report_seq: cfg.last_report_seq,
    };
    let mut out = Vec::new();
    fcp_proto::encode_tlv_frame(0x0046, &logon, &mut out, false);
    if stream.write_all(&out).is_err() {
        let _ = evt_tx.send(Evt::Disconnected("logon write".into()));
        return;
    }

    // 出向写线程：请求一到即写
    let wstream = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            let _ = evt_tx.send(Evt::Disconnected(format!("try_clone: {e}")));
            return;
        }
    };
    let w_evt = evt_tx.clone();
    let w_shutdown = Arc::clone(shutdown);
    let writer = std::thread::Builder::new()
        .name("fbsdk-io-writer".to_string())
        .spawn(move || writer_loop(req_rx, wstream, w_evt, w_shutdown, hb_secs))
        .ok();
    *writer_slot.lock().unwrap() = writer;

    // 接收侧活性：最近一次收到对端字节的时刻；超过宽限未收到任何字节视为会话死亡
    // （半开连接对端宕机/网络静默断开时，读本线程不会自然报错）
    let liveness = Duration::from_secs((hb_secs * 3).max(5));
    let mut last_recv = std::time::Instant::now();
    // 已发出 ReportSync 的缺口（from_seq, 发出时刻）：超时未补齐则重发
    let mut gap_sync: Option<(u64, std::time::Instant)> = None;

    while !shutdown.load(Ordering::Relaxed) {
        // 读
        let mut tmp = [0u8; 4096];
        match stream.read(&mut tmp) {
            Ok(0) => {
                let _ = evt_tx.send(Evt::Disconnected("eof".into()));
                return;
            }
            Ok(n) => {
                last_recv = std::time::Instant::now();
                rbuf.extend_from_slice(&tmp[..n]);
                while let Ok(Some(total)) = frame::frame_len(&rbuf) {
                    if rbuf.len() < total {
                        break;
                    }
                    let raw: Vec<u8> = rbuf.drain(..total).collect();
                    if let Ok(f) = Frame::decode(&raw, &lim) {
                        match decode(&f, &lim) {
                            Ok(Incoming::Business(b)) => {
                                dispatch_biz(
                                    b,
                                    &evt_tx,
                                    &mut seq_tracker,
                                    &mut stream,
                                    &mut gap_sync,
                                );
                                if seq_tracker.overflowed {
                                    let _ = evt_tx
                                        .send(Evt::Disconnected("report seq gap overflow".into()));
                                    return;
                                }
                            }
                            Ok(Incoming::Session(SessionMsg::QueryAccountRsp(r))) => {
                                let _ = evt_tx.send(Evt::QueryAccountRsp(QueryAccountRspOwned {
                                    session_status: r.session_status,
                                    account_id: r.account_id,
                                    market: r.market,
                                    available: r.available,
                                    frozen: r.frozen,
                                    total_equity: r.total_equity,
                                    currency: r.currency.map(|s| s.to_string()),
                                    is_last: r.is_last,
                                }));
                            }
                            Ok(Incoming::Session(SessionMsg::QueryPositionRsp(r))) => {
                                let _ = evt_tx.send(Evt::QueryPositionRsp(QueryPositionRspOwned {
                                    session_status: r.session_status,
                                    account_id: r.account_id,
                                    security_id: r.security_id,
                                    market: r.market,
                                    total_qty: r.total_qty,
                                    leaves_qty: r.leaves_qty,
                                    frozen_qty: r.frozen_qty,
                                    cost_price: r.cost_price,
                                    market_px: r.market_px,
                                    pnl: r.pnl,
                                    is_last: r.is_last,
                                }));
                            }
                            Ok(Incoming::Session(SessionMsg::QueryOrderRsp(r))) => {
                                let _ = evt_tx.send(Evt::QueryOrderRsp(QueryOrderRspOwned {
                                    session_status: r.session_status,
                                    cl_ord_id: r.cl_ord_id,
                                    security_id: r.security_id,
                                    market: r.market,
                                    side: r.side.raw(),
                                    ord_status: r.ord_status.raw(),
                                    price: r.price,
                                    order_qty: r.order_qty,
                                    cum_qty: r.cum_qty,
                                    leaves_qty: r.leaves_qty,
                                    transact_time: r.transact_time.as_nanos(),
                                    is_last: r.is_last,
                                }));
                            }
                            Ok(Incoming::Session(SessionMsg::QueryTradeRsp(r))) => {
                                let _ = evt_tx.send(Evt::QueryTradeRsp(QueryTradeRspOwned {
                                    session_status: r.session_status,
                                    cl_ord_id: r.cl_ord_id,
                                    exec_id: r.exec_id,
                                    security_id: r.security_id,
                                    market: r.market,
                                    side: r.side.raw(),
                                    last_px: r.last_px,
                                    last_qty: r.last_qty,
                                    transact_time: r.transact_time.as_nanos(),
                                    is_last: r.is_last,
                                }));
                            }
                            Ok(Incoming::Session(_)) => {} // 心跳等
                            Err(e) => eprintln!("fbsdk-io decode: {e}"),
                        }
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // 活性检测：宽限期内未收到任何字节 → 断开（交由上层重连）
                if last_recv.elapsed() >= liveness {
                    let _ = evt_tx.send(Evt::Disconnected(format!(
                        "liveness timeout: no data for {}s",
                        liveness.as_secs()
                    )));
                    return;
                }
                // 缺口补发重试：ReportSync 发出超过 1s 仍未补齐 → 按当前
                // 缺口起点重发（部分补齐后 last_applied 已推进）
                if let Some((_, since)) = gap_sync {
                    if since.elapsed() >= Duration::from_secs(1) {
                        let from = seq_tracker.next_needed();
                        send_report_sync(from, &mut stream);
                        gap_sync = Some((from, std::time::Instant::now()));
                    }
                }
            }
            Err(e) => {
                let _ = evt_tx.send(Evt::Disconnected(format!("read: {e}")));
                return;
            }
        }
    }
}

/// 心跳间隔默认值（秒）：Logon 未协商 heart_bt_int（=0）时使用；
/// 协商值取 2 倍作发送宽限。
const SDK_HEARTBEAT_SECS: u64 = 2;

/// 出向写线程：阻塞等请求，立即编码落 socket（超时仅用于周期检查 shutdown
/// 与发送心跳——FCP §9.5，空闲期定时 Heartbeat 维持会话活性）。
fn writer_loop(
    req_rx: std::sync::mpsc::Receiver<Req>,
    mut stream: TcpStream,
    evt_tx: std::sync::mpsc::Sender<Evt>,
    shutdown: Arc<AtomicBool>,
    hb_secs: u64,
) {
    let mut last_heartbeat = std::time::Instant::now();
    while !shutdown.load(Ordering::Relaxed) {
        match req_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(req) => {
                let mut out = Vec::new();
                match req {
                    Req::Order(m) => encode_fastpath_frame(&m, &mut out, false),
                    Req::Cancel(m) => encode_fastpath_frame(&m, &mut out, false),
                    Req::QueryAccount(account) => {
                        let q = QueryAccount {
                            account_id: account,
                        };
                        fcp_proto::encode_tlv_frame(0x0050, &q, &mut out, false);
                    }
                    Req::QueryPosition(account, security) => {
                        let q = QueryPosition {
                            account_id: account,
                            security_id: security,
                        };
                        fcp_proto::encode_tlv_frame(0x0052, &q, &mut out, false);
                    }
                    Req::QueryOrder(cl) => {
                        let q = QueryOrder { cl_ord_id: cl };
                        fcp_proto::encode_tlv_frame(0x0054, &q, &mut out, false);
                    }
                    Req::QueryTrade(cl, exec) => {
                        let q = QueryTrade {
                            cl_ord_id: cl,
                            exec_id: exec,
                        };
                        fcp_proto::encode_tlv_frame(0x0056, &q, &mut out, false);
                    }
                }
                if stream.write_all(&out).is_err() {
                    let _ = evt_tx.send(Evt::Disconnected("write".into()));
                    return;
                }
                last_heartbeat = std::time::Instant::now();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // 空闲期心跳（发单频繁时由 Ok 分支刷新计时，不额外发送）
                if last_heartbeat.elapsed() >= Duration::from_secs(hb_secs) {
                    let hb = Heartbeat {
                        last_recv_seq_num: 0,
                    };
                    let mut out = Vec::new();
                    fcp_proto::encode_tlv_frame(0x0049, &hb, &mut out, false);
                    if stream.write_all(&out).is_err() {
                        let _ = evt_tx.send(Evt::Disconnected("heartbeat write".into()));
                        return;
                    }
                    last_heartbeat = std::time::Instant::now();
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn dispatch_biz(
    b: FbSdkMsg,
    evt_tx: &std::sync::mpsc::Sender<Evt>,
    tracker: &mut SeqTracker,
    stream: &mut TcpStream,
    gap_sync: &mut Option<(u64, std::time::Instant)>,
) {
    let (seq, evt) = match b {
        FbSdkMsg::OrderConfirm(c) => (c.seq_num, Evt::OrderConfirm(c)),
        FbSdkMsg::Trade(t) => (t.seq_num, Evt::Trade(t)),
        FbSdkMsg::CancelReject(r) => (r.seq_num, Evt::CancelReject(r)),
        _ => return,
    };
    let (ready, sync_from) = tracker.feed(seq, evt);
    for e in ready {
        let _ = evt_tx.send(e);
    }
    if let Some(from) = sync_from {
        // 缺口：请求柜台从 from 补发（协议 §9.6）
        send_report_sync(from, stream);
        *gap_sync = Some((from, std::time::Instant::now()));
    } else if !tracker.has_gap() {
        *gap_sync = None; // 缺口已补齐，停止重发
    }
}

/// 请求柜台从 from 起补发回报（协议 §9.6）。
fn send_report_sync(from: u64, stream: &mut TcpStream) {
    let sync = ReportSync { from_seq_num: from };
    let mut out = Vec::new();
    fcp_proto::encode_tlv_frame(0x004A, &sync, &mut out, false);
    let _ = stream.write_all(&out);
}

// ---------------------------------------------------------------- 回调线程

fn cb_loop(mut spi: Box<dyn TraderSpi>, evt_rx: std::sync::mpsc::Receiver<Evt>) {
    while let Ok(evt) = evt_rx.recv() {
        match evt {
            Evt::Connected => spi.on_front_connected(),
            Evt::Disconnected(r) => spi.on_disconnected(&r),
            Evt::OrderConfirm(c) => spi.on_order_confirm(&c),
            Evt::Trade(t) => spi.on_trade(&t),
            Evt::CancelReject(r) => spi.on_cancel_reject(&r),
            Evt::QueryAccountRsp(r) => spi.on_query_account_rsp(&r),
            Evt::QueryPositionRsp(r) => spi.on_query_position_rsp(&r),
            Evt::QueryOrderRsp(r) => spi.on_query_order_rsp(&r),
            Evt::QueryTradeRsp(r) => spi.on_query_trade_rsp(&r),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fcp_proto::business::order_confirm::OrderConfirm;

    fn evt() -> Evt {
        Evt::OrderConfirm(OrderConfirm::default())
    }

    #[test]
    fn seq_tracker_in_order_and_duplicates() {
        let mut t = SeqTracker::new();
        let (out, sync) = t.feed(1, evt());
        assert_eq!(out.len(), 1);
        assert_eq!(sync, None);
        assert!(!t.has_gap());

        // 重复投喂（≤last）→ 丢弃
        let (out, sync) = t.feed(1, evt());
        assert!(out.is_empty());
        assert_eq!(sync, None);
    }

    #[test]
    fn seq_tracker_gap_holds_then_replays_in_order() {
        let mut t = SeqTracker::new();

        // 跳过 1 直接收 3 → 缓存并请求从 1 补发
        let (out, sync) = t.feed(3, evt());
        assert!(out.is_empty());
        assert_eq!(sync, Some(1));
        assert!(t.has_gap());
        assert_eq!(t.next_needed(), 1);

        // 补 2 仍缺 1 → 继续缓存，重申补发请求
        let (out, sync) = t.feed(2, evt());
        assert!(out.is_empty());
        assert_eq!(sync, Some(1));

        // 补 1 → 1/2/3 按序回放
        let (out, sync) = t.feed(1, evt());
        assert_eq!(out.len(), 3);
        assert_eq!(sync, None);
        assert!(!t.has_gap());
    }

    #[test]
    fn seq_tracker_overflow_flags_when_gap_persists() {
        let mut t = SeqTracker::new();
        // 永不补 1，持续投喂 2..=MAX+2
        for i in 2..=(MAX_HOLDBACK as u64 + 2) {
            t.feed(i, evt());
        }
        assert!(t.overflowed);
        assert!(t.has_gap());
    }
}
