# FB-SDK 实现：Rust 内核，FFI 打通 C++ / Java / Python / Go

> 「用 Rust 造极速柜台」第 05 篇
>
> 声明：自研学习项目，沪深两市协议信息全部来自公开规范，不构成任何生产系统建议。
>
> 上篇：[FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口](https://mp.weixin.qq.com/s?__biz=MzI3MTAxNDYyNA==&mid=2247483844&idx=1&sn=36337fc45be9a215f65ec0a8b9a597aa)

## 01 开篇：从契约到代码

上一篇钉死了三份契约：CTP-like 的 API / SPI 接口、三线程双管道的线程模型、句柄 + 回调表 + POD 的 C ABI。契约白纸黑字，本篇把它们落成代码。

照例先给全景——以「连接正常、`OrderConfirm` 连续到达」为例，一笔委托从 Java 策略发出、到委托确认回到策略手里，完整走一遍正常链路。断线重连、序号补洞，以及后续可能独立到达的 `Trade`，留到后文展开：

```mermaid
sequenceDiagram
    autonumber
    participant S as Java 策略
    participant A as FbTraderApi (Java)
    participant N as JNI 请求入口 (Rust)
    participant RQ as 请求管道 (mpsc)
    participant W as 写线程
    participant X as 柜台 / mock
    participant I as IO 线程
    participant EQ as 事件管道 (mpsc)
    participant C as 回调线程
    participant J as JniSpi 回调桥 (Rust)

    S->>A: reqOrderInsert(...)
    A->>N: nativeReqOrderInsert(...)
    N->>N: 参数转换为 NewOrderSingle；分配 seq_num
    N->>RQ: req_tx.send(Req::Order)
    par Java 调用线程返回
        N-->>A: 返回入队结果码
        A-->>S: 返回（只代表 SDK 已入队）
    and 写线程异步消费
        RQ-->>W: req_rx.recv()
        W->>W: encode_fastpath_frame()
        W->>X: TcpStream.write_all(frame)
    end
    X-->>I: TcpStream.read()：OrderConfirm 帧
    I->>I: 帧解码 → 业务解码 → SeqTracker.feed()
    I->>EQ: evt_tx.send(Evt::OrderConfirm)
    EQ-->>C: evt_rx.recv()
    C->>J: JniSpi::on_order_confirm(&confirm)
    J->>J: 首次 daemon attach；后续走 TLS 快路径
    J->>S: call_method_unchecked → spi.onOrderConfirm(...)
```

图里两个 `mpsc` 不是装饰：`req_tx.send()` 成功后，Java 调用线程便可以返回，写线程何时 `recv()` 与这个返回动作并发、先后不保证。因此这里的返回值只表示「请求已进入 SDK 队列」，不表示已经写入 socket，更不表示柜台已经受理；真正的业务结果仍以 `onOrderConfirm` / `onTrade` 等回调为准。回程同理，IO 线程只把按序事件放进事件管道，真正进入 JVM 的动作发生在独立回调线程上。

动线：**内核（fbsdk-rt）→ C 桥（fbsdk-ffi）→ JNI 桥 → Python 桥 → Go 桥 → 防漂移 → 四层基准**。这里的“四层”仍指已有可比数据的 Rust / C++ / Java / Python；Go 目前有功能与回环测试，尚未加入同口径基准。

## 02 fbsdk-rt：把三线程写成「最简正确结构」

**字段即架构。** `FbTraderApi` 的成员列表就是上一篇的架构图：

```rust
pub struct FbTraderApi {
    started: bool,                         // 实例是否曾进入启动阶段；一次性门闩
    req_tx: Option<mpsc::Sender<Req>>,  // 请求管道；None 即未 init
    shutdown: Arc<AtomicBool>,           // 关停标志
    io: Option<JoinHandle<()>>,          // IO 线程
    writer: Option<JoinHandle<()>>,      // 写线程
    cb: Option<JoinHandle<()>>,          // 回调线程
    seq: Arc<AtomicU64>,                 // 出向请求序号
    spi: Option<Box<dyn TraderSpi>>,     // init 时移交给回调线程
}
```

`Option` 的语义值得注意：`req_tx = None` 表示请求入口尚未建立或已经关闭，三个 `JoinHandle` 则在 `join()` 时用 `take()` 取走，保证每条线程最多 join 一次。当前生命周期是一次性的 `create → register_spi → init → join → drop`；要重建会话就新建实例，不在旧句柄上偷偷复用状态。

`init()` 里没有藏什么异步运行时，只有两条标准库 channel 和三个具名线程：

```rust
let (req_tx, req_rx) = std::sync::mpsc::channel::<Req>();
let (evt_tx, evt_rx) = std::sync::mpsc::channel::<Evt>();
let shutdown = Arc::clone(&self.shutdown);
let conn: Conn = Arc::new(Mutex::new(None));
let writer_conn = Arc::clone(&conn);
let io_conn = Arc::clone(&conn);
let writer_shutdown = Arc::clone(&shutdown);
let io_shutdown = Arc::clone(&shutdown);

let writer = std::thread::Builder::new()
    .name("fbsdk-io-writer".into())
    .spawn(move || writer_loop(req_rx, writer_conn, writer_shutdown, hb_secs))
    .map_err(|e| e.to_string())?;

let io = std::thread::Builder::new()
    .name("fbsdk-io".into())
    .spawn(move || io_loop(addr, config, hb_secs, io_conn, evt_tx, &io_shutdown))
    .map_err(|e| e.to_string())?;

let cb = std::thread::Builder::new()
    .name("fbsdk-cb".into())
    .spawn(move || cb_loop(spi, evt_rx))
    .map_err(|e| e.to_string())?;

self.req_tx = Some(req_tx);
self.writer = Some(writer);
self.io = Some(io);
self.cb = Some(cb);
```

请求生产者只碰 `req_tx`，SPI 只在 `cb_loop` 里被可变访问；IO 线程把解码后的事件送进 `evt_tx` 后立刻继续收包。三个线程用 `std::thread::Builder` 显式命名（`fbsdk-io` / `fbsdk-io-writer` / `fbsdk-cb`），出了问题，`ps -T` 或日志里一眼就能看出哪条线程在作妖。

### SeqTracker：不到 50 行的按序保障

回报按序是策略状态机的生命线。02 篇的协议定下了 `seq_num` + `ReportSync` 补发机制，SDK 侧的落地就是一个 50 行的结构：

```rust
struct SeqTracker {
    last_applied: u64,             // 已连续应用的回报序号
    holdback: BTreeMap<u64, Evt>,  // 缺口之后的积压
    overflowed: bool,              // 积压超限标记
}
```

`feed()` 的行为画出来是三个分支：

```mermaid
flowchart TD
    A["feed(seq, evt)"] --> B{"seq ≤ last_applied ?"}
    B -- "是" --> C["重复回报：丢弃"]
    B -- "否" --> D["进入 holdback（BTreeMap）"]
    D --> E{"last_applied + 1 已在 holdback ?"}
    E -- "是" --> F["连续弹出，按序回放"]
    E -- "否" --> G["真缺口：返回待补序号<br/>→ 发 ReportSync 请求补发"]
    F --> H{"holdback > 4096 ?"}
    G --> H
    H -- "是" --> I["overflowed = true<br/>→ IO 线程断开重连"]
```

核心实现并不比图复杂：

```rust
fn feed(&mut self, seq: u64, evt: Evt) -> (Vec<Evt>, Option<u64>) {
    if seq <= self.last_applied {
        return (Vec::new(), None);       // 重复回报
    }

    self.holdback.insert(seq, evt);
    let mut ready = Vec::new();
    while let Some(next) = self.holdback.remove(&(self.last_applied + 1)) {
        self.last_applied += 1;
        ready.push(next);                // 只释放连续前缀
    }

    if self.holdback.len() > MAX_HOLDBACK {
        self.overflowed = true;
    }
    let sync_from = if ready.is_empty() {
        Some(self.last_applied + 1)       // 当前仍卡在缺口前
    } else {
        None
    };
    (ready, sync_from)
}
```

`feed()` 不直接写 socket，也不直接回调策略：它只回答两件事——现在有哪些事件可以按序放行、是否要从哪个序号请求补发。IO 线程再把决定变成动作：

```rust
let (ready, sync_from) = tracker.feed(seq, evt);
for evt in ready {
    let _ = evt_tx.send(evt);
}
if let Some(from) = sync_from {
    send_report_sync(from, stream);
    *gap_sync = Some((from, Instant::now()));
} else if !tracker.has_gap() {
    *gap_sync = None;
}
```

如果这次只补出了一段连续前缀、后面仍有缺口，之前的 `gap_sync` 计时器会保留；1 秒后仍未补齐，就按新的 `last_applied + 1` 重发。这样 `feed()` 不需要知道超时与网络，补发策略也不会污染序号状态机。

柜台会先发送 `ReportSyncRsp`。状态 0 表示从应答中的实际起点开始补发；状态 5 表示
ReplayStore 留存窗口已经滑过 SDK 所需序号。后者不能通过跳号或自动重连恢复：当前实现会以
`on_disconnected` 报告请求起点、实际起点和柜台最大序号，然后 fail-closed 停止内部线程。
调用方必须先查询/对账，再创建新的 SDK 会话。

连接就绪也以会话而不是 TCP 为边界：SDK 发出 Logon 后等待 `LogonRsp(SUCCESS)`，此后才把
socket 交给请求写线程并回调 `on_front_connected`。认证/版本/交易日等登录拒绝不会短暂暴露
假就绪，也不会自动重连死循环，而是通过 `on_disconnected` fail-closed 通知调用方。

三个细节：

- **BTreeMap 是刻意的**：按 key 有序，弹出时永远从 `last_applied + 1` 取，回放天然有序，不需要再排一次；
- **overflow 只置位、不清除**，由 IO 线程检查后执行断开——状态与动作分离，`feed()` 保持纯函数手感；但反向审稿也在这里揪出一个实现缺口：`SeqTracker` 跨重连保留，`overflowed` 却没有复位，当前版本一旦溢出便不能靠自动重连干净恢复。收口时要二选一：以 `last_applied` 重建 tracker 并清空 holdback，或把它升级为 fatal 事件、停止该实例，不能停在“不断重连、不断触发”的中间态；
- 行为直接写进单测。跳过 1 收到 3 → 缓存并请求补 1；补了 2 仍缺 1 → 重申补发；补上 1 → 1/2/3 依次回放；永不补 1、灌到 4098 条 → overflow 置位。关键断言就是可执行的协议说明：

```rust
let (out, sync) = tracker.feed(3, evt());
assert!(out.is_empty());
assert_eq!(sync, Some(1));

let (out, sync) = tracker.feed(2, evt());
assert!(out.is_empty());
assert_eq!(sync, Some(1));

let (out, sync) = tracker.feed(1, evt());
assert_eq!(out.len(), 3);
assert_eq!(sync, None);
```

文档会过期，断言不会。

### 写线程：一个 recv_timeout 管三件事

```rust
match req_rx.recv_timeout(Duration::from_millis(100)) {
    Ok(req) => {
        if conn.lock().unwrap().is_none() {
            stale = true;
        }
        if stale {
            drain_reqs(&req_rx);          // 断线期请求不猜测是否送达
            stale = conn.lock().unwrap().is_none();
            continue;
        }
        let mut out = Vec::new();
        encode_req(&req, &mut out);
        if conn_write(&conn, &out) {
            last_heartbeat = Instant::now();
        } else {
            stale = true;
        }
    }
    Err(RecvTimeoutError::Timeout) => {
        if conn.lock().unwrap().is_none() {
            stale = true;
            continue;
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(hb_secs) {
            let mut out = Vec::new();
            fcp_proto::encode_tlv_frame(
                0x0049,
                &Heartbeat { last_recv_seq_num: 0 },
                &mut out,
                false,
            );
            if conn_write(&conn, &out) {
                last_heartbeat = Instant::now();
            }
        }
    }
    Err(RecvTimeoutError::Disconnected) => return,
}
```

100ms 的节拍一石三鸟：它是心跳的时钟（空闲才发，发单频繁时由 `Ok` 分支刷新计时、不额外占用带宽）、是关停的感知窗口（shutdown 置位最多 100ms 内响应）、也是断线后清空 stale 请求的检查点。

配套的 `sleep_shutdown_aware` 处理重连退避：不能傻睡 30 秒——50ms 步进轮询 shutdown，关停指令永远及时响应：

```rust
fn sleep_shutdown_aware(shutdown: &AtomicBool, d: Duration) {
    let deadline = Instant::now() + d;
    while !shutdown.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}
```

### 生命周期安全两则

- **`Drop` 只置位、不 join**：API 实例完全可能在回调线程上被 drop（比如回调里把 Arc 的最后一个引用扔了），这时候线程 join 自己就是死锁。所以 `Drop` 里只做 `shutdown.store(true)` + 关闭请求管道，各线程感知后自行退出：

```rust
impl Drop for FbTraderApi {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.req_tx = None; // 关闭 channel，唤醒 writer
    }
}
```

- **`join()` 的契约写死**「不可在回调线程上调用」——同样是 join 自己会死锁。文档写明，越界的责任在调用方。

还有一个类型层面的小设计：业务回报（`OrderConfirm` / `Trade`）都是定长字段组成的 owned 值，可以直接移入 `Evt`；到回调线程再临时借用 `&OrderConfirm` / `&Trade` 分发。查询应答的协议解码结果可能借用输入帧里的字符串，却要**跨线程移交**（IO → 回调线程），所以先转换成自行持有 `String` 的 `XxxRspOwned`。所有权语义直接写进类型名，看名字就知道它为什么能安全穿过线程边界。

这里也要把代价说全：标准库 `mpsc::channel()` 是无界队列。三线程隔离保证慢回调不会直接卡住 socket 读写，却不等于慢回调没有成本；如果策略长期消费不及，事件会积压并占用内存。学习版先保留最简结构，生产化时应把「有界队列 + 积压指标 + 超限策略（告警、断开或降级）」作为一组设计。

## 03 fbsdk-ffi：C ABI 层的正反两座桥

**句柄管理**。C 侧仍看到 `void*`，但它不再是可直接解引用的 Rust 地址，而是一个永不复用的非零整数令牌。令牌在全局注册表中映射到受引用计数保护的状态：

```rust
struct SdkInner {
    api: Option<FbTraderApi>,
    joining: bool,
    callback_thread: Option<ThreadId>,
    last_error: String,
}
struct SdkState {
    inner: Mutex<SdkInner>,
    idle: Condvar,
}
type SharedSdk = Arc<SdkState>;
static HANDLES: OnceLock<Mutex<HashMap<usize, SharedSdk>>> = OnceLock::new();
```

`fb_sdk_create` 分配令牌并登记 `Arc`；每次调用先从注册表克隆一份 `Arc`，所以 destroy 与已进入的请求并发时，状态也会活到请求返回。destroy 先从注册表摘除令牌，随后停机并等待内部线程：

```rust
pub extern "C" fn fb_sdk_create() -> fb_sdk_handle {
    catch_unwind(new_handle, std::ptr::null_mut())
}

pub extern "C" fn fb_sdk_destroy(h: fb_sdk_handle) {
    if let Some(shared) = take_handle(h) {
        let mut inner = wait_while_joining(&shared, lock_inner(&shared));
        if let Some(api) = inner.api.take() {
            drop(inner);
            stop_api(api);
        }
    }
}
```

令牌从注册表摘除后立即失效，重复 destroy 只是空操作，不会 double free。普通线程调用 destroy 会同步等到 IO、writer、callback 三条线程退出；若在 SPI 回调线程内销毁，`stop_api` 先置 shutdown，再把 join 交给短生命周期 reaper，避开“线程 join 自己”的死锁。

**正向桥**（请求路径）：所有函数都遵循同一条流水线——判空 → 取 `&FbTraderApi` → 参数转 FCP 结构 → 调 `req_xxx` → 错误码映射。下单、撤单接收 POD 指针，需要先复制并转换：

```rust
if order.is_null() {
    return FB_ERR_NULL_HANDLE;
}
let Some(shared) = get_handle(h) else {
    return FB_ERR_NULL_HANDLE;
};
let mut inner = lock_inner(&shared);
let api = match inner.api.as_ref() {
    Some(api) => api,
    None => return FB_ERR_NOT_INITIALIZED,
};
let pod_order = unsafe { *order };        // 立即复制 64 字节，不留借用
let msg = pod::nos_from_pod(&pod_order);  // 纯字段转换，2～9ns
match api.req_order_insert(msg) {         // seq_num 在 rt 层分配
    Ok(()) => FB_OK,
    Err(e) => {
        inner.last_error = e;
        FB_ERR_SEND_FAILED
    }
}
```

查询参数本来就是整数，不需要 POD 转换；四个查询函数以及 JNI 的六个请求入口复用 `with_api`，把「空句柄 / 未初始化 / 发送失败」三种映射收在一处。C 导出层的下单、撤单因多一步指针判空与 POD 转换而显式展开，模式相同，形态略有区别。

**反向桥**（回调路径）：`SpiBridge` 实现 Rust 的 `TraderSpi` trait。回调表会被移交给专用回调线程，因此桥要跨线程；其中 `user_data` 的有效性只能由调用方契约保证：

```rust
struct SpiBridge {
    c: fb_sdk_spi_t,
}

// user_data 必须保活到 join/destroy 完成；若在当前回调内 destroy，则保活到回调返回
unsafe impl Send for SpiBridge {}

impl TraderSpi for SpiBridge {
    fn on_order_confirm(&mut self, c: &OrderConfirm) {
        if let Some(f) = self.c.on_order_confirm {
            let pod = pod::confirm_to_pod(c);
            f(self.c.user_data, &pod);
        }
    }
    // 其余 8 个回调同一模式
}
```

回调表里的 `None` = 调用方不关心 → 静默跳过。C++ `TraderSpi` 和 Python 基类为九个回调提供默认空实现；Rust trait 要求实现五个连接/业务回调，四个查询回调默认留空；Java 当前用 interface，九个方法都要实现，通常由项目侧再补一层空适配器。这里不能为了叙述整齐，把四门语言说成完全相同。

需要强调的是 `&pod` 的生命周期：它只覆盖这一次函数指针调用；C/C++ 调用方若要跨回调保存，必须复制，不能留下这个指针。Python 绑定正是在这里主动做了一次拷贝。常规生命周期仍建议 **init → 交易 → join → destroy**，但 destroy 本身已经具备停机语义；只要当前回调仍在执行，`user_data` 至少要活到该回调返回。

还有一条容易混淆的线程边界：内核请求方法最终只向 `mpsc::Sender` 入队，但 `FbTraderApi` 还拥有仅 `Send` 的 SPI 和可变生命周期状态，类型本身不承诺 `Sync`；跨线程共享 Rust 实例须外部加锁。C ABI 句柄则由注册表、`Arc`、`Mutex` 与 `Condvar` 共同同步：同一句柄并发请求不会形成重叠 `&mut`，destroy 也会先使令牌失效，再与已经开始的请求/join 会合。channel 解决入队，句柄状态机解决所有权，两层不能混为一谈。

**panic 边界**：除只返回常量的 `fb_sdk_abi_version` 外，所有可能 panic 的导出函数都经过同一个隔离器，panic → 记日志 → 返回默认值或 `FB_ERR_PANIC`：

```rust
fn catch_unwind<T>(
    f: impl FnOnce() -> T + std::panic::UnwindSafe,
    default: T,
) -> T {
    match std::panic::catch_unwind(f) {
        Ok(value) => value,
        Err(panic) => {
            log::error!("fbsdk-ffi: panic caught at FFI boundary: {panic:?}");
            default
        }
    }
}
```

JNI 初始化闭包会移动 trait object，因此内部助手用 `AssertUnwindSafe` 把声明范围压在单个边界函数内；句柄本身不再依赖裸指针解引用。

这层保护只负责截住 **Rust panic**，不负责捕获外语异常。header-only C++ 包装因此在九个 `noexcept` 跳板里统一 `try/catch` 并写 stderr，C++ 异常不会穿过 `extern "C"`；直接使用原始 C ABI 的调用方仍必须保证回调不会 unwind。

**last_error**：错误文本存在句柄里，导出时复制进 `thread_local!` 的 `CString` 缓冲：

```rust
thread_local! {
    static BUF: RefCell<CString> =
        RefCell::new(CString::new(String::new()).unwrap());
}

let msg = catch_unwind(|| {
    if h.is_null() {
        return String::new();
    }
    let inner = unsafe { &*(h as *const SdkInner) };
    inner.last_error.clone()
}, String::new());

BUF.with(|buf| {
    let mut buf = buf.borrow_mut();
    *buf = CString::new(msg).unwrap_or_default();
    buf.as_ptr()
})
```

所以「返回指针有效期只到同线程下一次调用 `fb_sdk_last_error` 之前；长期持有必须复制」必须写进头文件。C 的字符串生命周期，永远要白纸黑字。

## 04 JNI 桥：同一个 cdylib 里的 Java 门

**构建形态是本篇的核心卖点**：`feature = "jni"` 打开时，`Java_com_fbsdk_FbTraderApi_nativeXxx` 系列符号与 C ABI 编进**同一个 cdylib**。交付物就是一个 `libfbsdk_ffi.dylib`（Linux 下 `.so`）：

- C++ 拿去直接 `-lfbsdk_ffi` 链接；
- Java 一行 `System.loadLibrary("fbsdk_ffi")` 按名加载。

一份二进制，两门语言，没有第二个产物要维护。

**`nativeInit` 干三件事**：

1. `env.get_java_vm()` 取得可跨线程持有的 `JavaVM`，以 `OnceLock` 记录进程级 VM，同时把句柄放进 `JniSpi`——回调线程手里没有可复用的 `JNIEnv`，只能从 VM 附加当前线程后再取；
2. `new_global_ref` 持住 SPI 对象。JNI 的本地引用出了 native 方法就失效，而回调发生在另一个线程、另一个时刻——必须全局引用；
3. 一次解析全部 9 个 `JMethodID` 并缓存。

第三件事一箭双雕。其一，**签名校验前置**：`GetMethodID` 按签名找方法，`TraderSpi.java` 哪怕改了一个参数类型，`init` 当场失败——接口漂移在初始化时刻暴露，而不是第一条回报到来时在深夜炸雷。其二，每条回报省掉一次 `GetMethodID` 的字符串查找。

这三份跨时空资源被装进同一个桥对象，随后作为 `TraderSpi` 移交给 Rust 回调线程：

```rust
struct JniSpi {
    vm: JavaVM,
    spi: GlobalRef,
    m: SpiMethods,
}

fn new(env: &mut JNIEnv, spi: &JObject) -> Result<JniSpi, jni::errors::Error> {
    let vm = env.get_java_vm()?;
    let cls = env.get_object_class(spi)?;
    let spi = env.new_global_ref(spi)?;
    let m = SpiMethods {
        connected: env.get_method_id(&cls, "onFrontConnected", "()V")?,
        disconnected: env.get_method_id(
            &cls, "onFrontDisconnected", "(Ljava/lang/String;)V"
        )?,
        trade: env.get_method_id(&cls, "onTrade", "(JJJJJJJJIIIII)V")?,
        // 其余 6 个回调同样在 init 时解析
    };
    Ok(JniSpi { vm, spi, m })
}
```

示意代码把九个字段压缩成了三个；工程源码中的 `SpiMethods` 会完整缓存九个 ID。只要任意一个名字或签名不匹配，`?` 会立即让桥构造失败，问题在 init 阶段暴露，半初始化的桥不会进入回调线程。初始化阶段的 JNI 错误直接让 init 失败；运行阶段的用户回调异常则由统一回调出口处理。

**回调线程 attach 的演进**（本篇第二个干货）。回调线程是 Rust 起的 native 线程，JVM 不认识它，调 Java 方法前必须 attach。最直觉的写法是 scoped attach（guard 析构时 detach）——但每条回报就是一对待久的 `Attach`/`Detach`，µs 级开销，回报洪泛时直接成为吞吐瓶颈。实际的写法：

```rust
thread_local! {
    static ATTACHED: Cell<bool> = const { Cell::new(false) };
}
ATTACHED.with(|attached| {
    if !attached.get() {
        // 首次：daemon 永久附加——不阻塞 JVM 退出
        if vm.attach_current_thread_as_daemon().is_err() {
            return;
        }
        attached.set(true);
    }
    if let Ok(mut env) = vm.attach_current_thread() {
        callback(&mut env);              // 已附加线程走 TLS 快路径
    }
});
```

首次 daemon 永久附加，之后 `attach_current_thread` 对已附加线程走 TLS 快路径——每条回报的边界成本降为一次线程局部查表。选 daemon 也有讲究：非 daemon 附加会挂住 JVM 退出，SDK 的内部线程不能成为进程退出的钉子。

**回调签名走扁平原始类型**。Java 侧的成交回调长这样：

```java
public void onTrade(long seqNum, long transactTime, long clOrdId, long execId,
                    long lastQty, long cumQty, long leavesQty,
                    long lastPxMantissa, int lastPxScale,
                    int securityId, int market, int side, int ordStatus)
```

JNI 侧对应签名 `(JJJJJJJJIIIII)V`，`call_method_unchecked` 直呼——不走 POJO 的字段反射与 set 样板，边界上零对象分配。代价是 13 个参数得对着文档数，收益由基准说话（见第 07 节，回调路径 JNI 增量很小）。Java 侧想要对象语义，在 `TraderSpi` 实现里自己包——包装成本留在策略侧按需支付。

对应的 Rust 分发代码也是一次定长数组加一次直呼：

```rust
let args: [JValue; 13] = [
    JValue::Long(t.seq_num as i64),
    JValue::Long(t.transact_time.as_nanos()),
    JValue::Long(t.cl_ord_id.get() as i64),
    JValue::Long(t.exec_id.get() as i64),
    JValue::Long(t.last_qty),
    JValue::Long(t.cum_qty),
    JValue::Long(t.leaves_qty),
    JValue::Long(t.last_px.mantissa),
    JValue::Int(t.last_px.scale as i32),
    JValue::Int(t.security_id.get() as i32),
    JValue::Int(t.market.raw() as i32),
    JValue::Int(t.side.raw() as i32),
    JValue::Int(t.ord_status.raw() as i32),
];
let _ = unsafe {
    env.call_method_unchecked(
        self.spi.as_obj(), self.m.trade, VOID,
        &args.each_ref().map(JValue::as_jni),
    )
};
```

`call_method_unchecked` 返回 `JavaException` 时，异常仍以 pending 状态挂在附加线程。统一的 `with_env` 在每次回调后执行 `exception_check`；若发现异常，先 `exception_describe` 输出 Java 类型与堆栈，再 `exception_clear`。当前策略是“记录并继续后续回调”，不会把一条策略异常污染整条 JNI 回调链。

**句柄是 `volatile long`**：`nativeCreate` 返回 i64，Java 侧用 `volatile long handle` 存着，native 层自管生死，`release()` 显式释放——不依赖 finalize，也没有 Cleaner 的不确定性。真正的并发内存安全仍由 C 句柄注册表提供；Java 包装对象不应在成员方法尚未返回时被外部丢弃。

## 05 Python 桥：纯标准库 ctypes，边界设计的验收

JNI 好歹还要写 Rust、把 JNI 符号编进 cdylib。Python 这座桥把接入成本压得更低：**纯标准库 ctypes，零第三方依赖、绑定层无需额外编译**——先构建一次底层 cdylib，Python 侧即可直接加载。第 04 篇说「任何语言拿到头文件就能写对接代码」，这座桥就是验收：结构定义与 `fb_sdk.h` 逐字段翻译成 `ctypes.Structure`，回调表翻译成 `CFUNCTYPE` 字段——几百行纯 Python，没有引入任何新产物。

正向桥很薄：先给动态库函数钉死参数与返回类型，再用 `byref` 传 POD；errno 风格错误码在 Python 侧翻译成异常（`FbSdkError`，`.code` + `.message`），比让每个调用者检查返回码更 Python：

```python
lib.fb_sdk_req_order_insert.restype = ctypes.c_int
lib.fb_sdk_req_order_insert.argtypes = [
    ctypes.c_void_p, ctypes.POINTER(FbNewOrder)
]

def req_order_insert(self, handle: int, order: FbNewOrder) -> int:
    return self._lib.fb_sdk_req_order_insert(handle, ctypes.byref(order))

def _req(self, call) -> None:
    rc = call()
    if rc != enums.FB_OK:
        raise FbSdkError(rc, self._native.last_error(self._handle))
```

`argtypes` 不只是文档：它让 ctypes 在真正进 C 之前完成基本类型检查，并按 ABI 规则封送参数。`last_error` 的 `restype = c_char_p` 还会立刻复制成 Python `bytes`，不会把 C 侧线程局部缓冲的短生命周期泄漏到上层。接下来三处才真正有意思。

**① 价格用 `Decimal` 精确换算。** Python 策略作者手里的是 `Decimal("1700.55")`，绑定层用 `as_tuple()` 拆成尾数 + 指数（170055 × 10⁻²）：

```python
def _to_fb_decimal(value: decimal.Decimal) -> FbDecimal:
    if not value.is_finite():
        raise ValueError(f"price 需为有限 Decimal，得到 {value}")
    sign, digits, exponent = value.as_tuple()
    mantissa = 0
    for digit in digits:
        mantissa = mantissa * 10 + digit
    if sign:
        mantissa = -mantissa
    return FbDecimal(mantissa=mantissa, scale=exponent)
```

必须用 `as_tuple`：`as_integer_ratio` 会约分（1700.55 → 34011/20），分母不再是 10 的幂，换算直接错价。绑定也明确拒绝 `float`，避免把二进制浮点误差伪装成精确报价。这个 bug 是端到端测试抓出来的，测试又一次值回票价。

C 结构只有 `i64 mantissa + i8 scale`，ctypes 默认会对超界整数静默截断。例如 `Decimal("1e128")` 的 scale 原本会从 128 绕成 -128。绑定因此在 `FbDecimal` 的构造和字段赋值两处都检查 `-(2**63) ≤ mantissa < 2**63` 且 `-128 ≤ scale ≤ 127`，上下界测试锁住行为；精确换算解决浮点误差，范围校验解决整数承载能力，两层缺一不可。

**② 回调跳板与 GC 的悬垂陷阱（本篇第三个干货）。** ctypes 的 `CFUNCTYPE` 把 Python 函数包成 C 函数指针，调用时自动获取 GIL——回调跑在 SDK 回调线程上，策略代码完全无感。初始化时，绑定会同时强引用 SPI、九个跳板和整张回调表：

```python
if self._spi_table is not None:
    raise FbSdkError(FB_ERR_ALREADY_INIT, "已 init，禁止重复 init")

self._tramps = [
    _CONNECTED_FN(self._tramp_connected),
    _DISCONNECTED_FN(self._tramp_disconnected),
    _CONFIRM_FN(self._tramp_confirm),
    _TRADE_FN(self._tramp_trade),
    # 其余 5 个跳板
]
self._spi_table = FbSdkSpi(
    user_data=None,
    on_front_connected=self._tramps[0],
    on_disconnected=self._tramps[1],
    on_order_confirm=self._tramps[2],
    on_trade=self._tramps[3],
    # 其余 5 个函数指针
)
```

带 GC 的语言里，FFI 生命周期管理多了一条铁律：**跳板一经 `init` 就被 SDK 线程持有，实例生命周期内绝不重建**。端到端测试里栽过跟头：重复 `init`（哪怕预期失败的那次）重建了跳板列表，旧的 `CFUNCTYPE` 对象被 GC 回收，而 Rust 侧 `SpiBridge` 还攥着指向它们的裸函数指针——下一条回报一到，段错误。Rust 侧的所有权让这类问题编译期就死；Python 侧只能靠生命周期纪律 + 「重复 init 提前拦下」的防御。

**③ 回调参数给拷贝，不给视图。** ctypes 可以把 C 指针包装成指向原内存的「视图」，但那块内存是 Rust 回调线程的栈帧——回调返回即作废。所以跳板在 `try` 内做完判空、复制和用户回调，异常只记日志，绝不穿回 C：

```python
def _tramp_trade(self, _user_data, ptr) -> None:
    try:
        if self._spi and ptr:
            trade = FbTrade.from_buffer_copy(ptr.contents)
            self._spi.on_trade(trade)
    except Exception:
        _log.exception("on_trade 回调异常")
```

`from_buffer_copy` 为每条回报复制 64～112 字节，换来的是策略想存多久就存多久，绝不会悬挂。这与 Java 侧扁平传参（零对象分配）是同一道选择题的反面答案：Python 反正要为每条回调付 GIL 的大头，小拷贝不改变量级。

防漂移也顺势多了第三只眼：Python 侧在**模块导入时**执行与 `fb_sdk.h` 静态断言相同的 sizeof/offsetof 检查——结构漂移在 `import` 阶段就报错，连测试都不用跑（见后文）。

## 06 Go 桥：cgo 回调与跨语言生命周期

Go 绑定同样复用 `libfbsdk_ffi`，但桥的形态不同：cgo 前导区包含随 Go 模块发布的 `fb_sdk.h` 同步副本，Go 层提供 `TraderApi` / `Spi`。请求路径把 Go 结构逐字段写入 C POD 后调用 `fb_sdk_req_*`；回报路径由 C 包装函数转入 `//export go_on_*`，再复制成 Go 值交给用户回调。

Go 指针不能随意长期交给 C 保存，因此 `user_data` 没有直接放 `*apiState`。绑定维护一张 `sync.Map` 槽位表，把状态映射成递增 id，再把 id 写进 `C.malloc` 的 8 字节内存：

```go
func slotNew(st *apiState) unsafe.Pointer {
    p := C.malloc(C.size_t(unsafe.Sizeof(C.int64_t(0))))
    if p == nil { return nil }
    id := slotSeq.Add(1)
    slotTable.Store(id, st)
    *(*C.int64_t)(p) = C.int64_t(id)
    return p
}

func slotState(p unsafe.Pointer) *apiState {
    v, ok := slotTable.Load(*(*int64)(p))
    if !ok { return nil }
    return v.(*apiState)
}
```

这层间接寻址遵守了 cgo 的指针规则：C 只长期持有 C 内存，Go 对象由 Go 容器强引用。普通 goroutine 调用 `Close` 时，原生 destroy 先停机并等待回调线程退出，再释放槽位；若从当前 SPI 回调内调用，destroy 先禁止新回调并把 join 交给 reaper，当前 Go 回调已把状态加载为局部引用，随后释放槽位也不会悬垂。

顺序生命周期闭合之后，还要处理并发。Go `TraderApi` 的操作锁负责稳定读取 handle、阻止 Close 后的新调用和让重复 Close 幂等；Rust C ABI 的注册表负责更底层的竞态：请求先取得 `Arc` 再进 `Mutex`，destroy 先从表中摘除令牌，再与已经进入的请求或 join 会合。因此 `Close` 与请求、另一次 `Close` 并发时，最坏只是请求看到已关闭句柄，不会 use-after-free 或 double free。Go 的 race detector 守 Go 状态，Rust 的所有权层守跨 FFI 句柄。

回调异常也有语言自己的边界。Python 跳板用 `try/except`，C++ 跳板用 `try/catch`，JNI 检查并清除 pending exception，Go 的每个 `go_on_*` 入口则先 `defer recoverCallback(...)`。用户 `Spi` panic 会被记录并结束当前回调，后续回调线程继续工作。

`make test` 会构建 cdylib 后执行 `go test -race ./...`，覆盖精确 ABI 版本、未初始化错误、回调 panic、mock 柜台下单/成交/撤拒、黄金帧，以及可选真柜台回环。仓库 CI 监听 `go/**` 并执行同一命令。

## 07 防漂移：让 ABI 漂移活不过 CI

上一篇讲过布局断言互为对拍，这里把三份布局定义与 Go 的头文件复用摆在一起看：

```c
/* fb_sdk.h（C 编译器在编译调用方时断言） */
FB_SDK_STATIC_ASSERT(sizeof(fb_trade_t) == 80, "fb_trade_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_trade_t, last_px) == 56, "fb_trade_t ABI");
```

```rust
// fbsdk-ffi/tests/layout.rs（CI 在构建 SDK 时断言）
assert_eq!(std::mem::size_of::<fb_trade_t>(), 80);
assert_eq!(std::mem::offset_of!(fb_trade_t, last_px), 56);
```

```python
# python/tests/test_layout.py（pytest 断言；fbsdk._ffi 在 import 时也查一遍）
assert ctypes.sizeof(FbTrade) == 80
assert FbTrade.last_px.offset == 56
```

规则一句话：**结构变更必须同步更新，否则 CI 红**。Rust、C、Python 各有布局断言；Go 不再维护第四份 POD 镜像，而是由 cgo 包含随模块发布的头文件副本，构建时执行同一组 C 静态断言，`make check-header` 再保证副本与权威头文件逐字节一致。不指望人记，指望门禁。布局一致还不等于版本兼容，因此 Python 在加载动态库后再查一次 ABI 版本：

```python
native = NativeLib(ctypes.CDLL(str(candidate)))
version = native.abi_version()
if version != enums.ABI_VERSION:
    raise OSError(
        f"ABI 版本不匹配：动态库 {version}，绑定要求 {enums.ABI_VERSION}"
    )
```

布局断言防的是“同一版本的结构悄悄错位”，版本探测防的是“绑定误载不兼容动态库”，两道门解决的是两类问题。Go 与 Python 都要求动态库 ABI 与绑定版本精确相等，因此旧版和未来不兼容版都会被拒绝；cgo 消费受 `check-header` 门禁约束的头文件副本，不再存在手工 POD 镜像漏同步的问题。

Go 还有一条独立的协议防漂移线：`go/mockexchange` 的回包与 Rust `fcp-proto` 生成的黄金帧逐字节对拍。这能发现 wire 编码变化，却不能替代 C POD 的内存布局检查——线上协议与进程内 ABI 是两层不同的契约。

基准数据同样防漂移。Java/C++/Python 的 e2e 基准由「模板帧 + 补丁 seq」驱动：`gen_report_fixture` 生成真实的回报模板帧和序号偏移，mock 柜台按模板满速推送；各侧 setup 做**投喂自校验**——模板与当前协议不符，基准直接失败退出（Python 侧还多查一道：首条确认的 `cl_ord_id` 必须等于模板值）。基准测试最怕静默测错数据：跑得飞快、测的却不是那条路径，数字再漂亮也是自欺。fcp tag 升级后重新生成一次模板即可。

## 08 四层基准：量出跨语言桥的真实成本

方法论一句话：**同一套管线，已有四层各测一遍，层间差值近似反映绑定层附加成本**。这里的四层是 Rust / C++ / Java / Python；Go 尚无同口径 benchmark，不能仅凭功能测试推断其边界成本。不同语言的 harness 与运行时并不完全相同，所以这里做的是同机同路径的工程估算，不把差值冒充严格的因果分解。三个基准：

| 基准 | 路径 |
|---|---|
| `req_order_insert` | 纯下行：FFI/JNI/ctypes 调用 → 请求管道 → 写线程（mock 只吞字节） |
| `order_roundtrip` | 下单回路：提交 → 线上 → 解码 → 序号跟踪 → 回调送达 |
| `report_flood` | 纯上行：mock 满速推送 → 解码 → 序号跟踪 → 事件管道 → 回调分发 |

Rust 层用 criterion（每迭代 128 笔，摊薄调度噪声）；C++ 层自制 harness（batch=128 × 9 样本取中位/均值）；Java 层 JMH（avgt，5×1s 测量）；Python 层沿用 C++ 的 harness 口径（batch=128 × 9 样本），`flood` 改固定窗旁观采样（缘由见下）。全部在回环 socket 上测，mock 柜台三种模式（只吞字节 / 回显确认 / 满速推送）与生产回调路径逐帧同构。

仓库把四层入口都固化成了命令，数据对应 workspace `0.3.0` 的开发快照与 release LTO 构建；换机器复测时应重跑全套，不要把下表当成跨机器排行榜：

```sh
cargo bench -p fbsdk-rt
./scripts/bench_cpp.sh
./scripts/bench_java.sh
./scripts/bench_python.sh
```

**实测数字（Apple M4 Pro，回环 socket）**：

| 基准（每笔/每条） | Rust 内核 | C++（经 C ABI） | Java（经 JNI） | Python（经 ctypes） |
|---|---|---|---|---|
| 请求下行 `req_order_insert` | —（编码 9ns + 入队） | **0.020 µs** | **0.116 µs** | **≈2.8 µs** |
| 下单回路 `order_roundtrip` | ≈2.9 µs | **2.7 µs** | **3.1 µs** | **≈8.7 µs** |
| 回报洪泛 `report_flood` | ≈0.23 µs（≈440 万条/秒） | **0.22 µs** | **0.24 µs** | **≈1 µs（空闲；后台高负载劣化到 ≈10 µs）** |
| 单帧解码 `decode(order_confirm)` | 49 ns | —（同一内核） | —（同一内核） | —（同一内核） |
| 单帧编码 `encode(new_order_single)` | 9 ns | — | — | — |
| POD 转换 | 2–9 ns | — | — | — |

一张表，四个结论：

**① 下行路径，JNI 的增量约 96ns。** C++ 20ns vs Java 116ns——差值主要来自 JNI 方法分发与参数封送，也包含两套 harness 的细小差异。对下单路径这是零头：策略到柜台的网络往返以十微秒计。

**② 回路三层在 2.7–3.1µs 同一档位，Python 到 8.7µs。** 前三层的成本大头是回环 TCP 往返 + 三线程切换，语言边界被彻底淹没，C++ 与 Rust 的 0.2µs 差值在机器噪声范围内。Python 多出来的约 6µs 包含 ctypes 调用、GIL 交接、回调跳板和 Python 函数分发——量级仍是微秒，相对十微秒级的网络往返依然不构成瓶颈。

**③ 回调洪泛路径，JNI 桥的增量很小，Python 桥主要受 GIL 支配。** 226 / 224 / 237 ns——前三条几乎重合。这就是第 04 节两个优化的回报：`JMethodID` 一次缓存 + 原始类型直传 + daemon 一次附加，让每条回报的 JNI 成本只剩一次查表和基本封送；如果当初用 scoped attach 每条回报 Attach/Detach 一对（µs 级），这条曲线会是另一个量级。Python 空闲时实测 ≈124 万条/秒（≈0.8 µs/条）：每条回报的成本包括一次 GIL 获取、一次 Python 调用、ctypes 跳板和一次小拷贝。但注意它对 CPU 调度极其敏感——同一台机器后台高负载（编译、索引）时实测劣化到十万条/秒级。原因结构性地写在 GIL 上：**回调是单线程串行段**，前三个绑定层的回调成本是「每线程各自的纳秒」，Python 是「全进程排队的一条队」。这是运行时模型带来的选型代价。

**④ 基准测量本身会污染被测对象——Python 特有的一课。** 初版 harness 的等待循环用 `sleep(0)` 高频轮询计数器，实测把 flood 吞吐压掉一个数量级（124 万 → 3 万条/秒）：等待者每次醒都要抢 GIL，把回调线程饿着了。C++/Java 的自旋等待不抢任何锁，照搬即错。修正后回路等待用 50µs 低频轮询（对 128 笔批量引入有界滞后），flood 干脆改成固定窗旁观采样——窗口内等待者只醒十几次，干扰可忽略。给所有带 GIL 运行时的基准写了一条普适规矩：**等待必须让路，测量不得上路**。

方法论兜底一句：e2e 数字高度依赖机器与回环实现，绝对值仅作参考；**同一台机器、同一套管线下的层间关系才是本文想量出来的东西**——而它告诉我们：在这份实现和这台机器上，C++/Java 的桥是纳秒级，Python 的微秒级代价主要来自 ctypes、GIL 与 Python 调用；三线程模型又把回调开销圈在回调侧，心跳与重连仍在 Rust 内核里运行。选 C++ 还是 Java，首先是生态与团队的问题；选 Python，则是用吞吐上限换开发速度，但不拿柜台连接的活性做交换。

## 09 结尾：SDK 篇章收束

五篇走到这里：协议有了（01–03），SDK 有了（04–05）。策略侧从裸 socket 到 `reqOrderInsert()`，中间的会话管理、按序回报、跨语言桥接全部收进一个 cdylib——一个 Rust 内核，C++、Java、Python、Go 都能接。现有数据表明 C++/Java 桥是纳秒级、Python 桥是微秒级；Go 已补齐并发生命周期、ABI 门禁与功能回环，但尚无同口径 benchmark，因此不对它的边界成本下性能结论。

下一步轮到柜台本尊：**第 06 篇，柜台的架构设计**——收单、风控、撮合、回报流水线怎么排布，回环那 2.7µs 的另一端长什么样。

---

**系列文章**

1. [FlexBin：从 FIX 到 SBE，写给极速柜台的二进制协议](https://mp.weixin.qq.com/s/oMHZQT3newFSPMIqEBxizQ)
2. [FCP：基于 FlexBin 设计极速柜台协议](https://mp.weixin.qq.com/s/ugqDePMyKjVv9QefmD3rFw)
3. [基于 Rust 实现 FCP：一笔委托的 4 纳秒解码](https://mp.weixin.qq.com/s/QAAZ7A9pLsfqeob5FguoCw)
4. [FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口](https://mp.weixin.qq.com/s?__biz=MzI3MTAxNDYyNA==&mid=2247483844&idx=1&sn=36337fc45be9a215f65ec0a8b9a597aa)

**仓库**：[github.com/xinchentechnote/fbsdk](https://github.com/xinchentechnote/fbsdk)
