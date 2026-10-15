//! POD 结构布局断言（CI 门禁：Rust #[repr(C)] 与 C 编译器 ABI 一致性锁定）。
//!
//! 当结构变更时，此测试必须同步更新（否则 CI 拦截——防 ABI 静默漂移）。
//! C 侧头文件 `include/fb_sdk.h` 的对应静态断言与此测试互为对拍。

use fbsdk_ffi::pod::*;

/// 验证结构与字段大小/偏移——与 C 侧 `FB_SDK_STATIC_ASSERT` 一一对应。
#[test]
fn pod_layout_lock() {
    // fb_decimal_t
    assert_eq!(std::mem::size_of::<fb_decimal_t>(), 16);
    assert_eq!(std::mem::align_of::<fb_decimal_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_decimal_t, mantissa), 0);
    assert_eq!(std::mem::offset_of!(fb_decimal_t, scale), 8);

    // fb_new_order_t
    assert_eq!(std::mem::size_of::<fb_new_order_t>(), 64);
    assert_eq!(std::mem::align_of::<fb_new_order_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, seq_num), 0);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, cl_ord_id), 8);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, order_qty), 16);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, price), 24); // 16B decimal
    assert_eq!(std::mem::offset_of!(fb_new_order_t, security_id), 40);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, account_id), 44);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, market), 48);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, side), 49);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, ord_type), 50);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, has_tif), 51);
    assert_eq!(std::mem::offset_of!(fb_new_order_t, time_in_force), 52);

    // fb_confirm_t
    assert_eq!(std::mem::size_of::<fb_confirm_t>(), 64);
    assert_eq!(std::mem::align_of::<fb_confirm_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, seq_num), 0);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, transact_time), 8);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, cl_ord_id), 16);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, orig_cl_ord_id), 24);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, order_qty), 32);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, leaves_qty), 40);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, exec_type), 48);
    assert_eq!(std::mem::offset_of!(fb_confirm_t, security_id), 56);

    // fb_trade_t
    assert_eq!(std::mem::size_of::<fb_trade_t>(), 80);
    assert_eq!(std::mem::align_of::<fb_trade_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_trade_t, seq_num), 0);
    assert_eq!(std::mem::offset_of!(fb_trade_t, transact_time), 8);
    assert_eq!(std::mem::offset_of!(fb_trade_t, cl_ord_id), 16);
    assert_eq!(std::mem::offset_of!(fb_trade_t, exec_id), 24);
    assert_eq!(std::mem::offset_of!(fb_trade_t, last_qty), 32);
    assert_eq!(std::mem::offset_of!(fb_trade_t, last_px), 56); // 7×8 + 16(decimal) → offset 56
    assert_eq!(std::mem::offset_of!(fb_trade_t, security_id), 72);

    // fb_cancel_reject_t
    assert_eq!(std::mem::size_of::<fb_cancel_reject_t>(), 48);
    assert_eq!(std::mem::align_of::<fb_cancel_reject_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_cancel_reject_t, seq_num), 0);
    assert_eq!(std::mem::offset_of!(fb_cancel_reject_t, transact_time), 8);
    assert_eq!(std::mem::offset_of!(fb_cancel_reject_t, cl_ord_id), 16);
    assert_eq!(std::mem::offset_of!(fb_cancel_reject_t, orig_cl_ord_id), 24);

    // fb_cancel_t
    assert_eq!(std::mem::size_of::<fb_cancel_t>(), 40);
    assert_eq!(std::mem::align_of::<fb_cancel_t>(), 8);

    // 查询应答 POD
    assert_eq!(std::mem::size_of::<fb_account_rsp_t>(), 80);
    assert_eq!(std::mem::align_of::<fb_account_rsp_t>(), 8);
    assert_eq!(std::mem::offset_of!(fb_account_rsp_t, available), 16);

    assert_eq!(std::mem::size_of::<fb_position_rsp_t>(), 112);

    assert_eq!(std::mem::size_of::<fb_order_qry_rsp_t>(), 72);
    assert_eq!(std::mem::size_of::<fb_trade_qry_rsp_t>(), 64);

    // fb_sdk_spi_t（回调表）
    assert_eq!(std::mem::size_of::<fbsdk_ffi::fb_sdk_spi_t>(), 80); // ptr + 9×fn-ptr = 10×8
    assert_eq!(std::mem::align_of::<fbsdk_ffi::fb_sdk_spi_t>(), 8);

    // fb_sdk_config_t（会话配置）
    assert_eq!(std::mem::size_of::<fbsdk_ffi::fb_sdk_config_t>(), 32);
    assert_eq!(
        std::mem::offset_of!(fbsdk_ffi::fb_sdk_config_t, last_report_seq),
        16
    );
    assert_eq!(
        std::mem::offset_of!(fbsdk_ffi::fb_sdk_config_t, heart_bt_int),
        24
    );
}

/// 转换往返测试：FB-SDK → POD → FB-SDK 字段一致。
#[test]
fn pod_roundtrip() {
    let m = fcp_proto::business::new_order_single::NewOrderSingle {
        seq_num: 42,
        cl_ord_id: fcp_proto::types::ClOrdID::new(100000001),
        order_qty: 10000,
        price: flexbin::Decimal::new(170055, -2),
        security_id: fcp_proto::types::SecurityID::new(600519),
        account_id: fcp_proto::types::AccountID::new(0),
        market: fcp_proto::types::Market::Sse,
        side: fcp_proto::types::Side::Buy,
        ord_type: fcp_proto::types::OrdType::Limit,
        time_in_force: None,
    };
    let pod = nos_to_pod(&m);
    let back = nos_from_pod(&pod);
    assert_eq!(back, m, "委托 POD 往返字段一致");

    // 带 optional 字段
    let m2 = fcp_proto::business::new_order_single::NewOrderSingle {
        time_in_force: Some(fcp_proto::types::TimeInForce::Day),
        ..m
    };
    let pod2 = nos_to_pod(&m2);
    assert_eq!(pod2.has_tif, 1);
    let back2 = nos_from_pod(&pod2);
    assert_eq!(back2, m2);
}
