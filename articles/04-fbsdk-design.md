# FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口

> 「用 Rust 造极速柜台」第 04 篇
>
> 声明：自研学习项目，沪深两市协议信息全部来自公开规范，不构成任何生产系统建议。

## 01 开篇：柜台有了，策略怎么接进来？

前三篇我们把协议做完了：第 01 篇的 FlexBin 解决「一条消息如何变成字节」，第 02 篇的 FCP 在它之上钉死了柜台的 22 条消息，第 03 篇用 Rust 把编解码做到一笔委托 4 纳秒解码。到这里，柜台已经「会说话」了。

但把镜头转向策略开发者，问题换了一副面孔：

- TCP 连接怎么管？断线了怎么办？
- 登录、心跳、序号对账这些会话杂务谁来干？
- 回报乱序、重复、缺口怎么处理？
- C++、Java、Python、Go 策略，分别怎么接？

让每个策略都对着 FlexBin 帧手写编解码，显然不现实。策略需要的是一个 SDK：`reqOrderInsert()` 一发，回调里收回报，其余的全别管。

而给这个 SDK 画接口，我们没有犹豫太久：**照着 CTP 长**。CTP（上期技术综合交易平台）是国内程序化交易绕不开的名字——大量存量策略代码、教材、开源封装都围着它的 Api/Spi 模型转，`ReqXxx` 下行、`OnRtnXxx` 回调，是国内量化开发者进了肌肉记忆的交互方式。

于是 FB-SDK 的定位一句话：**接口长得像 CTP，内里是一颗 Rust 内核**。策略作者几乎零成本迁移，柜台作者得到 Rust 的内存安全与性能。

本篇讲设计——接口怎么画、线程怎么跑、边界怎么定，以及每个决定背后的「为什么」。先上总体架构：

```mermaid
graph TB
    subgraph SL["策略层"]
        CPP["C++ 策略"]
        JAVA["Java 策略"]
        PY["Python 策略"]
        GO["Go 策略"]
        RS["Rust 策略"]
    end
    subgraph IF["接口面"]
        HPP["fb_sdk.hpp<br/>C++ RAII 封装"]
        JB["FbTraderApi / TraderSpi<br/>Java 绑定"]
        PYB["FbTraderApi / TraderSpi<br/>Python 绑定（ctypes）"]
        GOB["TraderApi / Spi<br/>Go 绑定（cgo）"]
        RT["FbTraderApi / TraderSpi<br/>Rust trait"]
    end
    FFI["C ABI：libfbsdk_ffi<br/>句柄 + 回调表 + POD 直传"]
    subgraph CORE["Rust 内核 fbsdk-rt"]
        T1["IO 线程"]
        T2["写线程"]
        T3["回调线程"]
    end
    FCP["FCP 协议<br/>FlexBin 编解码"]
    EX["极速柜台"]

    CPP --> HPP
    JAVA --> JB
    PY --> PYB
    GO --> GOB
    RS --> RT
    HPP --> FFI
    JB --> FFI
    PYB --> FFI
    GOB --> FFI
    FFI --> CORE
    RT --> CORE
    CORE --> FCP
    FCP --> EX
```

Rust 策略直连内核；C++ 走 C ABI；Java 走 JNI——而 JNI 底层同样是 C ABI；Python 走 ctypes，Go 走 cgo，加载的仍是同一个 cdylib。五条路最终汇进同一个 Rust 内核，这就是「一个内核，多种方言」。

## 02 设计原点：CTP-like，而不是再造一套 API

FB-SDK 的接口分两面：`FbTraderApi` 是请求接口，`TraderSpi` 是回调接口（在 SDK 专用回调线程上触发）。Rust 请求路径内部用了 channel 与原子序号，但 API 本体还拥有 SPI 和可变生命周期状态，不承诺 `Sync`；跨线程共享同一 Rust 实例须外部加锁。C ABI 则通过“不透明令牌 → `Arc<Mutex<SdkInner>>`”注册表同步同一句柄上的请求、join 与 destroy，并让已进入调用的线程持有 `Arc` 到返回。生命周期与 CTP 逐条对齐：

| CTP | FB-SDK（Rust / C++ / Java / Python / Go） | 说明 |
|---|---|---|
| `CreateFtdcTraderApi` | `create()` / `Create()` / `new FbTraderApi()` / `FbTraderApi()` | 创建实例 |
| `RegisterSpi` | `register_spi` / `RegisterSpi` / `registerSpi`（各语言同名异构） | 注册回调（init 之前） |
| `Init` | `init(addr, config)` | 连接 → 登录，**立即返回** |
| `ReqOrderInsert` 等 | `req_order_insert` 等（C++/Go 大写驼峰、Java 小写驼峰、Python 蛇形） | 报单、撤单、查询 |
| `OnFrontConnected` / `OnRtnOrder` / `OnRtnTrade` | `on_front_connected` / `on_order_confirm` / `on_trade` | 回调 |
| `Join` / `Release` | `join` | ⚠️ 语义有差异，见下 |

「长得像」不等于「照抄」。有三个地方我们**有意**做得和 CTP 不一样，每个都是权衡后的决定：

**① join 的语义反转。** CTP 的 `Join` 是等待后台线程自然退出——程序收尾时调用。但 FB-SDK 的自动重连是常开的，会话永远不会「自然结束」，等是等不到的。所以 `join` 被重新定义为**主动关停**：置位 shutdown、依次回收三条线程。同名不同义，文档里写死，不能含糊。

**② 回报三合一。** CTP 里一笔委托的反馈散落在 `OnRspOrderInsert`（柜台拒绝）、`OnErrRtnOrderInsert`（交易所拒绝）、`OnRtnOrder`（状态流转）、`OnRtnTrade`（成交）多个回调。FB-SDK 只留一个 `on_order_confirm`——因为协议层（02 篇）本来就把「柜台对委托的每一次应答」定成了一条 `OrderConfirm` 消息，用 `exec_type` 区分受理 / 撤单确认 / 拒绝，成交单独走 `on_trade`。**接口忠于协议**：策略的委托状态机只需要盯一个入口。

**③ 序号两线分离。** `seq_num`（请求通道序号）由 SDK 自动分配，调用方填什么都不影响——传入值直接被覆盖；调用方只管 `cl_ord_id`（自己的订单号），回报关联、查询、幂等重发全靠它。策略作者永远不用回答「序号该填几」这种问题。

还有一个 Rust 特有的加分项。`TraderSpi` 是个 trait，查询应答类回调全部带默认空实现：

```rust
pub trait TraderSpi: Send + 'static {
    fn on_front_connected(&mut self);
    fn on_disconnected(&mut self, _reason: &str);
    fn on_order_confirm(&mut self, _confirm: &OrderConfirm);
    fn on_trade(&mut self, _trade: &Trade);
    fn on_cancel_reject(&mut self, _reject: &CancelReject);
    // 查询应答：默认空实现，按需覆写
    fn on_query_account_rsp(&mut self, _rsp: &QueryAccountRspOwned) {}
    fn on_query_position_rsp(&mut self, _rsp: &QueryPositionRspOwned) {}
    // ...
}
```

将来新增回调，既有用户的代码一行不改照样编译。C++ 的虚基类加纯虚函数是破坏性升级，这方面 trait 确实占便宜。

## 03 线程模型：三条线程、两根管道、一个连接槽

先回答「为什么回调不能和 IO 挤在一个线程」。设想策略在 `on_trade` 里干点慢事——落库、风控、甚至打个同步日志——网络收发就全停了：心跳发不出去，柜台把这条「装死」的连接踢下线。现象就是**回调里越忙，会话越容易假死**。

CTP 的回调同样跑在 SDK 专用线程上，这是被全行业验证了十几年的模型，直接沿用。于是三条线程，各管一段：

- **IO 线程**（fbsdk-io）：connect → 发 Logon → 读循环 → 断线检测与自动重连。回报序号跟踪器住在这里；
- **写线程**（fbsdk-io-writer）：从请求管道取请求、往 socket 落字节；空闲期负责定时心跳；
- **回调线程**（fbsdk-cb）：从事件管道取事件、分发 `TraderSpi`。spi 对象只归它碰，用户回调永远串行——策略不用在回调里加锁。

线程之间只靠三样东西连接：

- **Req 管道**（mpsc）：任意调用线程 → 写线程。`req_order_insert` 只做「分配序号、入队」两件事，微秒级返回；
- **Evt 管道**（mpsc）：IO 线程 → 回调线程。解码完的回报排队等分发；
- **连接槽** `Arc<Mutex<Option<TcpStream>>>`：读写两线程共享的「当前连接」，`None` 即断线。写失败谁发现谁摘除，读侧靠读错误与活性检测收尾——不搞精细的连接状态机，两个线程对着同一份事实各自善后。

```mermaid
flowchart LR
    C1["策略线程（任意多个）<br/>req_order_insert()"]
    Q1[["Req 管道 mpsc"]]
    W1["写线程<br/>编码 / 心跳节拍 / stale 清理"]
    SLOT[["连接槽<br/>Arc&lt;Mutex&lt;Option&lt;TcpStream&gt;&gt;&gt;&gt;"]]
    I1["IO 线程<br/>connect / Logon / 读循环"]
    I2["SeqTracker<br/>缺口跟踪"]
    Q2[["Evt 管道 mpsc"]]
    B1["回调线程<br/>分发 TraderSpi"]
    U1["策略回调实现"]

    C1 --> Q1 --> W1 --> SLOT
    I1 <--> SLOT
    I1 --> I2 --> Q2 --> B1 --> U1
```

这里要坦白一个设计取向：**没有 epoll，没有无锁队列**。同步阻塞 IO + 标准库 mpsc，先把「最简正确」做出来。交易系统的吞吐瓶颈几乎总在网络与柜台本身，绑定层朴不朴素，让基准说话（第 05 篇给数字）。Rust 的好处是：哪怕模型这么朴素，内存安全也不打折扣——并发正确性靠类型系统兜底，而不是靠.review 出来的。

## 04 会话韧性：断线重连与回报续传

SDK 与柜台之间是长连接，而长连接的宿命就是**一定会断**。设计目标一句话：断线对策略透明，回报一条不丢、一条不重。

三个机制：

**① 指数退避重连。** 1s 起步、逐次翻倍、30s 封顶。有一个容易漏掉的细节：连接**稳定超过 30 秒**才把退避重置回 1s——否则网络抖动场景里，一次闪断叠加一次闪断，退避会越涨越离谱，明明柜台恢复了，SDK 还在长睡。

**② 半开连接检测。** 拔网线式的半开连接不会触发读错误，TCP 会安静地耗到系统级超时，短则十几分钟。IO 线程用 50ms 读超时轮询，**数倍于心跳周期的宽限内一个字节都没收到**（实现取 3× 发送周期，发送周期为协商值的 2 倍）就判死重连。

**③ 回报续传。** 这是和 02 篇协议设计（§9.6/9.7）的直接对接：重连的 Logon 带上 `last_report_seq`（已连续收到的最大回报序号），柜台从其后补发；运行中发现序号缺口，主动发 `ReportSync` 请求补发，1 秒没补齐就再要一次，起点随部分补齐向前推进。

```mermaid
sequenceDiagram
    participant EX as 柜台
    participant IO as IO 线程
    participant CB as 回调线程
    IO->>EX: Logon(last_report_seq = 100)
    EX-->>IO: 回报 101、102、104（103 在途中丢失）
    IO->>IO: 104 进 holdback 缓存，检测到缺口
    IO->>EX: ReportSync(from_seq_num = 103)
    EX-->>IO: 补发 103
    IO->>IO: 103 → 104 按序回放
    IO->>CB: 事件按序入队分发
    Note over IO: 1s 未补齐 → 重发 ReportSync<br/>holdback 超 4096 条 → overflow，断开重连
```

按序这两个字值得强调：**策略拿到的回报永远严格按 seq 递增**，缺的先缓存（holdback，上限 4096 条），补齐后一次回放。holdback 超限说明柜台出了大问题，继续缓存只会堆积内存——overflow 标记置位，IO 线程直接断开重连，宁可重新续传也不无底洞地等。

最后一个必须诚实交代的取舍：**断线期间积压的请求，作废，不重发**。写线程重连后会把管道里积压的 stale 请求清空。为什么不多此一举帮调用方重发？因为没有人知道这些请求是否已经落到柜台——重发等于赌「没发出去」，赌错了就是重复下单。全自动重连配上全自动重发，听起来贴心，实际是给策略埋雷。重发的决定权交还调用方，SDK 给的配套是 `cl_ord_id`：拿它做幂等键，重发也不会变成两笔委托。

## 05 跨语言边界：C ABI 是唯一稳定边界

Rust 内核写完，接什么语言都绕不开同一个问题：**边界画在哪**。

- 不能是 C++：C++ 没有跨编译器的稳定 ABI——名字修饰、异常展开、标准库布局，各编译器各玩各的。用 C++ ABI 等于把 SDK 绑死在某个特定编译器版本上。
- 也不能「每种语言各写一套绑定直连 Rust」：Rust 自身 ABI 同样不稳定，N 种语言 × M 个 Rust 版本是维护灾难。
- 答案只剩一个：**C ABI**。它是最老牌的通用语，所有语言都有 FFI 通道；Java 的 JNI 底层就是 C ABI，Python 的 ctypes 直接加载 C 动态库，Go 则经 cgo 调用。统一走它，一份实现，多处复用。

边界上只放三样东西：

1. **不透明句柄** `fb_sdk_handle`：C 侧当黑盒存取，Rust 侧将其解释为永不复用的整数令牌，经 `Arc` 注册表定位并保活状态；
2. **回调表** `fb_sdk_spi_t`：一组 C 函数指针 + `user_data` 上下文指针原样回传——CTP 同款手法。每个指针都是 Option 语义，不关心的回调填 NULL 即可；
3. **POD 消息按值直传**：一笔委托 64 字节，一次 memcpy 过边界。不传指针、不传堆对象、边界两侧互不持有生命周期。

POD 的编码规则决定了「任何语言拿到头文件就能写对接代码」，值得逐条列出：

- `#[repr(C)]` 自然对齐，与 C 编译器行为一致；
- 价格 = `mantissa(i64) + scale(i8)` 定点对（1700.55 → 170055 × 10⁻²），时间 = UTC 纳秒 `i64`——浮点精度坑在边界外就掐死；
- 可选字段 = `has_xxx` 标志 + 值字段，不用可空指针；
- 枚举直接传 u8 wire 值——**wire 值即 ABI 值**，与 FCP 报文里的取值一字不差，跨语言零翻译成本。

以一笔委托为例，C 头文件长这样（每条结构后面都跟着静态断言）：

```c
typedef struct fb_new_order {
    uint64_t      seq_num;      /* SDK 自动分配，填 0 */
    uint64_t      cl_ord_id;    /* 调用方订单号 */
    int64_t       order_qty;
    fb_decimal_t  price;        /* mantissa × 10^scale */
    uint32_t      security_id;
    uint32_t      account_id;
    uint8_t       market;       /* 1=SSE 2=SZSE */
    uint8_t       side;         /* 1=Buy 2=Sell */
    uint8_t       ord_type;
    uint8_t       has_tif;
    uint8_t       time_in_force;
    uint8_t       _reserved[6];
} fb_new_order_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_new_order_t) == 64, "fb_new_order_t ABI");
```

配套三条契约：

**错误契约**（errno 风格）：函数返回 int32 错误码；细节描述经 `fb_sdk_last_error()` 读取——按句柄存储、线程局部缓冲，有效期只到同线程下一次调用之前（头文件注释里写明）。任何语言都消费得起这个契约。

**panic 契约**：Rust 的 panic 绝不允许越过 FFI 边界——越过去就是未定义行为。每个导出函数都包了 `catch_unwind`，panic 被截在边界内、记日志、转成 `FB_ERR_PANIC` 返回。这是 Rust 做 SDK 送给调用方的隐性承诺：库内部怎么炸都不炸到你的进程里。

**版本契约**：`fb_sdk_abi_version()` 返回独立于 crate 的 semver。真实演进史：v1 初版 → v2 增加查询应答回调 → v3 `fb_sdk_init` 增加 config 结构。调用方加载时探测一下，SDK 升级不再靠猜。

还有一道防漂移门禁。Rust 侧的 `#[repr(C)]` 结构和 C 头文件是两个世界，靠什么保证不悄悄走样？答案是**几侧各写一套布局断言、互为对拍**：C 侧 `FB_SDK_STATIC_ASSERT` 锁 sizeof/offsetof，Rust 侧 `tests/layout.rs` 用同样的断言锁 `#[repr(C)]` 结构；Python 绑定在模块 import 时做同样的断言；Go 包随附一份 `fb_sdk.h` 同步副本，cgo 构建会执行其中的 C 静态断言，`make check-header` 再逐字节对拍权威头文件。结构变化任何一侧不同步，CI 直接红。

最后给 C++ 补一块拼图：header-only 的 RAII 封装 `fb_sdk.hpp`，方法名沿用 CTP 的大写驼峰，用法一段代码说完：

```cpp
class MySpi : public fbsdk::TraderSpi { /* 实现回调 */ };

auto* api = fbsdk::FbTraderApi::Create();
MySpi spi;
api->RegisterSpi(&spi);
api->Init("127.0.0.1:9100");
api->ReqOrderInsert(order);
api->Join();
api->Release();
```

而「任何语言拿到头文件就能写对接代码」后来有了两份活的验收：**Python 绑定用纯标准库 ctypes 写成，Go 绑定用 cgo 写成**——Python 逐字段翻译 POD 与回调表，Go 则让 cgo 消费随模块发布、并与权威文件逐字节对拍的头文件副本，加载的仍是同一个 cdylib。C ABI 边界上没有为任何一门语言开小灶；手工镜像用独立布局断言，能直接包含头文件的绑定则复用权威静态断言。

## 06 结尾：契约已定，下一篇上代码

设计篇收束成四句话：

- **接口 CTP-like**——策略开发者的迁移成本趋近于零；
- **三线程隔离**——回调再慢也不拖垮会话；
- **序号续传**——断线透明，回报不丢不重；
- **C ABI 单一边界**——一个 Rust 内核，C++/Java/Python/Go（乃至任何有 FFI 的语言）都能接。

下一篇把契约落成代码：SeqTracker 与三线程的实现细节、C/JNI/Python/Go 四座桥，以及现有四层基准量出的跨语言真实成本。再往后，轮到柜台本尊登场——第 06 篇，柜台的架构设计。

---

**系列文章**

1. [FlexBin：从 FIX 到 SBE，写给极速柜台的二进制协议](https://mp.weixin.qq.com/s/oMHZQT3newFSPMIqEBxizQ)
2. [FCP：基于 FlexBin 设计极速柜台协议](https://mp.weixin.qq.com/s/ugqDePMyKjVv9QefmD3rFw)
3. [基于 Rust 实现 FCP：一笔委托的 4 纳秒解码](https://mp.weixin.qq.com/s/QAAZ7A9pLsfqeob5FguoCw)

**仓库**：【仓库地址】
