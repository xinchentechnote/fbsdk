"""ctypes FFI 底层：POD 结构定义、函数原型、动态库加载。

结构与 ``fbsdk-ffi/include/fb_sdk.h`` 一一对应；模块导入即执行布局断言，
与 Rust ``fbsdk-ffi/tests/layout.rs``、C 头文件 ``FB_SDK_STATIC_ASSERT``
三方互为对拍——结构漂移会在 import 阶段直接报错，而非运行期静默错读。

本模块为私有实现，公开入口见 :mod:`fbsdk.api`。
"""

from __future__ import annotations

import ctypes
import decimal
import operator
import os
import sys
from pathlib import Path
from typing import Optional

from . import enums

__all__ = [
    "FbDecimal",
    "FbSdkConfig",
    "FbNewOrder",
    "FbConfirm",
    "FbTrade",
    "FbCancelReject",
    "FbCancel",
    "FbAccountRsp",
    "FbPositionRsp",
    "FbOrderQryRsp",
    "FbTradeQryRsp",
    "FbSdkSpi",
    "NativeLib",
    "load",
]

# ---------------------------------------------------------------- POD 结构

_U8_ARR = lambda n: ctypes.c_uint8 * n  # noqa: E731


class FbDecimal(ctypes.Structure):
    """DECIMAL 的 POD 表示：值 = mantissa × 10^scale。"""

    _MANTISSA_MIN = -(1 << 63)
    _MANTISSA_MAX = (1 << 63) - 1
    _SCALE_MIN = -(1 << 7)
    _SCALE_MAX = (1 << 7) - 1

    _fields_ = [
        ("mantissa", ctypes.c_int64),
        ("scale", ctypes.c_int8),
        ("_pad", _U8_ARR(7)),
    ]

    def __init__(self, mantissa: int = 0, scale: int = 0, **kwargs) -> None:
        super().__init__(**kwargs)
        self.mantissa = mantissa
        self.scale = scale

    def __setattr__(self, name: str, value) -> None:
        if name == "mantissa":
            value = operator.index(value)
            if not self._MANTISSA_MIN <= value <= self._MANTISSA_MAX:
                raise OverflowError(f"mantissa 超出 i64 范围：{value}")
        elif name == "scale":
            value = operator.index(value)
            if not self._SCALE_MIN <= value <= self._SCALE_MAX:
                raise OverflowError(f"scale 超出 i8 范围：{value}")
        super().__setattr__(name, value)

    def as_double(self) -> float:
        """近似浮点值（展示用；精度敏感场景请用 :meth:`as_decimal`）。"""
        return float(self.mantissa) * (10.0 ** self.scale)

    def as_decimal(self) -> decimal.Decimal:
        """精确定点值（``decimal.Decimal``）。"""
        return decimal.Decimal(self.mantissa).scaleb(self.scale)


class FbSdkConfig(ctypes.Structure):
    """fb_sdk_config_t：会话配置（init 时拷贝保存）。"""

    _fields_ = [
        ("client_id", ctypes.c_char_p),  # 实例标识（UTF-8 NUL 结尾，不可为空）
        ("token", ctypes.c_char_p),  # 认证凭据（None/空串 = 匿名）
        ("last_report_seq", ctypes.c_uint64),  # 断线恢复序号
        ("heart_bt_int", ctypes.c_uint16),  # 建议心跳秒数（0 = 柜台协商）
        ("_pad", _U8_ARR(6)),
    ]


class FbNewOrder(ctypes.Structure):
    """fb_new_order_t：委托申报（seq_num 由 SDK 自动分配，填 0）。"""

    _fields_ = [
        ("seq_num", ctypes.c_uint64),
        ("cl_ord_id", ctypes.c_uint64),
        ("order_qty", ctypes.c_int64),
        ("price", FbDecimal),
        ("security_id", ctypes.c_uint32),
        ("account_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("ord_type", ctypes.c_uint8),
        ("has_tif", ctypes.c_uint8),
        ("time_in_force", ctypes.c_uint8),
        ("_reserved", _U8_ARR(6)),
    ]


class FbConfirm(ctypes.Structure):
    """fb_confirm_t：委托确认三合一（受理/撤单确认/拒绝，见 enums.ExecType）。"""

    _fields_ = [
        ("seq_num", ctypes.c_uint64),
        ("transact_time", ctypes.c_int64),  # UTC ns
        ("cl_ord_id", ctypes.c_uint64),
        ("orig_cl_ord_id", ctypes.c_uint64),  # 撤单确认时 = 被撤订单号（0=缺失）
        ("order_qty", ctypes.c_int64),
        ("leaves_qty", ctypes.c_int64),
        ("exec_type", ctypes.c_uint8),
        ("ord_status", ctypes.c_uint8),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("has_rej_reason", ctypes.c_uint8),
        ("rej_reason", ctypes.c_uint16),
        ("security_id", ctypes.c_uint32),
        ("_pad", _U8_ARR(4)),
    ]


class FbTrade(ctypes.Structure):
    """fb_trade_t：成交回报。"""

    _fields_ = [
        ("seq_num", ctypes.c_uint64),
        ("transact_time", ctypes.c_int64),  # UTC ns
        ("cl_ord_id", ctypes.c_uint64),
        ("exec_id", ctypes.c_uint64),
        ("last_qty", ctypes.c_int64),
        ("cum_qty", ctypes.c_int64),
        ("leaves_qty", ctypes.c_int64),
        ("last_px", FbDecimal),
        ("security_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("ord_status", ctypes.c_uint8),  # 1=部分成交 2=全部成交
        ("_pad", _U8_ARR(1)),
    ]


class FbCancelReject(ctypes.Structure):
    """fb_cancel_reject_t：撤单失败。"""

    _fields_ = [
        ("seq_num", ctypes.c_uint64),
        ("transact_time", ctypes.c_int64),  # UTC ns
        ("cl_ord_id", ctypes.c_uint64),  # 撤单请求编号
        ("orig_cl_ord_id", ctypes.c_uint64),  # 被撤订单号
        ("cxl_rej_reason", ctypes.c_uint16),
        ("ord_status", ctypes.c_uint8),
        ("market", ctypes.c_uint8),
        ("security_id", ctypes.c_uint32),
        ("_pad", _U8_ARR(4)),
    ]


class FbCancel(ctypes.Structure):
    """fb_cancel_t：撤单请求（seq_num 由 SDK 自动分配，填 0）。"""

    _fields_ = [
        ("seq_num", ctypes.c_uint64),
        ("cl_ord_id", ctypes.c_uint64),
        ("orig_cl_ord_id", ctypes.c_uint64),
        ("security_id", ctypes.c_uint32),
        ("account_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("_pad", _U8_ARR(6)),
    ]


class FbAccountRsp(ctypes.Structure):
    """fb_account_rsp_t：资金查询应答（is_last 标记结束）。"""

    _fields_ = [
        ("session_status", ctypes.c_uint16),
        ("account_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("is_last", ctypes.c_uint8),
        ("available", FbDecimal),
        ("frozen", FbDecimal),
        ("total_equity", FbDecimal),
        ("currency", ctypes.c_char * 16),  # NUL 结尾；空 = 缺省 CNY
    ]

    @property
    def currency_str(self) -> str:
        """币种（去 NUL 解码；空串表示缺省 CNY）。"""
        return self.currency.decode("utf-8", "replace").rstrip("\x00")


class FbPositionRsp(ctypes.Structure):
    """fb_position_rsp_t：持仓查询应答。"""

    _fields_ = [
        ("session_status", ctypes.c_uint16),
        ("account_id", ctypes.c_uint32),
        ("security_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("is_last", ctypes.c_uint8),
        ("total_qty", ctypes.c_int64),
        ("leaves_qty", ctypes.c_int64),
        ("frozen_qty", ctypes.c_int64),
        ("cost_price", FbDecimal),
        ("has_market_px", ctypes.c_uint8),
        ("market_px", FbDecimal),
        ("has_pnl", ctypes.c_uint8),
        ("pnl", FbDecimal),
        ("_pad", _U8_ARR(4)),
    ]


class FbOrderQryRsp(ctypes.Structure):
    """fb_order_qry_rsp_t：当日委托查询应答。"""

    _fields_ = [
        ("session_status", ctypes.c_uint16),
        ("cl_ord_id", ctypes.c_uint64),
        ("security_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("ord_status", ctypes.c_uint8),
        ("is_last", ctypes.c_uint8),
        ("price", FbDecimal),
        ("order_qty", ctypes.c_int64),
        ("cum_qty", ctypes.c_int64),
        ("leaves_qty", ctypes.c_int64),
        ("transact_time", ctypes.c_int64),  # UTC ns
    ]


class FbTradeQryRsp(ctypes.Structure):
    """fb_trade_qry_rsp_t：当日成交查询应答。"""

    _fields_ = [
        ("session_status", ctypes.c_uint16),
        ("cl_ord_id", ctypes.c_uint64),
        ("exec_id", ctypes.c_uint64),
        ("security_id", ctypes.c_uint32),
        ("market", ctypes.c_uint8),
        ("side", ctypes.c_uint8),
        ("ord_status", ctypes.c_uint8),
        ("is_last", ctypes.c_uint8),
        ("last_px", FbDecimal),
        ("last_qty", ctypes.c_int64),
        ("transact_time", ctypes.c_int64),  # UTC ns
    ]


# ---- 布局断言（与 fb_sdk.h 的 FB_SDK_STATIC_ASSERT 一致）----

def _assert_layout() -> None:
    d = FbDecimal
    assert ctypes.sizeof(d) == 16 and FbDecimal.scale.offset == 8
    assert ctypes.sizeof(FbSdkConfig) == 32
    assert FbSdkConfig.last_report_seq.offset == 16
    assert FbSdkConfig.heart_bt_int.offset == 24

    o = FbNewOrder
    assert ctypes.sizeof(o) == 64
    assert o.price.offset == 24 and o.security_id.offset == 40 and o.market.offset == 48

    assert ctypes.sizeof(FbConfirm) == 64
    assert ctypes.sizeof(FbTrade) == 80 and FbTrade.last_px.offset == 56
    assert ctypes.sizeof(FbCancelReject) == 48
    assert ctypes.sizeof(FbCancel) == 40

    a = FbAccountRsp
    assert ctypes.sizeof(a) == 80 and a.available.offset == 16
    assert ctypes.sizeof(FbPositionRsp) == 112
    assert ctypes.sizeof(FbOrderQryRsp) == 72
    assert ctypes.sizeof(FbTradeQryRsp) == 64


_assert_layout()


# ---------------------------------------------------------------- 回调表

_CONNECTED_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p)
_DISCONNECTED_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.c_char_p)
_CONFIRM_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbConfirm))
_TRADE_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbTrade))
_CANCEL_REJECT_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbCancelReject))
_ACCOUNT_RSP_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbAccountRsp))
_POSITION_RSP_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbPositionRsp))
_ORDER_RSP_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbOrderQryRsp))
_TRADE_RSP_FN = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(FbTradeQryRsp))


class FbSdkSpi(ctypes.Structure):
    """fb_sdk_spi_t：C 回调表（字段须与 fb_sdk.h 同序同型）。"""

    _fields_ = [
        ("user_data", ctypes.c_void_p),
        ("on_front_connected", _CONNECTED_FN),
        ("on_disconnected", _DISCONNECTED_FN),
        ("on_order_confirm", _CONFIRM_FN),
        ("on_trade", _TRADE_FN),
        ("on_cancel_reject", _CANCEL_REJECT_FN),
        ("on_query_account_rsp", _ACCOUNT_RSP_FN),
        ("on_query_position_rsp", _POSITION_RSP_FN),
        ("on_query_order_rsp", _ORDER_RSP_FN),
        ("on_query_trade_rsp", _TRADE_RSP_FN),
    ]


assert ctypes.sizeof(FbSdkSpi) == 80, "fb_sdk_spi_t ABI 漂移"


# ---------------------------------------------------------------- 库加载

_LIB_BASENAME = {
    "darwin": "libfbsdk_ffi.dylib",
    "linux": "libfbsdk_ffi.so",
    "win32": "fbsdk_ffi.dll",
}.get(sys.platform, "libfbsdk_ffi.so")


def _candidates(explicit: Optional[str]) -> list:
    """库查找顺序：显式路径 → FB_SDK_LIBRARY 环境变量 → 仓库 target/release → 系统。"""
    out = []
    if explicit:
        out.append(Path(explicit))
    env = os.environ.get("FB_SDK_LIBRARY")
    if env:
        out.append(Path(env))
    # 仓库内开发场景：python/ 与 target/ 同根
    repo_target = Path(__file__).resolve().parents[2] / "target" / "release" / _LIB_BASENAME
    out.append(repo_target)
    out.append(_LIB_BASENAME)  # ctypes 系统搜索路径（rpath / LD_LIBRARY_PATH / …）
    return out


class NativeLib:
    """已加载动态库：完成全部导出函数的 argtypes/restypes 绑定。"""

    def __init__(self, lib: ctypes.CDLL) -> None:
        self._lib = lib
        H = ctypes.c_void_p
        I = ctypes.c_int

        lib.fb_sdk_abi_version.restype = ctypes.c_uint32
        lib.fb_sdk_abi_version.argtypes = []

        lib.fb_sdk_create.restype = H
        lib.fb_sdk_create.argtypes = []

        lib.fb_sdk_destroy.restype = None
        lib.fb_sdk_destroy.argtypes = [H]

        lib.fb_sdk_init.restype = I
        lib.fb_sdk_init.argtypes = [H, ctypes.c_char_p, ctypes.POINTER(FbSdkConfig),
                                    ctypes.POINTER(FbSdkSpi)]

        lib.fb_sdk_join.restype = None
        lib.fb_sdk_join.argtypes = [H]

        lib.fb_sdk_req_order_insert.restype = I
        lib.fb_sdk_req_order_insert.argtypes = [H, ctypes.POINTER(FbNewOrder)]

        lib.fb_sdk_req_order_cancel.restype = I
        lib.fb_sdk_req_order_cancel.argtypes = [H, ctypes.POINTER(FbCancel)]

        lib.fb_sdk_req_query_account.restype = I
        lib.fb_sdk_req_query_account.argtypes = [H, ctypes.c_uint32]

        lib.fb_sdk_req_query_position.restype = I
        lib.fb_sdk_req_query_position.argtypes = [H, ctypes.c_uint32, ctypes.c_uint32]

        lib.fb_sdk_req_query_order.restype = I
        lib.fb_sdk_req_query_order.argtypes = [H, ctypes.c_uint64]

        lib.fb_sdk_req_query_trade.restype = I
        lib.fb_sdk_req_query_trade.argtypes = [H, ctypes.c_uint64, ctypes.c_uint64]

        lib.fb_sdk_last_error.restype = ctypes.c_char_p
        lib.fb_sdk_last_error.argtypes = [H]

    # ---- 薄包装（None 句柄直接透传给 C 层做校验）----

    def abi_version(self) -> int:
        return self._lib.fb_sdk_abi_version()

    def create(self) -> int:
        return self._lib.fb_sdk_create() or 0

    def destroy(self, h: int) -> None:
        self._lib.fb_sdk_destroy(h)

    def init(self, h: int, addr: bytes, cfg: FbSdkConfig, spi: FbSdkSpi) -> int:
        return self._lib.fb_sdk_init(h, addr, ctypes.byref(cfg), ctypes.byref(spi))

    def join(self, h: int) -> None:
        self._lib.fb_sdk_join(h)

    def req_order_insert(self, h: int, order: FbNewOrder) -> int:
        return self._lib.fb_sdk_req_order_insert(h, ctypes.byref(order))

    def req_order_cancel(self, h: int, cancel: FbCancel) -> int:
        return self._lib.fb_sdk_req_order_cancel(h, ctypes.byref(cancel))

    def req_query_account(self, h: int, account_id: int) -> int:
        return self._lib.fb_sdk_req_query_account(h, account_id)

    def req_query_position(self, h: int, account_id: int, security_id: int) -> int:
        return self._lib.fb_sdk_req_query_position(h, account_id, security_id)

    def req_query_order(self, h: int, cl_ord_id: int) -> int:
        return self._lib.fb_sdk_req_query_order(h, cl_ord_id)

    def req_query_trade(self, h: int, cl_ord_id: int, exec_id: int) -> int:
        return self._lib.fb_sdk_req_query_trade(h, cl_ord_id, exec_id)

    def last_error(self, h: int) -> str:
        # c_char_p restype 即时拷贝为 bytes，不受 C 侧线程局部缓冲期限制约
        return (self._lib.fb_sdk_last_error(h) or b"").decode("utf-8", "replace")


def load(explicit: Optional[str] = None) -> NativeLib:
    """加载 libfbsdk_ffi 并校验 ABI 版本；找不到/不匹配抛 :class:`OSError`。"""
    last_err: Exception = FileNotFoundError(
        f"找不到 {_LIB_BASENAME}：设 FB_SDK_LIBRARY 指向动态库路径，"
        "或先 cargo build --release -p fbsdk-ffi"
    )
    for cand in _candidates(explicit):
        try:
            lib = ctypes.CDLL(str(cand))
        except OSError as e:
            last_err = e
            continue
        native = NativeLib(lib)
        ver = native.abi_version()
        if ver != enums.ABI_VERSION:
            raise OSError(
                f"ABI 版本不匹配：动态库 {ver}，绑定要求 {enums.ABI_VERSION}"
                f"（{cand}）"
            )
        return native
    raise last_err


# 进程级单例：首次 import 后复用（库只应加载一次；测试可经 api 层传 explicit 路径）
_cached: Optional[NativeLib] = None


def get(explicit: Optional[str] = None) -> NativeLib:
    global _cached
    if _cached is None or explicit is not None:
        loaded = load(explicit)
        if explicit is None:
            _cached = loaded
        return loaded
    return _cached
