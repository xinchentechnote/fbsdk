"""FB-SDK Python 绑定层基准：req_order_insert / order_roundtrip / report_flood。

与 Rust（fbsdk-rt/benches/pipeline.rs e2e 组）、Java（JMH BindingBench）、
C++（fbsdk-ffi/examples/cpp_bench.cpp）一一对应——同一套管线，各实现
口径一致（批量 128/样本、9 样本、300ms 预热、计数桩不拆字段），
差值即各语言绑定层的附加成本。

运行（仓库根目录）：

.. code-block:: sh

   ./scripts/bench_python.sh              # 全部基准
   ./scripts/bench_python.sh req|flood    # 按名过滤（正则）

回报模板帧 fixture 与 Java/C++ 共用同一来源（tests/mock_exchange.py 内嵌，
gen_report_fixture 生成）：mock 柜台运行时补丁 seq 字节驱动真实回报回调路径；
setup 自校验覆盖模板漂移（fcp tag 升级后须重新生成 fixture）。

Python 侧与 Java/C++ 的两点差异（都是绑定层的真实成本，如实计入）：

* 回调与等待循环同进程共享 GIL——main 侧等待必须**低频轮询**让出 GIL：
  高频（sleep(0) 级）轮询的等待者本身会抢走 GIL、反压回调线程，把被测
  管线拖慢一个数量级（实测 1.2M/s → 30k/s）。故 flood 用固定窗口旁观采样，
  回路等待用 50us 轮询（对 128 批量引入 ≤50us 有界滞后）；
* 计数桩为单写者（仅回调线程 ``+=``），GIL 下读侧无需加锁。
"""

from __future__ import annotations

import re
import sys
import time
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(_ROOT / "python"))       # fbsdk 包
sys.path.insert(0, str(_ROOT / "python" / "tests"))  # mock_exchange

import fbsdk
from fbsdk import FbTraderApi, TraderSpi
from mock_exchange import MockExchange

BATCH = 128         # 每样本批量：摊薄调度噪声（与 Java/C++ 一致）
SAMPLES = 9
WARMUP_S = 0.3      # 预热时长：socket 窗口/线程调度进稳态
WAIT_S = 10.0       # 等待回报截止时间（超时说明管线断死）
POLL_S = 5e-5       # 回路等待轮询间隔： parks 线程让出 GIL，50us 对批量引入有界滞后
FLOOD_WINDOW = 0.25  # flood 采样窗：旁观计数，窗内等待者仅醒 ~12 次

# 报单样本字段（与 C++/Java 同一笔：100 股 @1700.55，600519，SSE 买限价）；
# 价格用定点二元组——与两侧传 mantissa/scale 平价，Decimal 换算属额外策略层成本
SAMPLE_ORDER = dict(order_qty=100, price=(170055, -2), security_id=600519,
                    market=fbsdk.Market.SSE, side=fbsdk.Side.BUY,
                    ord_type=fbsdk.OrdType.LIMIT)


class CountingSpi(TraderSpi):
    """计数桩（与 Java/C++ 同口径：仅计数，字段解包成本在真实策略里才有意义）。

    额外记下首条确认供 fixture 自校验（模板漂移即基准失败退出，不静默测错数据）。
    """

    def __init__(self) -> None:
        self.connected = False
        self.confirms = 0
        self.first_confirm = None

    def on_front_connected(self) -> None:
        self.connected = True

    def on_order_confirm(self, confirm) -> None:
        if self.first_confirm is None:
            self.first_confirm = confirm
        self.confirms += 1


def wait_confirms(spi: CountingSpi, target: int) -> None:
    """等计数到位。低频轮询让出 GIL——高频轮询的等待者会反压回调线程。"""
    deadline = time.monotonic() + WAIT_S
    while spi.confirms < target:
        if time.monotonic() > deadline:
            raise SystemExit(f"bench wait timed out: {spi.confirms} < {target}")
        time.sleep(POLL_S)


def wait_connected(spi: CountingSpi) -> None:
    deadline = time.monotonic() + 5.0
    while not spi.connected:
        if time.monotonic() > deadline:
            raise SystemExit("等待连接超时")
        time.sleep(POLL_S)


class Session:
    """mock 柜台 + API 会话脚手架（与 C++ Session 对应）。"""

    def __init__(self, mode: str) -> None:
        self.mock = MockExchange(mode)
        self.spi = CountingSpi()
        self.api: FbTraderApi | None = None

    def __enter__(self) -> "Session":
        port = self.mock.start()
        self.api = FbTraderApi()
        self.api.register_spi(self.spi)
        # heart_bt_int=30：活性超时 180s，短时基准内不因空闲断连
        self.api.init(f"127.0.0.1:{port}", client_id="py-bench", heart_bt_int=30)
        wait_connected(self.spi)
        return self

    def __exit__(self, *exc) -> None:
        self.api.join()
        self.api.release()
        self.mock.close()


def bench(name: str, fn, detail: str | None = None) -> None:
    """批量计时：预热后取 SAMPLES 个样本，报告 min/中位/均值。

    ``fn(batch)`` 完成一批并**返回实际完成数**（req/roundtrip 恒为 batch；
    flood 为固定窗内收到的回报数），us/op = 样本耗时 / 完成数。
    """
    samples: list[float] = []
    warmup_end = time.monotonic() + WARMUP_S
    i = 0
    while len(samples) < SAMPLES:
        t0 = time.perf_counter()
        ops = max(fn(BATCH), 1)
        us = (time.perf_counter() - t0) / ops * 1e6
        i += 1
        if time.monotonic() >= warmup_end and i > 3:
            samples.append(us)
    samples.sort()
    mean = sum(samples) / len(samples)
    print(f"  {name:<28} min {samples[0]:8.3f}  median {samples[len(samples) // 2]:8.3f}"
          f"  mean {mean:8.3f}  us/op  ({detail or f'batch={BATCH}'}, samples={SAMPLES})",
          flush=True)


def self_check_first_confirm(s: Session) -> None:
    """fixture 自校验：首条确认必须是模板帧（模板过期在此失败，不静默测错数据）。"""
    wait_confirms(s.spi, 1)
    c = s.spi.first_confirm
    if c is None or c.cl_ord_id != 100000001 or c.security_id != 600519:
        raise SystemExit("回报模板 fixture 过期（fcp 协议变更），请重新生成："
                         "cargo run -p fbsdk-ffi --example gen_report_fixture")


def bench_req_path() -> None:
    print("bench/req_order_insert  (mock 只吞字节，ctypes 下行 → 请求通道 → 写线程)")
    with Session(MockExchange.DISCARD) as s:
        s.api.req_order_insert(cl_ord_id=1, **SAMPLE_ORDER)  # 预热快路径
        counter = iter(range(2, 2**63))

        def fn(batch: int) -> int:
            for _ in range(batch):
                s.api.req_order_insert(cl_ord_id=next(counter), **SAMPLE_ORDER)
            return batch

        bench("req_order_insert", fn)


def bench_roundtrip() -> None:
    print("bench/order_roundtrip  (提交 → 线上 → 解码 → 序号跟踪 → Python 回调)")
    with Session(MockExchange.ECHO_CONFIRM) as s:
        s.api.req_order_insert(cl_ord_id=1, **SAMPLE_ORDER)
        self_check_first_confirm(s)
        counter = iter(range(2, 2**63))

        def fn(batch: int) -> int:
            base = s.spi.confirms
            for _ in range(batch):
                s.api.req_order_insert(cl_ord_id=next(counter), **SAMPLE_ORDER)
            wait_confirms(s.spi, base + batch)
            return batch

        bench("order_roundtrip", fn)


def bench_report_flood() -> None:
    print("bench/report_flood  (mock 满速推送，纯接收路径：解码 + 序号跟踪 + Python 回调)")
    with Session(MockExchange.FLOOD) as s:
        self_check_first_confirm(s)
        wait_confirms(s.spi, 1000)  # 管线预热（与 Java/C++ 同）

        def fn(_batch: int) -> int:
            # 固定窗旁观：窗内只醒十几次读计数，等待者对被测管线的 GIL 干扰可忽略
            base = s.spi.confirms
            end = time.monotonic() + FLOOD_WINDOW
            while time.monotonic() < end:
                time.sleep(0.02)
            return s.spi.confirms - base

        bench("report_flood", fn, detail=f"window={FLOOD_WINDOW}s")


def main() -> int:
    pattern = re.compile(sys.argv[1]) if len(sys.argv) > 1 else None
    print(f"FB-SDK Python 接入基准  (ABI v{fbsdk.ABI_VERSION},"
          f" {BATCH} 批量/样本, {SAMPLES} 样本,"
          f" Python {sys.version.split()[0]})")
    for name, fn in (("req", bench_req_path),
                     ("roundtrip", bench_roundtrip),
                     ("flood", bench_report_flood)):
        if pattern is None or pattern.search(name):
            fn()
    return 0


if __name__ == "__main__":
    sys.exit(main())
