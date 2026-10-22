# FB-SDK 实现：Rust 实现核心，FFI 打通 C++/Java/Python

> 「用 Rust 造极速柜台」第 05 篇
>
> 声明：自研学习项目，沪深两市协议信息全部来自公开规范，不构成任何生产系统建议。
>
> 上篇：[FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口](【第 04 篇链接】)

## 01 开篇：从契约到代码

上一篇钉死了三份契约：CTP-like 的 Api/Spi 接口、三线程双管道的线程模型、句柄 + 回调表 + POD 的 C ABI。契约白纸黑字，本篇把它们落成代码。

照例先给全景——一笔委托从 Java 策略发出、到回报回到策略手里，完整走一遍这条链路，全篇就按这张图讲：

```mermaid
sequenceDiagram
    autonumber
    participant S as Java 策略
    participant A as FbTraderApi (Java)
    participant N as JNI 桥 (Rust)
    participant W as 写线程
    participant X as 柜台 / mock
    participant I as IO 线程
    participant C as 回调线程

    S->>A: reqOrderInsert(...)
    A->>N: nativeReqOrderInsert(...)
    N->>N: 构造 FCP 消息 → 请求管道
    N-->>S: 返回（µs 级）
    W->>W: 取请求 → FlexBin 编码
    W->>X: socket 写
    X-->>I: OrderConfirm 帧流
    I->>I: 解码 → SeqTracker 按序
    I->>C: 事件管道
    C->>C: attach JVM（首次 daemon 附加）
    C->>S: spi.onOrderConfirm(...)
```

动线：**内核（fbsdk-rt）→ C 桥（fbsdk-ffi）→ JNI 桥 → Python 桥 → 防漂移 → 四层基准**。

## 02 fbsdk-rt：把三线程写成「最简正确结构」

**字段即架构。** `FbTraderApi` 的成员列表就是上一篇的架构图：

```rust
pub struct FbTraderApi {
    req_tx: Option<mpsc::Sender<Req>>,  // 请求管道；None 即未 init
    shutdown: Arc<AtomicBool>,           // 关停标志
    io: Option<JoinHandle<()>>,          // IO 线程
    writer: Option<JoinHandle<()>>,      // 写线程
    cb: Option<JoinHandle<()>>,          // 回调线程
    seq: Arc<AtomicU64>,                 // 出向请求序号
    spi: Option<Box<dyn TraderSpi>>,     // init 时移交给回调线程
}
```

`Option` 的语义值得注意：init 前是 `None`，`join` 之后归 `None`——所以同一个实例可以重新 `register_spi` + `init`，断线重连之外，连「重建会话」都是同一个句柄。

三个线程用 `std::thread::Builder` 显式命名（`fbsdk-io` / `fbsdk-io-writer` / `fbsdk-cb`）。这是不起眼但回报极高的习惯：出了问题，`ps -T` 或日志里一眼认出哪条线程在作妖。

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

三个细节：

- **BTreeMap 是刻意的**：按 key 有序，弹出时永远从 `last_applied + 1` 取，回放天然有序，不需要再排一次；
- **overflow 只置位、不清除**，由 IO 线程检查后执行断开——状态与动作分离，`feed()` 保持纯函数手感；
- 行为直接写进单测。跳过 1 收到 3 → 缓存并请求补 1；补了 2 仍缺 1 → 重申补发；补上 1 → 1/2/3 依次回放；永不补 1、灌到 4098 条 → overflow 置位。文档会过期，断言不会。

### 写线程：一个 recv_timeout 管三件事

```rust
match req_rx.recv_timeout(Duration::from_millis(100)) {
    Ok(req) => { /* 编码落 socket；顺带刷新心跳计时 */ }
    Err(Timeout) => { /* 空闲：到点补发心跳；连接不在则标 stale */ }
    Err(Disconnected) => return,  // API 已 drop，线程退出
}
```

100ms 的节拍一石三鸟：它是心跳的时钟（空闲才发，发单频繁时由 `Ok` 分支刷新计时、不额外占用带宽）、是关停的感知窗口（shutdown 置位最多 100ms 内响应）、也是断线后清空 stale 请求的检查点。

配套的 `sleep_shutdown_aware` 处理重连退避：不能傻睡 30 秒——50ms 步进轮询 shutdown，关停指令永远及时响应。

### 生命周期安全两则

- **`Drop` 只置位、不 join**：API 实例完全可能在回调线程上被 drop（比如回调里把 Arc 的最后一个引用扔了），这时候线程 join 自己就是死锁。所以 `Drop` 里只做 `shutdown.store(true)` + 关闭请求管道，各线程感知后自行退出；
- **`join()` 的契约写死**「不可在回调线程上调用」——同样是 join 自己会死锁。文档写明，越界的责任在调用方。

还有一个类型层面的小设计：业务回报（`OrderConfirm`/`Trade`）直接传协议层的借用结构——它们在回调线程上就地分发，借用没问题；查询应答要**跨线程移交**（IO → 回调线程，里面还有 `String`），所以有 `XxxRspOwned` 变体。所有权语义直接写进类型名，看名字就知道这个结构走过线程边界。

## 03 fbsdk-ffi：C ABI 层的正反两座桥

**句柄管理**。C 侧的 `void*` 在 Rust 侧始终是有类型的 Box：

```rust
struct SdkInner {
    api: Option<FbTraderApi>,       // join 后置 None
    spi_c: Option<fb_sdk_spi_t>,    // 回调表留档
    last_error: String,             // fb_sdk_last_error 的数据源
}
```

`fb_sdk_create` = `Box::into_raw(Box::new(SdkInner { .. }))`，`fb_sdk_destroy` = `Box::from_raw` 后 drop。类型只在 Rust 世界里存在，C 拿到的永远是黑盒。

**正向桥**（请求路径）：六个导出函数一个模式——判空 → `with_api` 取 `&FbTraderApi` → POD 转 FCP 结构 → 调 `req_xxx` → 错误码映射。POD 转换是纯字段搬运：

```rust
let pod_order = unsafe { *order };        // 按值拷贝 64 字节过边界
let msg = pod::nos_from_pod(&pod_order);  // 纯赋值转换，2~9ns
api.req_order_insert(msg)                 // seq_num 在 rt 层分配
```

`with_api` 把「空句柄 / 未初始化 / 发送失败」三种错误码的映射收在一处，六个函数不再各写一遍——模式统一本身就是设计。

**反向桥**（回调路径）：`SpiBridge` 实现 Rust 的 `TraderSpi` trait，每个回调干两件事——POD 转换 + C 函数指针调用：

```rust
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

回调表里的 `None` = 调用方不关心 → 静默跳过。加上 trait 的默认空实现，「回调可选用」在 Rust / C++ / Java 三层语义一致。

**panic 边界**：每个导出函数一层 `catch_unwind`，panic → 记日志 → 返回默认值或 `FB_ERR_PANIC`。个别闭包持有裸指针引用需要 `AssertUnwindSafe`——这是 FFI 边界上少数几处「明知故犯」，注释写明理由。

**last_error**：`thread_local!` 的 `CString` 缓冲，按句柄读描述。「有效期只到同线程下一次调用之前」这条契约写在头文件注释里——C 的字符串生命周期，永远要白纸黑字。

## 04 JNI 桥：同一个 cdylib 里的 Java 门

**构建形态是本篇的核心卖点**：`feature = "jni"` 打开时，`Java_com_fbsdk_FbTraderApi_nativeXxx` 系列符号与 C ABI 编进**同一个 cdylib**。交付物就是一个 `libfbsdk_ffi.dylib`（Linux 下 `.so`）：

- C++ 拿去直接 `-lfbsdk_ffi` 链接；
- Java 一行 `System.loadLibrary("fbsdk_ffi")` 按名加载。

一份二进制，两门语言，没有第二个产物要维护。

**`nativeInit` 干三件事**：

1. `env.get_java_vm()` 把 `JavaVM` 存进 `OnceLock`——回调线程手里没有 `JNIEnv`，只有 `JavaVM` 能随时再取；
2. `new_global_ref` 持住 SPI 对象。JNI 的本地引用出了 native 方法就失效，而回调发生在另一个线程、另一个时刻——必须全局引用；
3. 一次解析全部 9 个 `JMethodID` 并缓存。

第三件事一箭双雕。其一，**签名校验前置**：`GetMethodID` 按签名找方法，`TraderSpi.java` 哪怕改了一个参数类型，`init` 当场失败——接口漂移在初始化时刻暴露，而不是第一条回报到来时在深夜炸雷。其二，每条回报省掉一次 `GetMethodID` 的字符串查找。

**回调线程 attach 的演进**（本篇第二个干货）。回调线程是 Rust 起的 native 线程，JVM 不认识它，调 Java 方法前必须 attach。最直觉的写法是 scoped attach（guard 析构时 detach）——但每条回报就是一对待久的 `Attach`/`Detach`，µs 级开销，回报洪泛时直接成为吞吐瓶颈。实际的写法：

```rust
thread_local! {
    static ATTACHED: Cell<bool> = const { Cell::new(false) };
}
if !ATTACHED.get() {
    // 首次：daemon 永久附加——不阻塞 JVM 退出
    vm.attach_current_thread_as_daemon()?;
    ATTACHED.set(true);
}
let mut env = vm.attach_current_thread()?;  // 之后：TLS 快路径
```

首次 daemon 永久附加，之后 `attach_current_thread` 对已附加线程走 TLS 快路径——每条回报的边界成本降为一次线程局部查表。选 daemon 也有讲究：非 daemon 附加会挂住 JVM 退出，SDK 的内部线程不能成为进程退出的钉子。

**回调签名走扁平原始类型**。Java 侧的成交回调长这样：

```java
public void onTrade(long seqNum, long transactTime, long clOrdId, long execId,
                    long lastQty, long cumQty, long leavesQty,
                    long lastPxMantissa, int lastPxScale,
                    int securityId, int market, int side, int ordStatus)
```

JNI 侧对应签名 `(JJJJJJJJIIIII)V`，`call_method_unchecked` 直呼——不走 POJO 的字段反射与 set 样板，边界上零对象分配。代价是 13 个参数得对着文档数，收益由基准说话（见第 07 节，回调路径 JNI 几乎免费）。Java 侧想要对象语义，在 `TraderSpi` 实现里自己包——包装成本留在策略侧按需支付。

**句柄是 `long`**：`nativeCreate` 返回 i64，Java 侧一个 `long handle` 存着，native 层自管生死，`release()` 显式释放——不依赖 finalize，也没有 Cleaner 的不确定性。

## 05 Python 桥：纯标准库 ctypes，边界设计的验收

JNI 好歹还要写 Rust、编进 cdylib。Python 这座桥把「零成本」演绎到了极致：**纯标准库 ctypes，零第三方依赖、零编译步骤**——`import fbsdk` 之前唯一的构建动作是 `cargo build` 出那个 cdylib。第 04 篇说「任何语言拿到头文件就能写对接代码」，这座桥就是验收：结构定义与 `fb_sdk.h` 逐字段翻译成 `ctypes.Structure`，回调表翻译成 `CFUNCTYPE` 字段——几百行纯 Python，没有引入任何新产物。

正向桥没什么可说——`req_order_insert` 把字段填进结构体、`byref` 递进去，errno 风格错误码在 Python 侧翻译成异常（`FbSdkError`，`.code` + `.message`），比返回码检查更 Python。有意思的是三处。

**① 价格用 `Decimal` 精确换算。** Python 策略作者手里的是 `Decimal("1700.55")`，绑定层用 `as_tuple()` 拆成尾数 + 指数（170055 × 10⁻²）——必须用 `as_tuple`：`as_integer_ratio` 会约分（1700.55 → 34011/20），分母不再是 10 的幂，换算直接错价。这个 bug 是端到端测试抓出来的，测试又一次值回票价。

**② 回调跳板与 GC 的悬垂陷阱（本篇第三个干货）。** ctypes 的 `CFUNCTYPE` 把 Python 函数包成 C 函数指针，调用时自动获取 GIL——回调跑在 SDK 回调线程上，策略代码完全无感。但带 GC 的语言里，FFI 生命周期管理多了一条铁律：**跳板一经 `init` 就被 SDK 线程持有，实例生命周期内绝不重建**。端到端测试里栽过跟头：重复 `init`（哪怕预期失败的那次）重建了跳板列表，旧的 `CFUNCTYPE` 对象被 GC 回收，而 Rust 侧 `SpiBridge` 还攥着指向它们的裸函数指针——下一条回报一到，段错误。Rust 侧的所有权让这类问题编译期就死；Python 侧只能靠生命周期纪律 + 「重复 init 提前拦下」的防御。

**③ 回调参数给拷贝，不给视图。** ctypes 可以把 C 指针包装成指向原内存的「视图」，但那块内存是 Rust 回调线程的栈帧——回调返回即作废。所以每个跳板都 `from_buffer_copy` 一份（64–112 字节的 memcpy）再交给策略，策略想存多久存多久。每条回报多一次小拷贝，换「绝不悬挂」——与 Java 侧扁平传参（零对象分配）是同一道选择题的反面答案：Python 反正要为每条回调付 GIL 的大头，拷贝的小钱不改变量级。

防漂移也顺势多了第三只眼：Python 侧在**模块导入时**执行与 `fb_sdk.h` 静态断言相同的 sizeof/offsetof 检查——结构漂移在 `import` 阶段就报错，连测试都不用跑（见下节）。

## 06 防漂移：让 ABI 漂移活不过 CI

上一篇讲过布局断言互为对拍，这里把三侧代码摆在一起看：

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

规则一句话：**结构变更必须三侧同步更新，否则 CI 红**。不指望人记，指望门禁。

基准数据同样防漂移。Java/C++/Python 的 e2e 基准由「模板帧 + 补丁 seq」驱动：`gen_report_fixture` 生成真实的回报模板帧和序号偏移，mock 柜台按模板满速推送；各侧 setup 做**投喂自校验**——模板与当前协议不符，基准直接失败退出（Python 侧还多查一道：首条确认的 `cl_ord_id` 必须等于模板值）。基准测试最怕静默测错数据：跑得飞快、测的却不是那条路径，数字再漂亮也是自欺。fcp tag 升级后重新生成一次模板即可。

## 07 四层基准：量出跨语言桥的真实成本

方法论一句话：**同一套管线，四层各测一遍，差值即绑定层附加成本**。三个基准：

| 基准 | 路径 |
|---|---|
| `req_order_insert` | 纯下行：FFI/JNI/ctypes 调用 → 请求管道 → 写线程（mock 只吞字节） |
| `order_roundtrip` | 下单回路：提交 → 线上 → 解码 → 序号跟踪 → 回调送达 |
| `report_flood` | 纯上行：mock 满速推送 → 解码 → 序号跟踪 → 事件管道 → 回调分发 |

Rust 层用 criterion（每迭代 128 笔，摊薄调度噪声）；C++ 层自制 harness（batch=128 × 9 样本取中位/均值）；Java 层 JMH（avgt，5×1s 测量）；Python 层沿用 C++ 的 harness 口径（batch=128 × 9 样本），`flood` 改固定窗旁观采样（缘由见下）。全部在回环 socket 上测，mock 柜台三种模式（只吞字节 / 回显确认 / 满速推送）与生产回调路径逐帧同构。

**实测数字（Apple M4 Pro，回环 socket）**：

| 基准（每笔/每条） | Rust 内核 | C++（经 C ABI） | Java（经 JNI） | Python（经 ctypes） |
|---|---|---|---|---|
| 请求下行 `req_order_insert` | —（编码 9ns + 入队） | **0.020 µs** | **0.116 µs** | **≈2.8 µs** |
| 下单回路 `order_roundtrip` | ≈2.9 µs | **2.7 µs** | **3.1 µs** | **≈8.7 µs** |
| 回报洪泛 `report_flood` | ≈0.23 µs（≈440 万条/秒） | **0.22 µs** | **0.24 µs** | **≈1 µs（空闲；后台高负载劣化到 ≈10 µs）** |
| 单帧解码 `decode(order_confirm)` | 49 ns | —（同一内核） | —（同一内核） | —（同一内核） |
| 单帧编码 `encode(new_order_single)` | 9 ns | — | — | — |
| POD 转换 | 2–9 ns | — | — | — |

四行数字，四个结论：

**① 下行路径，JNI 的边界成本约 96ns。** C++ 20ns vs Java 116ns——多出来的就是一次 JNI 调用的固定开销（方法分发 + 参数封送）。对下单路径这是零头：策略到柜台的网络往返以十微秒计。

**② 回路三层在 2.7–3.1µs 同一档位，Python 到 8.7µs。** 前三层的成本大头是回环 TCP 往返 + 三线程切换，语言边界被彻底淹没，C++ 与 Rust 的 0.2µs 差值在机器噪声范围内。Python 多出来的约 6µs，是两次 GIL 进出（req 调用一次、回调一次）加回调跳板的 Python 侧开销——量级仍是微秒，相对十微秒级的网络往返依然不构成瓶颈。

**③ 回调洪泛路径，JNI 桥近乎免费，Python 桥是 GIL 的独角戏。** 226 / 224 / 237 ns——前三条几乎重合。这就是第 04 节两个优化的回报：`JMethodID` 一次缓存 + 原始类型直传 + daemon 一次附加，让每条回报的 JNI 成本只剩一次查表和基本封送；如果当初用 scoped attach 每条回报 Attach/Detach 一对（µs 级），这条曲线会是另一个量级。Python 空闲时实测 ≈124 万条/秒（≈0.8 µs/条）：每条回报的成本就是一次 GIL 获取 + 一次 Python 调用 + 一次小拷贝。但注意它对 CPU 调度极其敏感——同一台机器后台高负载（编译、索引）时实测劣化到十万条/秒级。原因结构性地写在 GIL 上：**回调是单线程串行段**，前三个绑定层的回调成本是「每线程各自的纳秒」，Python 是「全进程排队的一条队」。这是选型的真实代价，不是绑定写得差。

**④ 基准测量本身会污染被测对象——Python 特有的一课。** 初版 harness 的等待循环用 `sleep(0)` 高频轮询计数器，实测把 flood 吞吐压掉一个数量级（124 万 → 3 万条/秒）：等待者每次醒都要抢 GIL，把回调线程饿着了。C++/Java 的自旋等待不抢任何锁，照搬即错。修正后回路等待用 50µs 低频轮询（对 128 笔批量引入有界滞后），flood 干脆改成固定窗旁观采样——窗口内等待者只醒十几次，干扰可忽略。给所有带 GIL 运行时的基准写了一条普适规矩：**等待必须让路，测量不得上路**。

方法论兜底一句：e2e 数字高度依赖机器与回环实现，绝对值仅作参考；**同一台机器、同一套管线下的层间差值才是本文想量出来的东西**——而它告诉我们：语言边界不背性能锅，C++/Java 的桥是纳秒级，Python 的微秒级代价来自 GIL 而非边界，且被 SDK 的三线程模型圈在回调侧——心跳与重连在 Rust 内核里照跑，回调再慢也不拖垮会话。选 C++ 还是 Java，是生态与团队的问题，不是纳秒的问题；选 Python，是把吞吐上限换开发速度的交易，柜台连接的活性不在交换之列。

## 08 结尾：SDK 篇章收束

五篇走到这里：协议有了（01–03），SDK 有了（04–05）。策略侧从裸 socket 到 `reqOrderInsert()`，中间的会话管理、按序回报、跨语言桥接全部收进一个 cdylib——一个 Rust 内核，C++、Java、Python 都能接：C++ 纳秒级、Java 纳秒级、Python 微秒级但零依赖零编译。

下一步轮到柜台本尊：**第 06 篇，柜台的架构设计**——收单、风控、撮合、回报流水线怎么排布，回环那 2.7µs 的另一端长什么样。

---

**系列文章**

1. [FlexBin：从 FIX 到 SBE，写给极速柜台的二进制协议](https://mp.weixin.qq.com/s/oMHZQT3newFSPMIqEBxizQ)
2. [FCP：基于 FlexBin 设计极速柜台协议](https://mp.weixin.qq.com/s/ugqDePMyKjVv9QefmD3rFw)
3. [基于 Rust 实现 FCP：一笔委托的 4 纳秒解码](https://mp.weixin.qq.com/s/QAAZ7A9pLsfqeob5FguoCw)
4. FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口【第 04 篇链接】

**仓库**：【仓库地址】
