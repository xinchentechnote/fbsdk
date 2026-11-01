# 第 05 篇大纲：FB-SDK 实现：Rust 实现核心，FFI 打通 C++/Java/Python/Go

- 栏目头：「用 Rust 造极速柜台」第 05 篇
- 声明：自研学习项目（沿用系列格式）
- 预计篇幅：约 8000–9000 字 + 代码段若干 + 2 图 1 表
- 写作素材：`fbsdk-rt/src/lib.rs`、`fbsdk-ffi/src/{lib,pod,jni}.rs`、`fbsdk-ffi/tests/layout.rs`、`java/src/main/java/com/fbsdk/*`、`python/fbsdk/{_ffi,api}.py`、`go/fbsdk/*`、`go/mockexchange/*`、各语言测试与现有四层基准
- 开头互链：第 04 篇（设计）

## 01 开篇：从契约到代码

- 回顾 04 篇钉死的三份契约：接口（CTP-like Api/Spi）、线程（三线程双管道）、ABI（句柄 + 回调表 + POD）。
- 本篇动线：内核 → C 桥 → JNI 桥 → Python 桥 → Go 桥 → 防漂移 → 四层基准（Go 尚无同口径数据）。
- 【图 1】一笔委托的全链路序列图：Java `reqOrderInsert` → JNI native → 请求管道 → 写线程 → socket → mock 柜台 → IO 线程解码 → SeqTracker → 事件管道 → 回调线程 attach JVM → `onOrderConfirm`。全篇按这张图走。

## 02 fbsdk-rt：把三线程写成「最简正确结构」

- 结构即架构：`FbTraderApi` 的字段就是架构图——`started` / `req_tx` / `shutdown` / 三个 JoinHandle / `seq` / `spi`。实例一次性，join 后重新建会话必须创建新实例。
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

- 句柄管理：C 侧仍拿 `void*`，内部实际是永不复用的整数令牌；全局注册表映射到 `Arc<SdkState>`，`Mutex + Condvar` 协调请求、join、destroy，消除裸指针别名与并发 UAF。
- 正向桥（请求路径）：POD → fcp 结构体的转换函数（`nos_from_pod` 等，基准 2–9ns），`with_api` 统一入口做句柄校验 + 错误码映射，六个导出函数全部长一个样——模式统一本身就是设计。
- 反向桥（回调路径）：`SpiBridge` 实现 Rust trait `TraderSpi`，每个回调 = POD 转换 + C 函数指针调用；回调表里的 Option 为 None 时静默跳过——「回调可选用」在两层（C ABI / trait 默认实现）都成立。
- `catch_unwind` 包装模式：每个导出函数一层；哪里需要 `AssertUnwindSafe`、为什么。
- `fb_sdk_last_error` 的线程局部缓冲实现，以及「有效期只到同线程下一次调用」这条契约怎么写进头文件注释。
- destroy 停机等待；回调线程内 destroy 交给 reaper，避免 join 自身。实例一次性，join 后二次 init 明确拒绝。

## 04 JNI 桥：同一个 cdylib 里的 Java 门

- 构建形态（本篇核心卖点）：`feature = "jni"` 把 `Java_com_fbsdk_FbTraderApi_nativeXxx` 符号并入**同一个 cdylib**——一个 `libfbsdk_ffi.so` 同时服务 C++ 和 Java，Java 侧一行 `System.loadLibrary("fbsdk_ffi")`。
- `nativeInit` 三件事：
  1. 捕获 `JavaVM` 存进 `OnceLock`（全局唯一）；
  2. `new_global_ref` 持住 SPI 对象——回调线程没有 Java 本地引用，必须全局引用；
  3. 一次解析并缓存全部 9 个 `JMethodID`。
- 缓存 JMethodID 的双重收益：签名校验前置（`TraderSpi.java` 与 JNI 签名漂移，init 即刻失败，而不是等到第一条回报才在深夜炸掉）+ 免去每条回报的 GetMethodID 字符串查找。
- 回调线程与 JVM 的性能细节（本篇第二个干货）：`with_env` 的演进过程——scoped attach 每条回报一对待久 Attach/Detach（µs 级）直接成为回调吞吐瓶颈 → 改为首次 `attach_current_thread_as_daemon` 永久附加（daemon 不阻塞 JVM 退出）→ 之后 `attach_current_thread` 对已附加线程走 TLS 快路径。
- 回调用扁平原始类型签名（`(JJJJJJJIIIIIIZ)V`）而不是 POJO：JNI 侧免字段 set 样板，Java 侧 `TraderSpi` 收扁平参数、要对象自己包——两边都省，代价只是可读性，用文档补。
- Java 回调异常：统一 `exception_check` → describe/log → `exception_clear`，不把 pending exception 带进下一次回调。
- 句柄在 Java 侧是 `volatile long`：native 层自管生命周期，`nativeCreate` / `nativeDestroy` 对称；包装对象仍不应在成员方法执行中被外部丢弃。

## 05 Python 桥：纯标准库 ctypes，边界设计的验收

- 定位：C ABI「任何语言拿到头文件就能写对接代码」的验收——纯 stdlib ctypes，零第三方依赖、零编译，`ctypes.Structure` 逐字段镜像 `fb_sdk.h`，`CFUNCTYPE` 镜像回调表。
- 正向桥：结构体填字段 + `byref`；errno 错误码翻译成 `FbSdkError` 异常（`.code` + `.message`）。
- 三处有意思的点：
  1. 价格 `Decimal` 精确换算用 `as_tuple()`——`as_integer_ratio` 会约分（1700.55 → 34011/20）导致错价；构造和字段赋值同时校验 i64 mantissa / i8 scale，拒绝 ctypes 静默截断。
  2. 回调跳板与 GC 悬垂（本篇第三个干货）：`CFUNCTYPE` 跳板一经 init 被 SDK 线程持有，实例生命周期内绝不重建；重复 init 重建跳板 → 旧跳板被 GC → Rust 侧 `SpiBridge` 裸指针悬垂 → 段错误。带 GC 语言的 FFI 生命周期纪律。
  3. 回调参数给 `from_buffer_copy` 拷贝不给视图（Rust 回调线程栈帧回调返回即作废）——与 Java 扁平传参的反面答案，Python 反正要付 GIL 大头。
- 防漂移第三只眼：`fbsdk._ffi` 模块 import 时执行 sizeof/offsetof 断言。

## 06 Go 桥：cgo 回调与跨语言生命周期

- `sync.Map` 槽位表 + `C.malloc` id 解决 C 长期持有 Go 指针限制；`Close` 调用原生 destroy（内含停机等待）后再释放槽位，回调线程路径由 reaper 收尾。
- Go `TraderApi` 操作锁 + Rust 句柄注册表双层协调，`Close` 与请求/另一次 Close 并发不会 UAF 或 double free。
- Go 回调跳板统一 `recover` 用户 Spi panic 并记录日志。
- `make test` 覆盖 `-race`、mock 回环与黄金帧；CI 监听 `go/**` 并执行该命令。

## 07 防漂移：让 ABI 漂移活不过 CI

- Rust `tests/layout.rs`、C `fb_sdk.h` 静态断言、Python `tests/test_layout.py` 三份断言逐字段对拍；Go cgo 包含随包头文件副本，构建时复用 C 静态断言，并由 `check-header` 对拍权威文件。
- 规则一句话：结构变更必须同步，否则 CI 红——不指望人记，指望门禁。
- Go 与 Python 都做 ABI 精确版本匹配；未来不兼容 ABI 不会被误接受。黄金帧只锁 wire，不替代内存布局门禁。
- 基准数据也防漂移：`gen_report_fixture` 生成模板帧 + seq 偏移；Java/C++/Python 基准 setup 做投喂自校验，模板过期基准直接失败退出——**不会静默测错数据**（fcp tag 升级后重新生成即可；Python 侧额外核对首条确认 cl_ord_id）。

## 08 四层基准：量出跨语言桥的真实成本

- 方法论：同一套管线三个基准——`req_order_insert`（纯下行）/ `order_roundtrip`（下单回路）/ `report_flood`（纯上行）——在 Rust(criterion) / C ABI / JNI(JMH) / ctypes 各测一遍；差值近似反映绑定层附加成本。Go 尚未纳入，不能用功能测试替代性能数据。
- mock 柜台三模式：Discard（只吞字节）/ EchoConfirm（回路）/ Flood（满速推送）；每侧 setup 均做自校验后才开始计时。
- 数字表（Apple M4 Pro、回环 socket）：
  - Rust 层：decode ≈49ns / encode ≈9ns / POD 转换 2–9ns / e2e order_roundtrip ≈2.9µs / report_flood ≈0.23µs
  - C++ 层：req 0.020µs / roundtrip 2.7µs / flood 0.22µs
  - Java 层：req 0.116µs / roundtrip 3.1µs / flood 0.24µs
  - Python 层：req ≈2.8µs / roundtrip ≈8.7µs / flood 空闲 ≈1µs（≈124 万条/秒），后台高负载劣化到 ≈10µs
- 归因框架写清楚：Java − C++ = JNI 边界成本；C++ − Rust = C ABI 成本；Python 的微秒级来自 GIL 进出 + Python 调用，不是边界——回调是单线程串行段，对调度噪声极其敏感；三线程模型把它圈在回调侧，心跳/重连不受影响。
- 测量学教训（Python 特有，结论 ④）：等待循环 `sleep(0)` 高频轮询会抢 GIL、把 flood 压掉一个数量级（124 万 → 3 万条/秒）；修正为 50µs 低频轮询（回路）+ 固定窗旁观采样（flood）。「等待必须让路，测量不得上路」。
- 【图 2 / 表 1】四层 × 三基准数字对比表（+ 可选柱状图）。

## 09 结尾：一张表收束 SDK 篇章

- 全系列协议（01–03）+ SDK（04–05）五篇的脉络一句话各自收束；明确 Go 已完成并发生命周期、ABI 门禁与功能测试，仅同口径基准仍待补。
- 预告下一篇：柜台的架构设计（06 篇）。
- 前作五连链接 + 仓库地址。

## 配图清单

1. 一笔委托全链路序列图（Java → JNI → 管道 → 线程 → socket → 解码 → 回调）
2. 四层基准数字对比表（表或柱状图）

## 待办（写正文前）

- [x] 实跑 `./scripts/bench_cpp.sh` 与 `./scripts/bench_java.sh`，填入第 07 节数字表
- [x] 实跑 `./scripts/bench_python.sh`，填入 Python 列（flood 取空闲时段数字，并注明负载敏感）
- [x] 确认第 08 节「下一篇预告」：柜台的架构设计
