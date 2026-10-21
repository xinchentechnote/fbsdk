"""FB-SDK Python 绑定高层 API（CTP-like）。

用法（与 C++/Java 绑定同款生命周期）::

    import fbsdk

    class MySpi(fbsdk.TraderSpi):
        def on_front_connected(self):
            print("connected")
        def on_order_confirm(self, confirm):
            print(confirm.cl_ord_id, confirm.exec_type)

    api = fbsdk.FbTraderApi()
    api.register_spi(MySpi())
    api.init("127.0.0.1:9100", client_id="py-demo")
    api.req_order_insert(cl_ord_id=1001, order_qty=100,
                         price=fbsdk.FbDecimal(170055, -2),
                         security_id=600519, market=fbsdk.Market.SSE,
                         side=fbsdk.Side.BUY)
    api.join()
    api.release()

线程契约（与 CTP 一致）：
* SPI 回调在 SDK 专用回调线程触发（ctypes 自动获取 GIL）；
* ``req_*`` 可从任意线程调用（入队即返回）；
* **不可在回调里调用** :meth:`FbTraderApi.join`——会等回调线程自身退出而死锁；
* 回调参数是 POD 结构的**私有拷贝**，可安全跨回调持有；
* 回调内抛出的异常被捕获并记录（``logging``），不会传回 SDK。
"""

from __future__ import annotations

import decimal
import itertools
import logging
import threading
from typing import Optional, Union

from . import _ffi, enums
from ._ffi import (
    FbAccountRsp,
    FbCancel,
    FbCancelReject,
    FbConfirm,
    FbDecimal,
    FbNewOrder,
    FbOrderQryRsp,
    FbPositionRsp,
    FbTrade,
    FbTradeQryRsp,
)

__all__ = [
    "FbTraderApi",
    "TraderSpi",
    "FbSdkError",
    "FbDecimal",
    "FbNewOrder",
    "FbCancel",
    "FbConfirm",
    "FbTrade",
    "FbCancelReject",
    "FbAccountRsp",
    "FbPositionRsp",
    "FbOrderQryRsp",
    "FbTradeQryRsp",
    "Market",
    "Side",
    "OrdType",
    "TimeInForce",
    "ExecType",
    "OrdStatus",
]

Market = enums.Market
Side = enums.Side
OrdType = enums.OrdType
TimeInForce = enums.TimeInForce
ExecType = enums.ExecType
OrdStatus = enums.OrdStatus

_log = logging.getLogger("fbsdk")

#: 价格参数：定点 (mantissa, scale) 二元组，或精确的 decimal.Decimal
PriceLike = Union[FbDecimal, decimal.Decimal, "tuple[int, int]"]


class FbSdkError(RuntimeError):
    """SDK 返回非 0 错误码时抛出。"""

    def __init__(self, code: int, message: str) -> None:
        super().__init__(f"[{code}] {message}" if message else f"[{code}]")
        self.code = code
        self.message = message


def _to_fb_decimal(value: PriceLike) -> FbDecimal:
    """价格 → FbDecimal。接受 (mantissa, scale) 或 decimal.Decimal（精确转换）。"""
    if isinstance(value, FbDecimal):
        return value
    if isinstance(value, tuple):
        m, s = value
        return FbDecimal(mantissa=int(m), scale=int(s))
    if isinstance(value, decimal.Decimal):
        # as_tuple：digits + 十进制指数，精确无损（as_integer_ratio 会约分，分母
        # 不再是 10 的幂，不能用）
        if not value.is_finite():
            raise ValueError(f"price 需为有限 Decimal，得到 {value}")
        sign, digits, exp = value.as_tuple()
        mantissa = 0
        for d in digits:
            mantissa = mantissa * 10 + d
        return FbDecimal(mantissa=-mantissa if sign else mantissa, scale=exp)
    if isinstance(value, int):
        return FbDecimal(mantissa=value, scale=0)
    raise TypeError(
        f"price 需要 (mantissa, scale) 或 decimal.Decimal，得到 {type(value).__name__}"
        "（浮点有二进制误差，请勿用 float 报价）"
    )


class TraderSpi:
    """回调基类：覆写关心的回调即可，全部默认空实现。

    生命周期：``register_spi`` 后由 API 持有强引用；``release`` 之前必须有效。
    查询应答为多条流式回调，``is_last=True`` 标记本查询结束。
    """

    def on_front_connected(self) -> None:
        """TCP 连接建立（含自动重连成功）。"""

    def on_front_disconnected(self, reason: str) -> None:
        """连接断开（SDK 随后自动重连；reason 为可读描述）。"""

    def on_order_confirm(self, confirm: FbConfirm) -> None:
        """委托确认三合一：exec_type 区分受理(0)/撤单确认(4)/拒绝(8)。"""

    def on_trade(self, trade: FbTrade) -> None:
        """成交回报。"""

    def on_cancel_reject(self, reject: FbCancelReject) -> None:
        """撤单失败。"""

    def on_query_account_rsp(self, rsp: FbAccountRsp, is_last: bool) -> None:
        """资金查询应答（可能多条）。"""

    def on_query_position_rsp(self, rsp: FbPositionRsp, is_last: bool) -> None:
        """持仓查询应答（可能多条）。"""

    def on_query_order_rsp(self, rsp: FbOrderQryRsp, is_last: bool) -> None:
        """当日委托查询应答（可能多条）。"""

    def on_query_trade_rsp(self, rsp: FbTradeQryRsp, is_last: bool) -> None:
        """当日成交查询应答（可能多条）。"""


class FbTraderApi:
    """Trader API（CTP-like）。

    生命周期：``__init__`` → ``register_spi`` → ``init`` → ``req_*`` →
    ``join`` → ``release``；也支持 ``with``（退出时 join + release）。
    """

    def __init__(self, library_path: Optional[str] = None) -> None:
        self._native = _ffi.get(library_path)
        self._handle = self._native.create()
        if not self._handle:
            raise FbSdkError(enums.FB_ERR_NULL_HANDLE, "fb_sdk_create 失败")
        self._spi: Optional[TraderSpi] = None
        # 跳板与回调表须存活到 destroy 之后——SDK 线程持有的裸指针指向它们
        self._tramps: list = []
        self._spi_table: Optional[_ffi.FbSdkSpi] = None
        self._joined = False
        self._lock = threading.Lock()
        self._cl_ord_ids = itertools.count(1)

    # ---- 生命周期 ----

    def register_spi(self, spi: TraderSpi) -> None:
        """注册回调（init 之前；API 持有强引用）。"""
        if self._spi_table is not None:
            raise FbSdkError(enums.FB_ERR_ALREADY_INIT, "init 之后不可再 register_spi")
        self._spi = spi

    def init(
        self,
        addr: str,
        client_id: str,
        token: str = "",
        heart_bt_int: int = 0,
        last_report_seq: int = 0,
    ) -> None:
        """启动（连接 → 登录 → 交易循环）。立即返回，连接结果经回调通知。

        :param addr: 柜台地址 "host:port"
        :param client_id: 实例标识（必填，不可为空）
        :param token: 认证凭据（空 = 匿名，不携带）
        :param heart_bt_int: 建议心跳秒数（0 = 柜台协商值）
        :param last_report_seq: 断线恢复：上次连续收到的最大回报序号
        """
        if not self._handle:
            raise FbSdkError(enums.FB_ERR_NULL_HANDLE, "实例已 release")
        if self._spi is None:
            raise FbSdkError(enums.FB_ERR_NULL_HANDLE, "必须先 register_spi")
        if not client_id:
            raise FbSdkError(enums.FB_ERR_NULL_HANDLE, "client_id 不能为空")
        if self._spi_table is not None:
            raise FbSdkError(enums.FB_ERR_ALREADY_INIT, "已 init，禁止重复 init")

        # 跳板闭包持有 self；self 持有跳板——循环由 gc 处理。
        # 跳板一经 init 就被 SDK 线程持有，实例生命周期内绝不重建/释放
        #（重复 init 早在上面被拦下，防跳板被换掉后悬垂）。
        self._tramps = [
            _ffi._CONNECTED_FN(self._tramp_connected),
            _ffi._DISCONNECTED_FN(self._tramp_disconnected),
            _ffi._CONFIRM_FN(self._tramp_confirm),
            _ffi._TRADE_FN(self._tramp_trade),
            _ffi._CANCEL_REJECT_FN(self._tramp_cancel_reject),
            _ffi._ACCOUNT_RSP_FN(self._tramp_account_rsp),
            _ffi._POSITION_RSP_FN(self._tramp_position_rsp),
            _ffi._ORDER_RSP_FN(self._tramp_order_rsp),
            _ffi._TRADE_RSP_FN(self._tramp_trade_rsp),
        ]
        self._spi_table = _ffi.FbSdkSpi(
            user_data=None,
            on_front_connected=self._tramps[0],
            on_disconnected=self._tramps[1],
            on_order_confirm=self._tramps[2],
            on_trade=self._tramps[3],
            on_cancel_reject=self._tramps[4],
            on_query_account_rsp=self._tramps[5],
            on_query_position_rsp=self._tramps[6],
            on_query_order_rsp=self._tramps[7],
            on_query_trade_rsp=self._tramps[8],
        )
        # client_id/token 在 C 侧 init 调用期间被拷贝；bytes 本地变量保活即可
        client_id_b = client_id.encode("utf-8")
        token_b = token.encode("utf-8")
        cfg = _ffi.FbSdkConfig(
            client_id=client_id_b,
            token=token_b or None,
            last_report_seq=last_report_seq,
            heart_bt_int=heart_bt_int,
        )
        rc = self._native.init(self._handle, addr.encode("utf-8"), cfg, self._spi_table)
        if rc != enums.FB_OK:
            raise FbSdkError(rc, self._native.last_error(self._handle))

    def join(self) -> None:
        """停机并等待内部线程退出（主动关停；**不可在回调线程上调用**）。

        断线自动重连下会话不会自然结束，本方法即「结束交易循环」的手段。
        """
        if not self._handle:
            return
        self._native.join(self._handle)
        self._joined = True

    def release(self) -> None:
        """销毁实例（幂等；应先 :meth:`join`）。"""
        h, self._handle = self._handle, 0
        self._joined = False
        if h:
            self._native.destroy(h)
        # 跳板引用保留到实例回收：未 join 直接 release 时可能有在飞回调，
        # 提前清掉会让 SDK 线程踩到已释放的闭包（代价只是几个小对象晚点回收）
        self._spi = None

    def __enter__(self) -> "FbTraderApi":
        return self

    def __exit__(self, *exc) -> None:
        try:
            if not self._joined:
                self.join()
        finally:
            self.release()

    def __del__(self) -> None:
        try:
            self.release()
        except Exception:
            pass

    # ---- 交易请求（任意线程可调；入队即返回）----

    def _next_cl_ord_id(self) -> int:
        with self._lock:
            return next(self._cl_ord_ids)

    def req_order_insert(
        self,
        order_qty: int,
        price: PriceLike,
        security_id: int,
        market: int = Market.SSE,
        side: int = Side.BUY,
        ord_type: int = OrdType.LIMIT,
        account_id: int = 0,
        cl_ord_id: Optional[int] = None,
        time_in_force: Optional[int] = None,
    ) -> int:
        """报单，返回请求通道序号分配后的 cl_ord_id。

        :param order_qty: 委托数量（股）
        :param price: 价格——``(mantissa, scale)`` 或 ``decimal.Decimal``
            （如 ``Decimal("1700.55")``；float 有二进制误差，不接受）
        :param security_id: 证券代码
        :param market: :class:`Market`
        :param side: :class:`Side`
        :param ord_type: :class:`OrdType`
        :param account_id: 柜台账户映射 ID（0 = 会话主账户）
        :param cl_ord_id: 调用方订单号（None = 本实例自增分配）；回报/查询按此关联
        :param time_in_force: :class:`TimeInForce`（None = 当日有效）
        """
        order = FbNewOrder()
        order.cl_ord_id = self._next_cl_ord_id() if cl_ord_id is None else cl_ord_id
        order.order_qty = order_qty
        order.price = _to_fb_decimal(price)
        order.security_id = security_id
        order.account_id = account_id
        order.market = int(market)
        order.side = int(side)
        order.ord_type = int(ord_type)
        if time_in_force is not None:
            order.has_tif = 1
            order.time_in_force = int(time_in_force)
        self._req("req_order_insert", lambda: self._native.req_order_insert(self._handle, order))
        return order.cl_ord_id

    def req_order_cancel(
        self,
        orig_cl_ord_id: int,
        security_id: int,
        market: int,
        side: int,
        account_id: int = 0,
        cl_ord_id: Optional[int] = None,
    ) -> int:
        """撤单，返回本撤单请求的 cl_ord_id（撤单结果经 on_order_confirm/on_cancel_reject）。

        :param orig_cl_ord_id: 被撤原订单号
        """
        cancel = FbCancel()
        cancel.cl_ord_id = self._next_cl_ord_id() if cl_ord_id is None else cl_ord_id
        cancel.orig_cl_ord_id = orig_cl_ord_id
        cancel.security_id = security_id
        cancel.account_id = account_id
        cancel.market = int(market)
        cancel.side = int(side)
        self._req("req_order_cancel", lambda: self._native.req_order_cancel(self._handle, cancel))
        return cancel.cl_ord_id

    def req_query_account(self, account_id: int = 0) -> None:
        """资金查询（account_id=0 全部账户；应答经 on_query_account_rsp）。"""
        self._req("req_query_account",
                  lambda: self._native.req_query_account(self._handle, account_id))

    def req_query_position(self, account_id: int = 0, security_id: int = 0) -> None:
        """持仓查询（security_id=0 全部持仓；应答经 on_query_position_rsp）。"""
        self._req("req_query_position",
                  lambda: self._native.req_query_position(self._handle, account_id, security_id))

    def req_query_order(self, cl_ord_id: int) -> None:
        """当日委托查询（应答经 on_query_order_rsp）。"""
        self._req("req_query_order",
                  lambda: self._native.req_query_order(self._handle, cl_ord_id))

    def req_query_trade(self, cl_ord_id: int, exec_id: int = 0) -> None:
        """当日成交查询（exec_id=0 全部；应答经 on_query_trade_rsp）。"""
        self._req("req_query_trade",
                  lambda: self._native.req_query_trade(self._handle, cl_ord_id, exec_id))

    def _req(self, what: str, call) -> None:
        if not self._handle:
            raise FbSdkError(enums.FB_ERR_NULL_HANDLE, "实例已 release")
        rc = call()
        if rc != enums.FB_OK:
            raise FbSdkError(rc, self._native.last_error(self._handle))

    # ---- 错误描述 ----

    def last_error(self) -> str:
        """最近一次失败操作的描述（空串 = 无错误）。"""
        if not self._handle:
            return ""
        return self._native.last_error(self._handle)

    # ---- C 回调跳板（SDK 回调线程 → Python；异常就地吞掉并记日志）----

    def _tramp_connected(self, _ud) -> None:
        try:
            if self._spi:
                self._spi.on_front_connected()
        except Exception:
            _log.exception("on_front_connected 回调异常")

    def _tramp_disconnected(self, _ud, reason) -> None:
        try:
            if self._spi:
                self._spi.on_front_disconnected(
                    (reason or b"").decode("utf-8", "replace"))
        except Exception:
            _log.exception("on_front_disconnected 回调异常")

    def _tramp_confirm(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_order_confirm(FbConfirm.from_buffer_copy(p.contents))
        except Exception:
            _log.exception("on_order_confirm 回调异常")

    def _tramp_trade(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_trade(FbTrade.from_buffer_copy(p.contents))
        except Exception:
            _log.exception("on_trade 回调异常")

    def _tramp_cancel_reject(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_cancel_reject(FbCancelReject.from_buffer_copy(p.contents))
        except Exception:
            _log.exception("on_cancel_reject 回调异常")

    def _tramp_account_rsp(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_query_account_rsp(
                    FbAccountRsp.from_buffer_copy(p.contents), p.contents.is_last != 0)
        except Exception:
            _log.exception("on_query_account_rsp 回调异常")

    def _tramp_position_rsp(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_query_position_rsp(
                    FbPositionRsp.from_buffer_copy(p.contents), p.contents.is_last != 0)
        except Exception:
            _log.exception("on_query_position_rsp 回调异常")

    def _tramp_order_rsp(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_query_order_rsp(
                    FbOrderQryRsp.from_buffer_copy(p.contents), p.contents.is_last != 0)
        except Exception:
            _log.exception("on_query_order_rsp 回调异常")

    def _tramp_trade_rsp(self, _ud, p) -> None:
        try:
            if self._spi and p:
                self._spi.on_query_trade_rsp(
                    FbTradeQryRsp.from_buffer_copy(p.contents), p.contents.is_last != 0)
        except Exception:
            _log.exception("on_query_trade_rsp 回调异常")
