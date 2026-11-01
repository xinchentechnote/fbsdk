# fbsdk — Python 绑定

FB-SDK 的 Python 绑定（ctypes FFI，纯 stdlib 零依赖），CTP-like 风格，
与 C++（`fb_sdk.hpp`）/ Java（JNI）绑定同构，共享同一 C ABI cdylib。

## 安装与构建

绑定本身无需编译；只需构建出动态库 `libfbsdk_ffi`（仓库根目录）：

```sh
cargo build --release -p fbsdk-ffi
```

动态库查找顺序：

1. `FbTraderApi(library_path=...)` 显式路径
2. 环境变量 `FB_SDK_LIBRARY`
3. 仓库内 `target/release/`（源码开发场景自动命中）
4. 系统搜索路径（rpath / `LD_LIBRARY_PATH` 等）

Python 包安装（可选，直接在 `python/` 目录下 import 亦可）：

```sh
pip install ./python
```

## 快速上手

```python
import decimal
import fbsdk
from fbsdk import FbTraderApi, TraderSpi

class MySpi(TraderSpi):
    def on_front_connected(self):
        print("connected")

    def on_order_confirm(self, confirm):
        # 三合一：exec_type 区分受理(0)/撤单确认(4)/拒绝(8)
        print(confirm.cl_ord_id, confirm.exec_type)

    def on_trade(self, trade):
        print(trade.cl_ord_id, trade.last_qty, trade.last_px.as_decimal())

api = FbTraderApi()
api.register_spi(MySpi())
api.init("127.0.0.1:9100", client_id="my-strategy",
         token="",            # 空 = 匿名
         heart_bt_int=0,      # 0 = 柜台协商
         last_report_seq=0)   # 断线恢复续传序号

cl_ord_id = api.req_order_insert(
    order_qty=100,
    price=decimal.Decimal("1700.55"),   # 或定点二元组 (170055, -2)
    security_id=600519,
    market=fbsdk.Market.SSE, side=fbsdk.Side.BUY,
)   # cl_ord_id 缺省由本实例自增分配，回报/查询按它关联

api.req_order_cancel(orig_cl_ord_id=cl_ord_id, security_id=600519,
                     market=fbsdk.Market.SSE, side=fbsdk.Side.BUY)
api.req_query_account()      # 应答经 on_query_account_rsp（is_last 结束标记）
api.req_query_position()     # on_query_position_rsp
api.req_query_order(cl_ord_id)          # on_query_order_rsp
api.req_query_trade(cl_ord_id)          # on_query_trade_rsp

api.join()      # 主动停机并等待内部线程退出（不可在回调线程上调用）
api.release()
```

完整示例见 `examples/demo.py`；也可用 `with FbTraderApi() as api:`（退出时 join + release）。

## 与 C++/Java 绑定的对应关系

| Python | C++ (`fb_sdk.hpp`) | Java (`FbTraderApi`) |
|---|---|---|
| `FbTraderApi()` / `register_spi` / `init` | `Create` / `RegisterSpi` / `Init` | `new` / `registerSpi` / `init` |
| `req_order_insert(...)` | `ReqOrderInsert(FbOrderField)` | `reqOrderInsert(...)` |
| `req_order_cancel(...)` | `ReqOrderCancel(FbCancelField)` | `reqOrderCancel(...)` |
| `req_query_account/position/order/trade` | 同名 `Req*` | 同名 `req*` |
| `join` / `release` | `Join` / `Release` | `join` / `release` |
| `TraderSpi.on_*` | `TraderSpi::On*` | `TraderSpi.on*` |

差异点：

* 价格参数接受 `decimal.Decimal`（精确转换）或 `(mantissa, scale)` 定点二元组；
  **不接受 float**（二进制误差）；超出 C ABI 的 i64 mantissa / i8 scale 范围时抛
  `OverflowError`，不会让 ctypes 静默截断。
* `cl_ord_id` 缺省由绑定层自增分配（CTP 习惯是调用方自管，显式传参即可）。
* 回调参数是 POD 结构拷贝，可安全跨回调持有；数值字段为 raw int，
  与 `Market`/`Side`/`ExecType` 等 `IntEnum` 直接可比。
* 请求失败抛 `FbSdkError`（`.code` 错误码 + `.message` 取自 `fb_sdk_last_error`），
  不再用返回码。

## 线程契约（与 CTP 一致）

* SPI 回调在 SDK 专用回调线程触发（ctypes 自动获取/释放 GIL）；
* C 句柄层会协调同一实例上的并发请求与销毁；
* **不可在回调里调用 `join()`**——C 层会拒绝该调用并记录错误；
* `release()` 会停机并销毁；非回调线程调用时等待内部线程退出，回调线程调用时把
  等待交给后台回收器；
* 回调内抛出的异常被捕获并经 `logging`（logger 名 `fbsdk`）记录，不影响 SDK。

## ABI 同步约束

`fbsdk/_ffi.py` 中的 ctypes 结构与 `fbsdk-ffi/include/fb_sdk.h` 一一对应；
`tests/test_layout.py` 的断言与 C 头文件 `FB_SDK_STATIC_ASSERT`、Rust
`fbsdk-ffi/tests/layout.rs` 三方互为对拍——**结构变更必须四处同步**，
漂移在 import/测试阶段即报错。加载时还会校验 `fb_sdk_abi_version()`。

## 测试

```sh
cargo build --release -p fbsdk-ffi   # 或设 FB_SDK_LIBRARY
cd python
python3 -m venv .venv && .venv/bin/pip install pytest
.venv/bin/python -m pytest
```

`tests/test_layout.py` 为纯 Python 布局对拍（无需动态库）；
`tests/test_binding.py` 为端到端测试，配 `tests/mock_exchange.py`
mock 柜台（移植自 Java 基准同名设施：模板帧 + 补丁 seq，模板由
`cargo run -p fbsdk-ffi --example gen_report_fixture` 生成），
覆盖连接、下单回路、断连回调、错误码映射与生命周期。

## 基准

```sh
./scripts/bench_python.sh              # 全部（内部先构建 cdylib）
./scripts/bench_python.sh req|flood    # 按名过滤（正则）
```

与 Rust / C++ / Java 基准同名三项对应（批量 128/样本、9 样本、300ms 预热、
计数桩不拆字段），差值即 ctypes 绑定层附加成本：

* `req_order_insert`：mock 只吞字节，测下行提交路径；
* `order_roundtrip`：一笔下单换来一条确认，测完整回路时延；
* `report_flood`：mock 满速推送，测接收路径持续吞吐（固定窗旁观采样）。

Python 侧实现注意（详见 `benches/bench_binding.py` 模块注释）：等待循环必须
**低频轮询让出 GIL**——高频（`sleep(0)` 级）轮询的等待者会抢走 GIL、把被测
管线拖慢一个数量级；flood 采样窗内等待者只醒十几次，对被测管线干扰可忽略。
