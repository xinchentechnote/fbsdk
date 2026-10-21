"""FB-SDK Python 绑定（ctypes FFI，CTP-like 风格）。

动态库查找顺序（libfbsdk_ffi）::

    1. FbTraderApi(library_path=...) 显式路径
    2. 环境变量 FB_SDK_LIBRARY
    3. 仓库内 target/release/（源码开发场景）
    4. 系统搜索路径（rpath / LD_LIBRARY_PATH 等）

公开入口：:class:`FbTraderApi`、:class:`TraderSpi`、POD 结构与枚举，
用法见包 README 或 ``examples/demo.py``。
"""

from . import enums
from .enums import (
    ABI_VERSION,
    ExecType,
    Market,
    OrdStatus,
    OrdType,
    Side,
    TimeInForce,
)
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
from .api import FbSdkError, FbTraderApi, TraderSpi

__version__ = "0.3.0"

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
    "ABI_VERSION",
    "enums",
]
