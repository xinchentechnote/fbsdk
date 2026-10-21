"""FB-SDK 常量与枚举（raw 值与 FB-SDK wire 值一致，见 fbsdk-ffi/include/fb_sdk.h）。

IntEnum 与 C 侧 u8 字段直接可比：``confirm.exec_type == ExecType.ORDER_REJECT``。
"""

from __future__ import annotations

import enum

# ---- ABI 版本 ----

#: C ABI 版本（独立 semver）；加载动态库时校验。
ABI_VERSION = 3

# ---- 错误码（fb_sdk.h）----

FB_OK = 0
FB_ERR_NULL_HANDLE = -1
FB_ERR_NOT_INITIALIZED = -2
FB_ERR_ALREADY_INIT = -3
FB_ERR_SEND_FAILED = -4
FB_ERR_PANIC = -99


@enum.unique
class Market(enum.IntEnum):
    """市场（fb_new_order_t.market 等）。"""

    SSE = 1  #: 上交所
    SZSE = 2  #: 深交所


@enum.unique
class Side(enum.IntEnum):
    """买卖方向（两市一致）。"""

    BUY = 1
    SELL = 2


@enum.unique
class OrdType(enum.IntEnum):
    """订单类型。"""

    LIMIT = 1  #: 限价
    OPPONENT_BEST = 2  #: 对手方最优
    SELF_BEST = 3  #: 本方最优
    BEST_FIVE_THEN_LIMIT = 4  #: 最优五档即时成交剩余转限价（市转限）


@enum.unique
class TimeInForce(enum.IntEnum):
    """有效期（req_order_insert 的 time_in_force；缺省 = DAY）。"""

    DAY = 0


@enum.unique
class ExecType(enum.IntEnum):
    """fb_confirm_t.exec_type：确认三合一的执行类型。"""

    ORDER_CONFIRM = 0  #: 委托确认（受理）
    CANCEL_CONFIRM = 4  #: 撤单确认
    ORDER_REJECT = 8  #: 委托拒绝（拒单原因见 rej_reason，has_rej_reason=1）


@enum.unique
class OrdStatus(enum.IntEnum):
    """订单状态。"""

    NEW = 0
    PARTIALLY_FILLED = 1
    FILLED = 2
    CANCELLED = 4
    REJECTED = 8
