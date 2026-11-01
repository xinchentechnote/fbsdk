# 第 04 篇大纲：FB-SDK 设计：给极速柜台配一个 CTP-like 的交易接口

- 栏目头：「用 Rust 造极速柜台」第 04 篇
- 声明：自研学习项目，非生产系统建议（沿用 02/03 篇格式）
- 预计篇幅：约 6000–7000 字 + 3 张图
- 写作素材：`fbsdk-rt/src/lib.rs`（模块文档与常量）、`fbsdk-rt/src/spi.rs`、`fbsdk-ffi/src/lib.rs`（头注释与导出符号）、`fb_sdk.h`、`fb_sdk.hpp`
- 本篇只放接口签名与伪码，不放实现代码（实现全部留给第 05 篇）

## 01 开篇：柜台有了，策略怎么接进来？

- 一段话回顾前三篇：01 FlexBin（消息如何变成字节）→ 02 FCP（柜台协议，22 条消息）→ 03 Rust 实现（一笔委托 4ns 解码）。柜台侧的「语言」齐了。
- 抛出问题：总不能让每个策略都手拼 FlexBin 帧。策略开发者要的是 `reqOrderInsert()` 和一个回调接口。
- 引出设计原点：国内程序化交易的事实标准是 CTP——开发者对 `ReqXxx` / `OnRtnXxx` 有肌肉记忆，接口长得像 CTP，迁移成本就近乎为零。
- 本文回答四个「为什么」：为什么 CTP-like、为什么三线程、为什么要重连续传、为什么 C ABI 是唯一边界。
- 【图 1】总体架构图：策略（C++ / Java / Python / Go / Rust）→ 接口面（fb_sdk.hpp RAII / JNI / ctypes / cgo / Trader trait）→ C ABI（libfbsdk_ffi）→ Rust 内核 fbsdk-rt（三线程）→ FCP → 柜台。

## 02 设计原点：CTP-like，而不是再造一套 API

- Api/Spi 分离：`FbTraderApi`（请求路径用 channel/原子序号，但 Rust API 本体不承诺 `Sync`；C ABI 句柄注册表以 Arc + Mutex 协调并发请求、join 与 destroy）+ `TraderSpi`（回调，SDK 线程触发）。
- 生命周期对照表（CTP vs FB-SDK）：
  - CreateFtdcTraderApi ↔ create
  - RegisterSpi ↔ register_spi / RegisterSpi
  - Init ↔ init(addr, config)
  - Join / Release ↔ join（语义有差异，见下）
- 三个有意的「不同」——每个都是设计取舍，逐条讲清理由：
  1. **join 语义反转**：CTP 的 Join 是等待线程自然退出；FB-SDK 的 join 是主动关停。原因：自动重连开着，会话永远不会「自然结束」，必须给一个明确的关停手段。
  2. **回报三合一**：CTP 的 OnRspOrderInsert / OnErrRtnOrderInsert / OnRtnOrderStatus 等多个回调 → FB-SDK 的 `on_order_confirm` 一个回调，exec_type 区分受理 / 撤单确认 / 拒绝。原因：协议层 OrderConfirm 本来就是一条消息（02 篇的 22 条消息里就这么定的），接口忠于协议。
  3. **序号自动分配**：`seq_num` 由 SDK 分配（调用方填 0 被覆盖），调用方只管 `cl_ord_id` 作为幂等关联键。
- Rust trait 的加分项：所有回调方法带默认空实现——将来新增回调不破坏既有用户代码（对照 C++ 纯虚基类的破坏性升级）。

## 03 线程模型：三条线程、两根管道、一个连接槽

- 为什么不让 IO 和回调同线程：策略在回调里做慢事（落库、风控、打日志）就会阻塞收帧和心跳 → 会话假死。CTP 同样是专用回调线程，沿用这个经过验证的模型。
- 三线程分工：
  - **IO 线程**（fbsdk-io）：connect → 写 Logon → 读循环 → 断线检测 → 自动重连；持有回报序号跟踪器。
  - **写线程**（fbsdk-io-writer）：从请求管道取请求 → 落 socket；空闲期定时心跳。
  - **回调线程**（fbsdk-cb）：从事件管道取事件 → 分发 TraderSpi；唯一持有 spi 对象。
- 两根 mpsc 管道：Req（任意调用线程 → 写线程）、Evt（IO 线程 → 回调线程）。坦白设计取向：同步阻塞 IO + 标准库 mpsc，先要「最简正确」，性能由基准说话（第 05 篇给数字）。
- 连接槽：`Arc<Mutex<Option<TcpStream>>>`——读写两线程的唯一共享点。写失败谁发现谁摘除，读侧靠读错误/活性检测收尾，不搞复杂状态机。
- 【图 2】三线程数据流图（Req 管道、Evt 管道、连接槽、shutdown 原子标志）。

## 04 会话韧性：断线重连与回报续传

- 指数退避重连：1s 起步、30s 封顶；连接稳定超过 30s 才重置回 1s——防止抖动场景里退避越涨越离谱。
- 半开连接检测：TCP 半开不会自然报错 → 读超时轮询 + 3×心跳宽限期内无任何字节即判死重连。
- 回报续传（SDK 侧落地 02 篇协议的 §9.6/9.7）：
  - `last_report_seq` 冷启动配置 + 跨重连保持，重连 Logon 携带，柜台从其后补发；
  - SeqTracker：缺口检测、有界 holdback（4096 条）按序回放、超限 overflow 直接断开（防内存无限堆积）；
  - 发现缺口 → ReportSync 请求补发，1s 未补齐自动重发（起点随部分补齐向前推进）。
- 关键取舍（本节最重要的一段）：断线期间积压的请求**作废不重发**——写线程重连后清空 stale 请求。理由：这些请求是否已落柜台未知，盲目重发就是重复下单风险；决定权交还调用方，配合 cl_ord_id 幂等。
- 【图 3】断线重连 + 续传时序图（含缺口补发与 holdback 回放）。

## 05 跨语言边界：C ABI 是唯一稳定边界

- 为什么边界不是 C++：C++ 无跨编译器稳定 ABI（名字修饰、异常、标准库布局都不可靠）。
- 为什么各语言不单独直连 Rust：JNI 本身就是 C ABI，Python 的 ctypes 直接加载 C 动态库，Go 经 cgo 调用——统一走 C ABI，一份实现服务 C++、Java、Python 与 Go。
- 边界三件套：
  1. **句柄** `fb_sdk_handle`：C 侧不透明指针，Rust 侧解释为永不复用的整数令牌，经 Arc 注册表定位状态；
  2. **回调表** `fb_sdk_spi_t`：C 函数指针 + `user_data` 原样回传（CTP 同款手法）；函数指针用 Option 语义，不关心的回调填 NULL 即可；
  3. **POD 按值直传**：一次 memcpy 过边界，不传指针、不传堆对象、不跨边界持有。
- POD 编码四规则：#[repr(C)] 自然对齐；价格 = mantissa + scale 定点对；时间 = UTC 纳秒 i64；optional 字段 = has_xxx 标志 + 值字段；枚举传 u8 wire 值——「wire 值即 ABI 值」，任何语言零翻译成本。
- 错误处理契约：错误码 int32 + `fb_sdk_last_error`（线程局部缓冲 + 明确的有效期约定），errno 风格任何语言都能消费。
- panic 契约：所有导出函数 catch_unwind 全包裹，panic 绝不跨 FFI（跨了就是 UB），统一转 FB_ERR_PANIC。
- 版本契约：`fb_sdk_abi_version()` 独立于 crate 版本的 semver，附真实演进史 v1→v2（加查询回调）→v3（加 config）——调用方可运行时探测。
- 防漂移门禁：C 头文件 `FB_SDK_STATIC_ASSERT`、Rust 侧 `tests/layout.rs`、Python 侧 `fbsdk._ffi` import 时断言三方互为对拍；Go 构建复用随包头文件副本，并由 `make check-header` 与权威文件逐字节校验。
- C++ 侧配套：header-only RAII 封装 `fb_sdk.hpp`（fbsdk namespace、CTP 同款大写驼峰方法名、值语义结构体），展示一段用法即止。
- Python 侧作为「任何语言拿到头文件就能对接」的活验收：纯标准库 ctypes、零依赖零编译，`ctypes.Structure` / `CFUNCTYPE` 逐字段翻译头文件，加载同一个 cdylib。

## 06 结尾：契约已定，下一篇上代码

- 四句话收束设计原则：CTP-like 降迁移成本 / 三线程隔离保会话活性 / 序号续传保回报一致 / C ABI 单一边界保跨语言（C++/Java/Python/Go）。
- 预告第 05 篇：Rust 内核、JNI/Python/Go 桥的实现细节，以及现有四层基准量出的跨语言成本。
- 附前三篇链接 + 仓库地址。

## 配图清单

1. 总体架构图（分层：策略语言 / 接口面 / C ABI / Rust 内核 / FCP / 柜台）
2. 三线程数据流图（含两根管道与连接槽）
3. 断线重连 + 续传时序图
