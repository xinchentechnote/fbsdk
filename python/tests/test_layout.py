"""布局对拍：ctypes POD 结构 vs ``fbsdk-ffi/include/fb_sdk.h`` 静态断言。

纯 Python 检查（无需动态库）。``fbsdk._ffi`` 在 import 时也做同样断言，
此处以测试形式显式呈现每项偏移/大小，漂移时报错可直达具体字段。
"""

import ctypes

import fbsdk._ffi as ffi


def test_decimal():
    d = ffi.FbDecimal
    assert ctypes.sizeof(d) == 16
    assert d.mantissa.offset == 0
    assert d.scale.offset == 8


def test_config():
    c = ffi.FbSdkConfig
    assert ctypes.sizeof(c) == 32
    assert c.client_id.offset == 0
    assert c.token.offset == 8
    assert c.last_report_seq.offset == 16
    assert c.heart_bt_int.offset == 24


def test_new_order():
    o = ffi.FbNewOrder
    assert ctypes.sizeof(o) == 64
    assert o.price.offset == 24
    assert o.security_id.offset == 40
    assert o.market.offset == 48


def test_confirm():
    assert ctypes.sizeof(ffi.FbConfirm) == 64


def test_trade():
    t = ffi.FbTrade
    assert ctypes.sizeof(t) == 80
    assert t.last_px.offset == 56


def test_cancel_reject():
    assert ctypes.sizeof(ffi.FbCancelReject) == 48


def test_cancel():
    assert ctypes.sizeof(ffi.FbCancel) == 40


def test_query_rsps():
    a = ffi.FbAccountRsp
    assert ctypes.sizeof(a) == 80
    assert a.available.offset == 16
    assert ctypes.sizeof(ffi.FbPositionRsp) == 112
    assert ctypes.sizeof(ffi.FbOrderQryRsp) == 72
    assert ctypes.sizeof(ffi.FbTradeQryRsp) == 64


def test_spi_table():
    assert ctypes.sizeof(ffi.FbSdkSpi) == 80
    # user_data + 9 个函数指针，字段顺序与 fb_sdk.h 一致
    names = [name for name, _ in ffi.FbSdkSpi._fields_]
    assert names == [
        "user_data",
        "on_front_connected",
        "on_disconnected",
        "on_order_confirm",
        "on_trade",
        "on_cancel_reject",
        "on_query_account_rsp",
        "on_query_position_rsp",
        "on_query_order_rsp",
        "on_query_trade_rsp",
    ]
