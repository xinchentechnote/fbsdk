# 第 05 篇大纲：FB-SDK 实现：Rust 实现核心，FFI 打通 C++/Java

- 栏目头：「用 Rust 造极速柜台」第 05 篇
- 声明：自研学习项目（沿用系列格式）
- 预计篇幅：约 7000–8000 字 + 代码段若干 + 2 图 1 表
- 写作素材：`fbsdk-rt/src/lib.rs`、`fbsdk-ffi/src/{lib,pod,jni}.rs`、`fbsdk-ffi/tests/layout.rs`、`java/src/main/java/com/fbsdk/*`、`fbsdk-rt/benches/pipeline.rs`、`cpp_bench.cpp`、`BindingBench.java`、`MockExchange.java`、`gen_report_fixture.rs`
- 开头互链：第 04 篇（设计）

## 01 开篇：从契约到代码

- 回顾 04 篇钉死的三份契约：接口（CTP-like Api/Spi）、线程（三线程双管道）、ABI（句柄 + 回调表 + POD）。
- 本篇动线：内核 → C 桥 → JNI 桥 → 防漂移 → 三层基准。
- 【图 1】一笔委托的全链路序列图：Java `reqOrderInsert` → JNI native → 请求管道 → 写线程 → socket → mock 柜台 → IO 线程解码 → SeqTracker → 事件管道 → 回调线程 attach JVM → `onOrderConfirm`。全篇按这张图走。

## 02 fbsdk-rt：把三线程写成「最简正确结构」

- 结构即架构：`FbTraderApi` 的字段就是架构图——`req_tx` / `shutdown` / 三个 JoinHandle / `seq` / `spi`。init 前是 None，join 后归 None，因此同一实例可以重新 register + init。
- 三个线程怎么 spawn：`std::thread::Builder` 显式命名（fbsdk-io / fbsdk-io-writer / fbsdk-cb）——出问题时线程名一眼定位。
- SeqTracker 实现拆解（本篇第一个干货）：
  - `BTreeMap<u64, Evt>` 做有界 holdback；`feed()` 三分支：重复（≤last_applied）丢弃 / 真缺口缓存并返回待补序号 / 连续段按序回放；
  - overflow 只置位不清除，由 IO 线程检查后断开——状态与动作分离；
  - 贴工程里现成的 3 个单测断言（乱序回放、重复丢弃、溢出标记），用测试讲行为。
- 写线程细节：`recv_timeout(100ms)` 一石三鸟——取请求、空闲心跳节拍、感知 shutdown；stale 标记 + drain 清空过期请求；「发单频繁时由 Ok 分支刷新心跳计时，不额外发送」这类小抠门。
- `sleep_shutdown_aware`：50ms 步进的可中断退避——shutdown 置位立刻醒，不等满 30s。
- 生命周期安全两则：
  - `Drop` 只置位不 join：API 可能在回调线程上被 drop，join 自己 = 死锁；
  - `join()` 的契约「不可在回调线程调用」是如何用文档 + 结构自保的。
- 查询应答为什么是 `XxxRspOwned`（跨线程移交、字符串自持有）而业务回报直接传协议结构借用。

## 03 fbsdk-ffi：C ABI 层的正反两座桥

- 句柄管理：`SdkInner { api, spi_c, last_error }` 与 `Box::into_raw` / `from_raw` 的互转；`fb_sdk_create` / `fb_sdk_destroy` 的对称。
- 正向桥（请求路径）：POD → fcp 结构体的转换函数（`nos_from_pod` 等，基准 2–9ns），`with_api` 统一入口做句柄校验 + 错误码映射，六个导出函数全部长一个样——模式统一本身就是设计。
- 反向桥（回调路径）：`SpiBridge` 实现 Rust trait `TraderSpi`，每个回调 = POD 转换 + C 函数指针调用；回调表里的 Option 为 None 时静默跳过——「回调可选用」在两层（C ABI / trait 默认实现）都成立。
- `catch_unwind` 包装模式：每个导出函数一层；哪里需要 `AssertUnwindSafe`、为什么。
- `fb_sdk_last_error` 的线程局部缓冲实现，以及「有效期只到同线程下一次调用」这条契约怎么写进头文件注释。

## 04 JNI 桥：同一个 cdylib 里的 Java 门

- 构建形态（本篇核心卖点）：`feature = "jni"` 把 `Java_com_fbsdk_FbTraderApi_nativeXxx` 符号并入**同一个 cdylib**——一个 `libfbsdk_ffi.so` 同时服务 C++ 和 Java，Java 侧一行 `System.loadLibrary("fbsdk_ffi")`。
- `nativeInit` 三件事：
  1. 捕获 `JavaVM` 存进 `OnceLock`（全局唯一）；
  2. `new_global_ref` 持住 SPI 对象——回调线程没有 Java 本地引用，必须全局引用；
  3. 一次解析并缓存全部 9 个 `JMethodID`。
- 缓存 JMethodID 的双重收益：签名校验前置（`TraderSpi.java` 与 JNI 签名漂移，init 即刻失败，而不是等到第一条回报才在深夜炸掉）+ 免去每条回报的 GetMethodID 字符串查找。
- 回调线程与 JVM 的性能细节（本篇第二个干货）：`with_env` 的演进过程——scoped attach 每条回报一对待久 Attach/Detach（µs 级）直接成为回调吞吐瓶颈 → 改为首次 `attach_current_thread_as_daemon` 永久附加（daemon 不阻塞 JVM 退出）→ 之后 `attach_current_thread` 对已附加线程走 TLS 快路径。
- 回调用扁平原始类型签名（`(JJJJJJJIIIIIIZ)V`）而不是 POJO：JNI 侧免字段 set 样板，Java 侧 `TraderSpi` 收扁平参数、要对象自己包——两边都省，代价只是可读性，用文档补。
- 句柄在 Java 侧是 `long`：native 层自管生命周期，`nativeCreate` / `nativeDestroy` 对称。

## 05 防漂移：让 ABI 漂移活不过 CI

- `tests/layout.rs` 与 `fb_sdk.h` 静态断言逐字段对拍（贴同一结构两侧断言的对照代码）。
- 规则一句话：结构变更必须两侧同步，否则 CI 红——不指望人记，指望门禁。
- 基准数据也防漂移：`gen_report_fixture` 生成模板帧 + seq 偏移；Java/C++ 基准 setup 做投喂自校验，模板过期基准直接失败退出——**不会静默测错数据**（fcp tag 升级后重新生成即可）。

## 06 三层基准：量出跨语言桥的真实成本

- 方法论：同一套管线三个基准——`req_order_insert`（纯下行）/ `order_roundtrip`（下单回路）/ `report_flood`（纯上行）——在 Rust(criterion) / C ABI / JNI(JMH) 各测一遍，**差值即绑定层附加成本**。
- mock 柜台三模式：Discard（只吞字节）/ EchoConfirm（回路）/ Flood（满速推送）；每侧 setup 均做自校验后才开始计时。
- 数字表（Apple Silicon 本机、回环 socket；C++/Java 两列实跑后填入）：
  - Rust 层：decode ≈50ns / encode ≈9ns / POD 转换 2–9ns / e2e order_roundtrip ≈366µs（含回环 TCP 与三线程切换）/ report_flood ≈29µs/批
  - C++ 层：待 `./scripts/bench_cpp.sh` 实测填入
  - Java 层：待 `./scripts/bench_java.sh` 实测填入
- 归因框架写清楚：Java − C++ = JNI 边界成本；C++ − Rust = C ABI 成本；预判结论——桥的成本相对网络回环是小头，语言边界不背性能锅。
- 【图 2 / 表 1】三层 × 三基准数字对比表（+ 可选柱状图）。

## 07 结尾：一张表收束 SDK 篇章

- 全系列协议（01–03）+ SDK（04–05）五篇的脉络一句话各自收束。
- 预告下一篇：柜台的架构设计（06 篇）。
- 前作五连链接 + 仓库地址。

## 配图清单

1. 一笔委托全链路序列图（Java → JNI → 管道 → 线程 → socket → 解码 → 回调）
2. 三层基准数字对比表（表或柱状图）

## 待办（写正文前）

- [x] 实跑 `./scripts/bench_cpp.sh` 与 `./scripts/bench_java.sh`，填入第 06 节数字表
- [x] 确认第 07 节「下一篇预告」：柜台的架构设计
