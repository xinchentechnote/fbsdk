//! # fbsdk-rt
//!
//! FB-SDK Trader SDK 运行时（CTP-like）。
//!
//! * **Api/Spi 分离**：`FbTraderApi`（请求与生命周期接口）+ `TraderSpi`（用户回调 trait）
//! * **IO/回调线程隔离**：IO 线程只做网络读写，回调线程只做 Spi 分发
//! * 生命周期：`create → register_spi → init(addr, config) →（交易）→ join（主动停止）`
//! * **断线自动重连**：指数退避（1s→30s 封顶），重连携带续传序号；
//!   断线期间积压的请求作废，重连后由调用方重发
//!
//! 实现形态：同步阻塞 IO + mpsc 双通道（请求→IO 写线程 / 事件→回调线程），保持最简正确结构。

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

/// 请求消息（调用侧 → IO 线程）。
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
    FatalDisconnected(String),
    OrderConfirm(OrderConfirm),
    Trade(Trade),
    CancelReject(CancelReject),
    QueryAccountRsp(QueryAccountRspOwned),
    QueryPositionRsp(QueryPositionRspOwned),
    QueryOrderRsp(QueryOrderRspOwned),
    QueryTradeRsp(QueryTradeRspOwned),
}

/// FB-SDK Trader API（CTP-like）。
///
/// 请求路径内部使用线程安全的 channel/原子序号，但本类型还拥有 SPI 与可变生命周期状态，
/// 不承诺 `Sync`；跨线程共享同一实例时须由调用方加锁。
pub struct FbTraderApi {
    started: bool,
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
            started: false,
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

    /// 是否已 init（join 之后为 false；实例为一次性，重新建会话须创建新实例）。
    pub fn is_initialized(&self) -> bool {
        self.req_tx.is_some()
    }

    /// 是否已经启动过。SDK 实例为一次性；成功启动或进入线程创建阶段后即返回 `true`。
    pub fn has_started(&self) -> bool {
        self.started
    }

    /// 启动（连接 → 登录 → 交易循环）。**立即返回**，不阻塞；
    /// 连接结果经 `on_front_connected` / `on_disconnected` 回调通知。
    ///
    /// 断线后自动重连（指数退避），重连 Logon 携带已连续应用的回报序号续传；
    /// 断线期间积压的请求会在重连时丢弃（可能未被柜台收到，须由调用方重发）。
    pub fn init(&mut self, addr: &str, config: SdkConfig) -> Result<(), String> {
        if self.started {
            return Err("实例已启动过；重新建会话须创建新实例".into());
        }
        if config.client_id.is_empty() {
            return Err("client_id 不能为空".into());
        }
        let addr = addr.to_string();
        let spi = self.spi.take().ok_or("必须先 register_spi")?;
        let (req_tx, req_rx) = std::sync::mpsc::channel::<Req>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<Evt>();
        let shutdown = Arc::clone(&self.shutdown);

        // 心跳间隔：Logon 协商 heart_bt_int，未协商（0）取默认；发送侧取 2 倍宽限
        let hb_secs = if config.heart_bt_int == 0 {
            SDK_HEARTBEAT_SECS
        } else {
            (config.heart_bt_int as u64) * 2
        };
        // 当前连接（None = 断线/重连中）：读线程放入，写线程取用
        let conn: Conn = Arc::new(Mutex::new(None));
        // 从这里开始实例即被消费。即使极少见的线程创建失败，也不能安全复用已被
        // 部分移动的 SPI/通道状态；调用方应创建新实例。
        self.started = true;

        let writer = std::thread::Builder::new()
            .name("fbsdk-io-writer".to_string())
            .spawn({
                let conn = Arc::clone(&conn);
                let shutdown = Arc::clone(&shutdown);
                move || writer_loop(req_rx, conn, shutdown, hb_secs)
            })
            .map_err(|e| e.to_string())?;
        let io = match std::thread::Builder::new()
            .name("fbsdk-io".to_string())
            .spawn({
                let conn = Arc::clone(&conn);
                let shutdown = Arc::clone(&shutdown);
                move || io_loop(addr, config, hb_secs, conn, evt_tx, &shutdown)
            }) {
            Ok(io) => io,
            Err(e) => {
                self.shutdown.store(true, Ordering::Release);
                drop(req_tx);
                let _ = writer.join();
                return Err(e.to_string());
            }
        };

        let cb_shutdown = Arc::clone(&self.shutdown);
        let cb = match std::thread::Builder::new()
            .name("fbsdk-cb".to_string())
            .spawn(move || cb_loop(spi, evt_rx, cb_shutdown))
        {
            Ok(cb) => cb,
            Err(e) => {
                self.shutdown.store(true, Ordering::Release);
                drop(req_tx);
                let _ = io.join();
                let _ = writer.join();
                return Err(e.to_string());
            }
        };

        self.io = Some(io);
        self.writer = Some(writer);
        self.cb = Some(cb);
        self.req_tx = Some(req_tx);
        Ok(())
    }

    /// 停止 SDK 并等待内部线程退出（主动关停）。
    ///
    /// 自动重连开启后会话不会因断线自然结束，故本方法即「结束交易循环」的
    /// 手段（CTP Join 同名不同义：此处为主动停止）。不可在 SPI 回调线程上
    /// 调用——会 join 回调线程自身而死锁。
    pub fn join(&mut self) {
        if !self.started {
            return;
        }
        self.request_shutdown();
        if let Some(t) = self.io.take() {
            let _ = t.join();
        }
        if let Some(t) = self.writer.take() {
            let _ = t.join();
        }
        if let Some(t) = self.cb.take() {
            let _ = t.join();
        }
    }

    /// 请求内部线程停止但不等待。主要供 FFI 在回调线程发起销毁时交给后台回收器。
    pub fn request_shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.req_tx = None;
    }

    /// 当前调用线程是否为本实例的 SPI 回调线程。
    pub fn is_callback_thread(&self) -> bool {
        self.callback_thread_id()
            .is_some_and(|id| id == std::thread::current().id())
    }

    /// SPI 回调线程 ID；尚未成功创建回调线程时返回 `None`。
    pub fn callback_thread_id(&self) -> Option<std::thread::ThreadId> {
        self.cb.as_ref().map(|t| t.thread().id())
    }

    /// 下单。`seq_num` 由 SDK 自动分配（传入值被覆盖）；`cl_ord_id` 为调用方
    /// 订单号，用于回报/查询关联。
    pub fn req_order_insert(&self, mut order: NewOrderSingle) -> Result<(), String> {
        order.seq_num = self.next_seq();
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::Order(order))
            .map_err(|e| e.to_string())
    }

    /// 撤单。`seq_num` 由 SDK 自动分配（传入值被覆盖）。
    pub fn req_order_cancel(&self, mut cancel: OrderCancel) -> Result<(), String> {
        cancel.seq_num = self.next_seq();
        self.req_tx
            .as_ref()
            .ok_or("未 init")?
            .send(Req::Cancel(cancel))
            .map_err(|e| e.to_string())
    }

    /// 下一出向请求序号（req_* 内部自动分配，供调用方对账/预期用）。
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
        self.request_shutdown();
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
    /// `last_applied` 初值：冷启动取配置的 last_report_seq（断线恢复），
    /// 跨重连保持为已连续应用的回报序号。
    fn new(last_applied: u64) -> Self {
        SeqTracker {
            last_applied,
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

/// 当前连接槽（None = 断线/重连中）：读线程放入新连接，写线程取用。
type Conn = Arc<Mutex<Option<TcpStream>>>;

/// 重连退避：初值 1s 指数递增，30s 封顶；连接稳定超过 [`RECONNECT_STABLE_SECS`]
/// 后重置回初值。
const RECONNECT_BACKOFF_INIT_SECS: u64 = 1;
const RECONNECT_BACKOFF_MAX_SECS: u64 = 30;
const RECONNECT_STABLE_SECS: u64 = 30;

/// 连接管理线程：连接 → 登录 → 读循环；断开后按指数退避自动重连。
///
/// 回报续传（协议 §9.7）：SeqTracker 跨重连保持，重连 Logon 携带
/// last_report_seq = 已连续应用的回报序号，柜台从其后补发。
fn io_loop(
    addr: String,
    cfg: SdkConfig,
    hb_secs: u64,
    conn: Conn,
    evt_tx: std::sync::mpsc::Sender<Evt>,
    shutdown: &Arc<AtomicBool>,
) {
    let lim = Limits::default();
    let mut tracker = SeqTracker::new(cfg.last_report_seq);
    let mut backoff = Duration::from_secs(RECONNECT_BACKOFF_INIT_SECS);

    while !shutdown.load(Ordering::Relaxed) {
        let cycle_start = std::time::Instant::now();
        let mut stream = match TcpStream::connect(&addr) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("fbsdk-io: connect {addr} failed: {e}");
                let _ = evt_tx.send(Evt::Disconnected(format!("connect: {e}")));
                sleep_shutdown_aware(shutdown, backoff);
                backoff = (backoff * 2).min(Duration::from_secs(RECONNECT_BACKOFF_MAX_SECS));
                continue;
            }
        };
        stream.set_nodelay(true).ok();
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .ok();
        let wstream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                let _ = evt_tx.send(Evt::Disconnected(format!("try_clone: {e}")));
                sleep_shutdown_aware(shutdown, backoff);
                continue;
            }
        };

        // 登录帧先落盘，之后才把连接交给写线程（保证线上首帧为 Logon）；
        // 续传序号 = 已连续应用的回报序号（冷启动即配置的 last_report_seq）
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
            last_report_seq: tracker.last_applied,
        };
        let mut out = Vec::new();
        fcp_proto::encode_tlv_frame(0x0046, &logon, &mut out, false);
        if stream.write_all(&out).is_err() {
            let _ = evt_tx.send(Evt::Disconnected("logon write".into()));
            sleep_shutdown_aware(shutdown, backoff);
            backoff = (backoff * 2).min(Duration::from_secs(RECONNECT_BACKOFF_MAX_SECS));
            continue;
        }
        // 只有收到 LogonRsp(SUCCESS) 后才把连接交给写线程并上报 connected。
        // 在此之前，业务请求不会落到尚未认证/协商成功的 socket。
        let mut pending_wstream = Some(wstream);
        let mut logged_in = false;

        // ---------------- 读循环（单条连接） ----------------
        // 接收侧活性：超过宽限未收到任何字节视为会话死亡（半开连接不会自然报错）
        let liveness = Duration::from_secs((hb_secs * 3).max(5));
        let mut last_recv = std::time::Instant::now();
        // 已发出 ReportSync 的缺口（from_seq, 发出时刻）：超时未补齐则重发
        let mut gap_sync: Option<(u64, std::time::Instant)> = None;
        let mut rbuf = Vec::with_capacity(4096);
        let mut reason = String::new();
        let mut fatal = false;

        while !shutdown.load(Ordering::Relaxed) {
            // 读
            let mut tmp = [0u8; 4096];
            match stream.read(&mut tmp) {
                Ok(0) => {
                    reason = "eof".into();
                    break;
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
                                    if !logged_in {
                                        reason = "business message before successful logon".into();
                                        fatal = true;
                                        break;
                                    }
                                    dispatch_biz(
                                        b,
                                        &evt_tx,
                                        &mut tracker,
                                        &mut stream,
                                        &mut gap_sync,
                                    );
                                    if tracker.overflowed {
                                        reason = "report seq gap overflow".into();
                                        break;
                                    }
                                }
                                Ok(Incoming::Session(SessionMsg::LogonRsp(r))) => {
                                    if r.session_status != fcp_proto::types::SessionStatus::SUCCESS
                                    {
                                        reason = format!(
                                            "logon rejected: status={}, text={}",
                                            r.session_status.0,
                                            r.text.unwrap_or("")
                                        );
                                        fatal = true;
                                        break;
                                    }
                                    if !logged_in {
                                        *conn.lock().unwrap() = pending_wstream.take();
                                        logged_in = true;
                                        log::info!("fbsdk-io: logged on to {addr}");
                                        let _ = evt_tx.send(Evt::Connected);
                                        // 重连后缺口仍在 → 登录成功后主动请求续传。
                                        if tracker.has_gap() {
                                            send_report_sync(tracker.next_needed(), &mut stream);
                                        }
                                    }
                                }
                                Ok(Incoming::Session(SessionMsg::QueryAccountRsp(r))) => {
                                    let _ =
                                        evt_tx.send(Evt::QueryAccountRsp(QueryAccountRspOwned {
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
                                    let _ =
                                        evt_tx.send(Evt::QueryPositionRsp(QueryPositionRspOwned {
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
                                Ok(Incoming::Session(SessionMsg::ReportSyncRsp(r))) => {
                                    if let Some(error) = report_sync_failure_reason(
                                        r.session_status,
                                        gap_sync
                                            .map(|(from, _)| from)
                                            .unwrap_or_else(|| tracker.next_needed()),
                                        r.from_seq_num,
                                        r.to_seq_num,
                                    ) {
                                        reason = error;
                                        fatal = true;
                                        break;
                                    }
                                }
                                Ok(Incoming::Session(_)) => {} // 心跳等
                                Err(e) => log::warn!("fbsdk-io decode: {e}"),
                            }
                        }
                    }
                    if !reason.is_empty() {
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    // 活性检测：宽限期内未收到任何字节 → 断开重连
                    if last_recv.elapsed() >= liveness {
                        reason = format!("liveness timeout: no data for {}s", liveness.as_secs());
                        break;
                    }
                    // 缺口补发重试：ReportSync 发出超过 1s 仍未补齐 → 按当前
                    // 缺口起点重发（部分补齐后 last_applied 已推进）
                    if let Some((_, since)) = gap_sync {
                        if since.elapsed() >= Duration::from_secs(1) {
                            let from = tracker.next_needed();
                            log::debug!("fbsdk-io: resync from {from} not filled, retry");
                            send_report_sync(from, &mut stream);
                            gap_sync = Some((from, std::time::Instant::now()));
                        }
                    }
                }
                Err(e) => {
                    reason = format!("read: {e}");
                    break;
                }
            }
        }

        *conn.lock().unwrap() = None;
        if fatal {
            log::error!("fbsdk-io: {reason}; automatic reconnect disabled");
            let _ = evt_tx.send(Evt::FatalDisconnected(reason));
            return;
        }
        if shutdown.load(Ordering::Relaxed) {
            return; // 主动关停：不发断开事件
        }
        log::warn!("fbsdk-io: disconnected: {reason}; reconnect in {backoff:?}");
        let _ = evt_tx.send(Evt::Disconnected(reason));
        if cycle_start.elapsed() >= Duration::from_secs(RECONNECT_STABLE_SECS) {
            backoff = Duration::from_secs(RECONNECT_BACKOFF_INIT_SECS);
        } else {
            backoff = (backoff * 2).min(Duration::from_secs(RECONNECT_BACKOFF_MAX_SECS));
        }
        sleep_shutdown_aware(shutdown, backoff);
    }
}

/// shutdown 感知的退避等待：shutdown 置位即提前返回。
fn sleep_shutdown_aware(shutdown: &AtomicBool, d: Duration) {
    let deadline = std::time::Instant::now() + d;
    while !shutdown.load(Ordering::Relaxed) {
        let now = std::time::Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

/// 心跳间隔默认值（秒）：Logon 未协商 heart_bt_int（=0）时使用；
/// 协商值取 2 倍作发送宽限。
const SDK_HEARTBEAT_SECS: u64 = 2;

/// 出向写线程（整生命周期一个）：从请求通道取请求，经共享连接槽落 socket；
/// 空闲期定时 Heartbeat 维持会话活性（FCP §9.5）。
///
/// 断线期间积压的请求已过期——可能未被柜台收到，重发有重复下单风险，
/// 重连后清空，由调用方重发。
fn writer_loop(
    req_rx: std::sync::mpsc::Receiver<Req>,
    conn: Conn,
    shutdown: Arc<AtomicBool>,
    hb_secs: u64,
) {
    let mut last_heartbeat = std::time::Instant::now();
    let mut stale = false; // 断线过：通道内请求过期，恢复连接后先清空
    while !shutdown.load(Ordering::Relaxed) {
        match req_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(req) => {
                if conn.lock().unwrap().is_none() {
                    stale = true;
                }
                if stale {
                    let dropped = drain_reqs(&req_rx);
                    log::debug!("fbsdk-writer: dropped {dropped} stale request(s) on reconnect");
                    stale = conn.lock().unwrap().is_none();
                    continue;
                }
                let mut out = Vec::new();
                encode_req(&req, &mut out);
                if conn_write(&conn, &out) {
                    last_heartbeat = std::time::Instant::now();
                } else {
                    log::warn!("fbsdk-writer: write failed, connection marked down");
                    stale = true;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if conn.lock().unwrap().is_none() {
                    stale = true;
                    continue;
                }
                // 空闲期心跳（发单频繁时由 Ok 分支刷新计时，不额外发送）
                if last_heartbeat.elapsed() >= Duration::from_secs(hb_secs) {
                    let mut out = Vec::new();
                    fcp_proto::encode_tlv_frame(
                        0x0049,
                        &Heartbeat {
                            last_recv_seq_num: 0,
                        },
                        &mut out,
                        false,
                    );
                    if conn_write(&conn, &out) {
                        last_heartbeat = std::time::Instant::now();
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// 请求编码（纯函数，写线程专用）。
fn encode_req(req: &Req, out: &mut Vec<u8>) {
    match req {
        Req::Order(m) => encode_fastpath_frame(m, out, false),
        Req::Cancel(m) => encode_fastpath_frame(m, out, false),
        Req::QueryAccount(account) => {
            let q = QueryAccount {
                account_id: *account,
            };
            fcp_proto::encode_tlv_frame(0x0050, &q, out, false);
        }
        Req::QueryPosition(account, security) => {
            let q = QueryPosition {
                account_id: *account,
                security_id: *security,
            };
            fcp_proto::encode_tlv_frame(0x0052, &q, out, false);
        }
        Req::QueryOrder(cl) => {
            let q = QueryOrder { cl_ord_id: *cl };
            fcp_proto::encode_tlv_frame(0x0054, &q, out, false);
        }
        Req::QueryTrade(cl, exec) => {
            let q = QueryTrade {
                cl_ord_id: *cl,
                exec_id: *exec,
            };
            fcp_proto::encode_tlv_frame(0x0056, &q, out, false);
        }
    }
}

/// 经连接槽写一帧。连接不存在返回 false；写失败则摘除连接并返回 false——
/// 该帧不重发（是否已落线未知）。读线程侧经读错误/活性检测收尾断开。
fn conn_write(conn: &Conn, data: &[u8]) -> bool {
    let mut guard = conn.lock().unwrap();
    match guard.as_mut() {
        None => false,
        Some(s) => match s.write_all(data) {
            Ok(()) => true,
            Err(_) => {
                *guard = None;
                false
            }
        },
    }
}

/// 清空请求通道（断线期间积压的过期请求），返回丢弃数量。
fn drain_reqs(req_rx: &std::sync::mpsc::Receiver<Req>) -> usize {
    let mut n = 0;
    while req_rx.try_recv().is_ok() {
        n += 1;
    }
    n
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
        log::info!("fbsdk-io: report gap detected, request resync from {from}");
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

/// 将补发应答的失败状态转换为 fail-closed 原因。
///
/// 留存窗口不足意味着 SDK 无法证明回报连续性，不能跳过缺口继续交易或自动重连；
/// 调用方收到断开回调后应先查询/对账，再创建新会话。
fn report_sync_failure_reason(
    status: fcp_proto::types::SessionStatus,
    requested_from: u64,
    actual_from: Option<u64>,
    to: Option<u64>,
) -> Option<String> {
    if status == fcp_proto::types::SessionStatus::SUCCESS {
        return None;
    }
    if status == fcp_proto::types::SessionStatus::RETENTION_INSUFFICIENT {
        return Some(format!(
            "report retention insufficient: requested_from={requested_from}, actual_from={}, to={}; query/reconcile and create a new session",
            actual_from.unwrap_or(0),
            to.unwrap_or(0)
        ));
    }
    Some(format!(
        "report sync rejected: status={}, requested_from={requested_from}, actual_from={}, to={}",
        status.0,
        actual_from.unwrap_or(0),
        to.unwrap_or(0)
    ))
}

// ---------------------------------------------------------------- 回调线程

fn cb_loop(
    mut spi: Box<dyn TraderSpi>,
    evt_rx: std::sync::mpsc::Receiver<Evt>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        let evt = match evt_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(evt) => evt,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        match evt {
            Evt::Connected => spi.on_front_connected(),
            Evt::Disconnected(r) => spi.on_disconnected(&r),
            Evt::FatalDisconnected(r) => {
                spi.on_disconnected(&r);
                shutdown.store(true, Ordering::Release);
                return;
            }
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

    struct NoopSpi;

    impl TraderSpi for NoopSpi {
        fn on_front_connected(&mut self) {}
        fn on_disconnected(&mut self, _reason: &str) {}
        fn on_order_confirm(&mut self, _confirm: &OrderConfirm) {}
        fn on_trade(&mut self, _trade: &Trade) {}
        fn on_cancel_reject(&mut self, _reject: &CancelReject) {}
    }

    fn evt() -> Evt {
        Evt::OrderConfirm(OrderConfirm::default())
    }

    #[test]
    fn seq_tracker_in_order_and_duplicates() {
        let mut t = SeqTracker::new(0);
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
    fn report_sync_retention_failure_is_fatal() {
        let reason = report_sync_failure_reason(
            fcp_proto::types::SessionStatus::RETENTION_INSUFFICIENT,
            2,
            Some(7),
            Some(10),
        )
        .unwrap();
        assert!(reason.contains("requested_from=2"));
        assert!(reason.contains("actual_from=7"));
        assert!(reason.contains("to=10"));
        assert!(report_sync_failure_reason(
            fcp_proto::types::SessionStatus::SUCCESS,
            2,
            Some(2),
            Some(10),
        )
        .is_none());
    }

    #[test]
    fn api_cannot_be_reinitialized_after_join() {
        let mut api = FbTraderApi::create();
        api.register_spi(NoopSpi);
        api.init(
            "127.0.0.1:1",
            SdkConfig {
                client_id: "one-shot".into(),
                ..SdkConfig::default()
            },
        )
        .unwrap();
        api.join();
        api.register_spi(NoopSpi);
        let error = api
            .init(
                "127.0.0.1:1",
                SdkConfig {
                    client_id: "one-shot-again".into(),
                    ..SdkConfig::default()
                },
            )
            .unwrap_err();
        assert!(error.contains("新实例"), "unexpected error: {error}");
    }

    #[test]
    fn seq_tracker_gap_holds_then_replays_in_order() {
        let mut t = SeqTracker::new(0);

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
        let mut t = SeqTracker::new(0);
        // 永不补 1，持续投喂 2..=MAX+2
        for i in 2..=(MAX_HOLDBACK as u64 + 2) {
            t.feed(i, evt());
        }
        assert!(t.overflowed);
        assert!(t.has_gap());
    }
}
