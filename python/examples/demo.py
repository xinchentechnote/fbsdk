"""FB-SDK Python 接入示例（CTP-like 用法，与 fbsdk-ffi/examples/cpp_demo.cpp 对应）。

运行（仓库根目录）：

.. code-block:: sh

   cargo build --release -p fbsdk-ffi
   python3 python/examples/demo.py 127.0.0.1:9100

运行需要柜台（或模拟柜台）监听在指定地址。
"""

from __future__ import annotations

import decimal
import signal
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))  # 仓库内直接运行

import fbsdk
from fbsdk import FbTraderApi, TraderSpi


class DemoSpi(TraderSpi):
    def on_front_connected(self):
        print("[connected]")

    def on_front_disconnected(self, reason: str):
        print(f"[disconnected] {reason}")

    def on_order_confirm(self, confirm):
        print(f"[confirm] cl_ord_id={confirm.cl_ord_id} exec_type={confirm.exec_type} "
              f"status={confirm.ord_status}")

    def on_trade(self, trade):
        print(f"[trade] cl_ord_id={trade.cl_ord_id} qty={trade.last_qty} "
              f"px={trade.last_px.as_decimal()}")

    def on_cancel_reject(self, reject):
        print(f"[cancel-reject] reason={reject.cxl_rej_reason}")

    def on_query_position_rsp(self, rsp, is_last: bool):
        print(f"[position] sec={rsp.security_id} qty={rsp.total_qty} is_last={is_last}")


def main() -> int:
    addr = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1:9100"

    api = FbTraderApi()
    print(f"ABI version: {fbsdk.ABI_VERSION}")
    api.register_spi(DemoSpi())
    api.init(addr, client_id="py-demo")  # token= 柜台启用认证时填写

    # 报单（CTP 风格：Req 调用；seq_num 由 SDK 自动分配）
    api.req_order_insert(
        order_qty=100,
        price=decimal.Decimal("1700.55"),  # 或 (170055, -2)
        security_id=600519,
        market=fbsdk.Market.SSE,
        side=fbsdk.Side.BUY,
        cl_ord_id=100000001,
    )

    # Ctrl+C 优雅停机（不可在回调线程上 join，此处停在主线程）
    stop = threading.Event()
    signal.signal(signal.SIGINT, lambda *_: stop.set())
    print("运行中，Ctrl+C 退出")
    stop.wait()

    api.join()
    api.release()
    return 0


if __name__ == "__main__":
    sys.exit(main())
