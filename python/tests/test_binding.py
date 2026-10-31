"""FbTraderApi 绑定端到端测试（需已构建 libfbsdk_ffi，配 mock 柜台）。

运行::

    cargo build --release -p fbsdk-ffi   # 或设 FB_SDK_LIBRARY 指向现成动态库
    cd python && python3 -m pytest tests/test_binding.py -v
"""

from __future__ import annotations

import decimal
import threading

import pytest

import fbsdk
import fbsdk._ffi as ffi
from fbsdk import FbDecimal, FbSdkError, FbTraderApi, TraderSpi

from mock_exchange import MockExchange  # pytest 将 tests/ 目录插入 sys.path

LIB_MISSING = None
try:
    ffi.load()
except OSError as e:  # pragma: no cover - 环境缺动态库时整体跳过
    LIB_MISSING = str(e)

pytestmark = pytest.mark.skipif(LIB_MISSING is not None,
                                reason=f"libfbsdk_ffi 不可用：{LIB_MISSING}")


class RecordingSpi(TraderSpi):
    """线程安全记录桩：记录全部回调 + 关键事件用 Event 通知。"""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.connected_evt = threading.Event()
        self.disconnected_evts: list[str] = []
        self.disconnected_evt = threading.Event()
        self.confirms: list = []
        self.first_confirm = threading.Event()
        self.trades: list = []
        self.errors: list[str] = []

    def on_front_connected(self):
        self.connected_evt.set()

    def on_front_disconnected(self, reason):
        with self.lock:
            self.disconnected_evts.append(reason)
        self.disconnected_evt.set()

    def on_order_confirm(self, confirm):
        with self.lock:
            self.confirms.append(confirm)
        self.first_confirm.set()

    def on_trade(self, trade):
        with self.lock:
            self.trades.append(trade)


def wait(evt, timeout=5.0, what="事件"):
    assert evt.wait(timeout), f"等待 {what} 超时"


@pytest.fixture
def api():
    """已连接 ECHO mock 的 API（teardown: join + release + close）。"""
    mock = MockExchange(MockExchange.ECHO_CONFIRM)
    port = mock.start()
    spi = RecordingSpi()
    a = FbTraderApi()
    a.register_spi(spi)
    a.init(f"127.0.0.1:{port}", client_id="py-test", heart_bt_int=30)
    wait(spi.connected_evt, what="连接")
    yield a, spi, mock
    a.join()
    a.release()
    mock.close()


def test_abi_version():
    assert ffi.get().abi_version() == fbsdk.ABI_VERSION


def test_query_before_init_raises():
    a = FbTraderApi()
    try:
        with pytest.raises(FbSdkError) as ei:
            a.req_query_account()
        assert ei.value.code == -2  # FB_ERR_NOT_INITIALIZED
        assert "init" in ei.value.message
        assert "init" in a.last_error()
    finally:
        a.release()


def test_init_requires_client_id_and_spi():
    a = FbTraderApi()
    try:
        with pytest.raises(FbSdkError):
            a.init("127.0.0.1:1", client_id="")
        with pytest.raises(FbSdkError):
            a.init("127.0.0.1:1", client_id="x")  # 未 register_spi
    finally:
        a.release()


def test_double_init_raises(api):
    a, _, _ = api
    with pytest.raises(FbSdkError) as ei:
        a.init("127.0.0.1:1", client_id="again")
    assert ei.value.code == -3  # FB_ERR_ALREADY_INIT


def test_register_after_init_raises(api):
    a, _, _ = api
    with pytest.raises(FbSdkError):
        a.register_spi(RecordingSpi())


def test_order_roundtrip(api):
    """下单 → ECHO mock 回模板确认 → 回调字段与 fixture 一致。"""
    a, spi, _ = api
    cl = a.req_order_insert(
        order_qty=100, price=decimal.Decimal("1700.55"),
        security_id=600519, market=fbsdk.Market.SSE, side=fbsdk.Side.BUY,
        cl_ord_id=100000001)
    assert cl == 100000001
    wait(spi.first_confirm, what="委托确认")
    c = spi.confirms[0]
    # 模板帧字段（gen_report_fixture：cl_ord_id=100000001，600519，100 股）
    assert c.cl_ord_id == 100000001
    assert c.security_id == 600519
    assert c.order_qty == 100
    assert c.leaves_qty == 100
    assert c.exec_type == fbsdk.ExecType.ORDER_CONFIRM
    assert c.market == fbsdk.Market.SSE and c.side == fbsdk.Side.BUY
    assert c.transact_time == 1_700_000_000_000_000_000


def test_requests_enqueue_ok(api):
    """查询/撤单请求入队即返回（ECHO mock 会回模板确认帧）。"""
    a, spi, _ = api
    a.req_query_account()
    a.req_query_position()
    a.req_query_order(100000001)
    a.req_query_trade(100000001)
    cl = a.req_order_cancel(orig_cl_ord_id=100000001, security_id=600519,
                            market=fbsdk.Market.SSE, side=fbsdk.Side.BUY)
    assert cl > 0  # SDK 用户侧自增分配，与 100000001 不冲突
    wait(spi.first_confirm, what="确认回报")


def test_auto_cl_ord_id_unique(api):
    a, _, _ = api
    ids = {a.req_order_insert(order_qty=100, price=(170055, -2), security_id=1)
           for _ in range(3)}
    assert len(ids) == 3


def test_disconnect_callback(api):
    """mock 关闭连接 → on_front_disconnected（SDK 随后自动重连）。"""
    a, spi, mock = api
    mock.close()
    wait(spi.disconnected_evt, what="断连回调")
    assert spi.disconnected_evts  # reason 已透传


def test_release_idempotent():
    a = FbTraderApi()
    a.release()
    a.release()  # 幂等
    with pytest.raises(FbSdkError):
        a.req_query_account()  # release 后调用报错


def test_context_manager():
    mock = MockExchange(MockExchange.DISCARD)
    port = mock.start()
    with FbTraderApi() as a:
        a.register_spi(RecordingSpi())
        a.init(f"127.0.0.1:{port}", client_id="py-ctx")
    assert a._handle == 0  # 退出即 join + release
    mock.close()


def test_price_conversion():
    from fbsdk.api import _to_fb_decimal
    d = _to_fb_decimal(decimal.Decimal("1700.55"))
    assert (d.mantissa, d.scale) == (170055, -2)
    d = _to_fb_decimal(decimal.Decimal("1E+3"))
    assert (d.mantissa, d.scale) == (1, 3)  # 1 × 10^3
    assert d.as_decimal() == decimal.Decimal("1E+3")
    d = _to_fb_decimal((7, -4))
    assert (d.mantissa, d.scale) == (7, -4)
    d = _to_fb_decimal(42)
    assert (d.mantissa, d.scale) == (42, 0)
    with pytest.raises(TypeError):
        _to_fb_decimal(1700.55)  # float 拒收（二进制误差）
    with pytest.raises(ValueError):
        _to_fb_decimal(decimal.Decimal("NaN"))
    with pytest.raises(ValueError):
        _to_fb_decimal(decimal.Decimal("Infinity"))
    for value in ((1 << 63, 0), (-(1 << 63) - 1, 0), (1, 128), (1, -129)):
        with pytest.raises(OverflowError):
            _to_fb_decimal(value)
    with pytest.raises(OverflowError):
        _to_fb_decimal(decimal.Decimal("1E+128"))
    with pytest.raises(OverflowError):
        _to_fb_decimal(decimal.Decimal("9223372036854775808"))


def test_fb_decimal_rejects_mutation_overflow():
    d = FbDecimal(1, 0)
    with pytest.raises(OverflowError):
        d.mantissa = 1 << 63
    with pytest.raises(OverflowError):
        d.scale = 128
