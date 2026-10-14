//! `#[repr(C)]` POD 消息结构——跨 FFI 按值直传（一次 memcpy 过边界）。
//!
//! 布局规则：
//! * 自然对齐（`#[repr(C)]`），与 C 编译器一致
//! * 价格/时间戳拆为 `mantissa + scale` / 原始纳秒 i64（不跨 FFI 传 Rust enum）
//! * optional 字段：`has_xxx: u8` + 值字段（0=缺失，1=在场）
//! * 枚举用 u8 原始值（与 FB-SDK wire 值一致）
//!
//! **CI 布局断言**在 `tests/layout.rs` 中锁定偏移与大小。

#![allow(non_camel_case_types, non_snake_case, dead_code)]

/// DECIMAL 的 POD 表示。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_decimal_t {
    /// 尾数
    pub mantissa: i64,
    /// 指数（10^scale）
    pub scale: i8,
    /// 填充对齐
    pub _pad: [u8; 7],
}

/// NewOrderSingle 委托申报。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_new_order_t {
    /// 请求通道序号（SDK 自动分配，调用方填 0）
    pub seq_num: u64,
    /// SDK 订单号
    pub cl_ord_id: u64,
    /// 委托数量（股）
    pub order_qty: i64,
    /// 委托价格
    pub price: fb_decimal_t,
    /// 证券代码
    pub security_id: u32,
    /// 柜台账户映射 ID（0=主账户）
    pub account_id: u32,
    /// 市场：1=上交所 2=深交所
    pub market: u8,
    /// 方向：1=买 2=卖
    pub side: u8,
    /// 订单类型
    pub ord_type: u8,
    /// TIF 在场标志（0=缺失→当日有效）
    pub has_tif: u8,
    /// TIF 值
    pub time_in_force: u8,
    /// 预留
    pub _reserved: [u8; 6],
}

/// OrderConfirm 确认（三合一）。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_confirm_t {
    /// 回报通道序号
    pub seq_num: u64,
    /// 交易所回报时间（纳秒）
    pub transact_time: i64,
    /// 订单号
    pub cl_ord_id: u64,
    /// 撤单确认时=被撤订单号（0=缺失）
    pub orig_cl_ord_id: u64,
    /// 委托数量回显
    pub order_qty: i64,
    /// 剩余数量
    pub leaves_qty: i64,
    /// 执行类型：0=委托确认 4=撤单确认 8=委托拒绝
    pub exec_type: u8,
    /// 订单状态
    pub ord_status: u8,
    /// 市场
    pub market: u8,
    /// 方向
    pub side: u8,
    /// 拒绝码在场标志
    pub has_rej_reason: u8,
    /// 拒绝码
    pub rej_reason: u16,
    /// 证券代码
    pub security_id: u32,
    /// 填充
    pub _pad: [u8; 4],
}

/// Trade 成交回报。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_trade_t {
    /// 回报通道序号
    pub seq_num: u64,
    /// 交易所回报时间（纳秒）
    pub transact_time: i64,
    /// 订单号
    pub cl_ord_id: u64,
    /// 柜台成交编号
    pub exec_id: u64,
    /// 本次成交数量
    pub last_qty: i64,
    /// 累计成交数量
    pub cum_qty: i64,
    /// 剩余数量
    pub leaves_qty: i64,
    /// 本次成交价
    pub last_px: fb_decimal_t,
    /// 证券代码
    pub security_id: u32,
    /// 市场
    pub market: u8,
    /// 方向
    pub side: u8,
    /// 订单状态（1=部分成交 2=全部成交）
    pub ord_status: u8,
    /// 填充
    pub _pad: [u8; 1],
}

/// CancelReject 撤单失败。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_cancel_reject_t {
    /// 回报通道序号
    pub seq_num: u64,
    /// 交易所回报时间（纳秒）
    pub transact_time: i64,
    /// 撤单请求编号
    pub cl_ord_id: u64,
    /// 被撤订单号
    pub orig_cl_ord_id: u64,
    /// 撤单拒绝码
    pub cxl_rej_reason: u16,
    /// 原订单当前状态
    pub ord_status: u8,
    /// 市场
    pub market: u8,
    /// 证券代码
    pub security_id: u32,
    /// 填充
    pub _pad: [u8; 4],
}

/// OrderCancel 撤单请求。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_cancel_t {
    /// 请求通道序号（SDK 自动分配，调用方填 0）
    pub seq_num: u64,
    /// 本撤单请求编号
    pub cl_ord_id: u64,
    /// 被撤原订单号
    pub orig_cl_ord_id: u64,
    /// 证券代码
    pub security_id: u32,
    /// 账户
    pub account_id: u32,
    /// 市场
    pub market: u8,
    /// 原订单方向
    pub side: u8,
    /// 填充
    pub _pad: [u8; 6],
}

// ---------------------------------------------------------------- 转换（FB-SDK ↔ POD）

use fcp_proto::business::cancel_reject::CancelReject;
use fcp_proto::business::new_order_single::NewOrderSingle;
use fcp_proto::business::order_cancel::OrderCancel;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::business::trade::Trade;
use fcp_proto::types::*;

/// FB-SDK 委托 → POD。
pub fn nos_to_pod(m: &NewOrderSingle) -> fb_new_order_t {
    fb_new_order_t {
        seq_num: m.seq_num,
        cl_ord_id: m.cl_ord_id.get(),
        order_qty: m.order_qty,
        price: fb_decimal_t {
            mantissa: m.price.mantissa,
            scale: m.price.scale,
            _pad: [0; 7],
        },
        security_id: m.security_id.get(),
        account_id: m.account_id.get(),
        market: m.market.raw(),
        side: m.side.raw(),
        ord_type: m.ord_type.raw(),
        has_tif: u8::from(m.time_in_force.is_some()),
        time_in_force: m.time_in_force.map_or(0, |v| v.raw()),
        _reserved: [0; 6],
    }
}

/// POD 委托 → FB-SDK。
pub fn nos_from_pod(p: &fb_new_order_t) -> NewOrderSingle {
    NewOrderSingle {
        seq_num: p.seq_num,
        cl_ord_id: ClOrdID::new(p.cl_ord_id),
        order_qty: p.order_qty,
        price: flexbin::Decimal::new(p.price.mantissa, p.price.scale),
        security_id: SecurityID::new(p.security_id),
        account_id: AccountID::new(p.account_id),
        market: Market::from_raw(p.market),
        side: Side::from_raw(p.side),
        ord_type: OrdType::from_raw(p.ord_type),
        time_in_force: if p.has_tif != 0 {
            Some(TimeInForce::from_raw(p.time_in_force))
        } else {
            None
        },
    }
}

/// FB-SDK 确认 → POD。
pub fn confirm_to_pod(m: &OrderConfirm) -> fb_confirm_t {
    fb_confirm_t {
        seq_num: m.seq_num,
        transact_time: m.transact_time.as_nanos(),
        cl_ord_id: m.cl_ord_id.get(),
        orig_cl_ord_id: m.orig_cl_ord_id.map_or(0, |v| v.get()),
        order_qty: m.order_qty,
        leaves_qty: m.leaves_qty,
        exec_type: m.exec_type.raw(),
        ord_status: m.ord_status.raw(),
        market: m.market.raw(),
        side: m.side.raw(),
        has_rej_reason: u8::from(m.ord_rej_reason.is_some()),
        rej_reason: m.ord_rej_reason.unwrap_or(0),
        security_id: m.security_id.get(),
        _pad: [0; 4],
    }
}

/// FB-SDK 成交 → POD。
pub fn trade_to_pod(m: &Trade) -> fb_trade_t {
    fb_trade_t {
        seq_num: m.seq_num,
        transact_time: m.transact_time.as_nanos(),
        cl_ord_id: m.cl_ord_id.get(),
        exec_id: m.exec_id.get(),
        last_qty: m.last_qty,
        cum_qty: m.cum_qty,
        leaves_qty: m.leaves_qty,
        last_px: fb_decimal_t {
            mantissa: m.last_px.mantissa,
            scale: m.last_px.scale,
            _pad: [0; 7],
        },
        security_id: m.security_id.get(),
        market: m.market.raw(),
        side: m.side.raw(),
        ord_status: m.ord_status.raw(),
        _pad: [0; 1],
    }
}

/// FB-SDK 撤单失败 → POD。
pub fn cancel_reject_to_pod(m: &CancelReject) -> fb_cancel_reject_t {
    fb_cancel_reject_t {
        seq_num: m.seq_num,
        transact_time: m.transact_time.as_nanos(),
        cl_ord_id: m.cl_ord_id.get(),
        orig_cl_ord_id: m.orig_cl_ord_id.get(),
        cxl_rej_reason: m.cxl_rej_reason,
        ord_status: m.ord_status.raw(),
        market: m.market.raw(),
        security_id: m.security_id.get(),
        _pad: [0; 4],
    }
}

/// POD 撤单 → FB-SDK。
pub fn cancel_from_pod(p: &fb_cancel_t) -> OrderCancel {
    OrderCancel {
        seq_num: p.seq_num,
        cl_ord_id: ClOrdID::new(p.cl_ord_id),
        orig_cl_ord_id: ClOrdID::new(p.orig_cl_ord_id),
        security_id: SecurityID::new(p.security_id),
        account_id: AccountID::new(p.account_id),
        market: Market::from_raw(p.market),
        side: Side::from_raw(p.side),
    }
}

// ==================== 查询应答 POD（FFI 面） ====================

/// 资金查询应答。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_account_rsp_t {
    /// 状态码
    pub session_status: u16,
    /// 账户
    pub account_id: u32,
    /// 市场
    pub market: u8,
    /// 最后一条标志
    pub is_last: u8,
    /// 可用资金
    pub available: fb_decimal_t,
    /// 冻结资金
    pub frozen: fb_decimal_t,
    /// 总资金
    pub total_equity: fb_decimal_t,
    /// 币种（NUL 结尾；空 = 缺省 CNY）
    pub currency: [u8; 16],
}

/// 持仓查询应答。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_position_rsp_t {
    /// 状态码
    pub session_status: u16,
    /// 账户
    pub account_id: u32,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: u8,
    /// 最后一条标志
    pub is_last: u8,
    /// 总持仓
    pub total_qty: i64,
    /// 可用持仓
    pub leaves_qty: i64,
    /// 冻结数量
    pub frozen_qty: i64,
    /// 成本价
    pub cost_price: fb_decimal_t,
    /// 最新价在场标志
    pub has_market_px: u8,
    /// 最新价
    pub market_px: fb_decimal_t,
    /// 浮盈在场标志
    pub has_pnl: u8,
    /// 浮动盈亏
    pub pnl: fb_decimal_t,
    /// 填充
    pub _pad: [u8; 4],
}

/// 委托查询应答。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_order_qry_rsp_t {
    /// 状态码
    pub session_status: u16,
    /// 订单号
    pub cl_ord_id: u64,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: u8,
    /// 方向
    pub side: u8,
    /// 状态
    pub ord_status: u8,
    /// 最后一条标志
    pub is_last: u8,
    /// 委托价
    pub price: fb_decimal_t,
    /// 委托量
    pub order_qty: i64,
    /// 累计成交
    pub cum_qty: i64,
    /// 剩余
    pub leaves_qty: i64,
    /// 最后变更时间（纳秒）
    pub transact_time: i64,
}

/// 成交查询应答。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct fb_trade_qry_rsp_t {
    /// 状态码
    pub session_status: u16,
    /// 订单号
    pub cl_ord_id: u64,
    /// 成交编号
    pub exec_id: u64,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: u8,
    /// 方向
    pub side: u8,
    /// 状态
    pub ord_status: u8,
    /// 最后一条标志
    pub is_last: u8,
    /// 成交价
    pub last_px: fb_decimal_t,
    /// 成交量
    pub last_qty: i64,
    /// 成交时间（纳秒）
    pub transact_time: i64,
}

// ---------------- 查询应答转换（fbsdk-rt owned → POD） ----------------

use fbsdk_rt::spi::{
    QueryAccountRspOwned, QueryOrderRspOwned, QueryPositionRspOwned, QueryTradeRspOwned,
};

fn copy_currency(dst: &mut [u8; 16], src: Option<&str>) {
    let bytes = src.unwrap_or("").as_bytes();
    let n = bytes.len().min(15);
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
}

/// 资金查询应答 → POD。
pub fn account_rsp_to_pod(r: &QueryAccountRspOwned) -> fb_account_rsp_t {
    let mut pod = fb_account_rsp_t {
        session_status: r.session_status,
        account_id: r.account_id,
        market: r.market.raw(),
        is_last: u8::from(r.is_last),
        available: fb_decimal_t {
            mantissa: r.available.mantissa,
            scale: r.available.scale,
            _pad: [0; 7],
        },
        frozen: fb_decimal_t {
            mantissa: r.frozen.mantissa,
            scale: r.frozen.scale,
            _pad: [0; 7],
        },
        total_equity: fb_decimal_t {
            mantissa: r.total_equity.mantissa,
            scale: r.total_equity.scale,
            _pad: [0; 7],
        },
        currency: [0; 16],
    };
    copy_currency(&mut pod.currency, r.currency.as_deref());
    pod
}

/// 持仓查询应答 → POD。
pub fn position_rsp_to_pod(r: &QueryPositionRspOwned) -> fb_position_rsp_t {
    fb_position_rsp_t {
        session_status: r.session_status,
        account_id: r.account_id,
        security_id: r.security_id,
        market: r.market.raw(),
        is_last: u8::from(r.is_last),
        total_qty: r.total_qty,
        leaves_qty: r.leaves_qty,
        frozen_qty: r.frozen_qty,
        cost_price: fb_decimal_t {
            mantissa: r.cost_price.mantissa,
            scale: r.cost_price.scale,
            _pad: [0; 7],
        },
        has_market_px: u8::from(r.market_px.is_some()),
        market_px: r.market_px.map_or(Default::default(), |d| fb_decimal_t {
            mantissa: d.mantissa,
            scale: d.scale,
            _pad: [0; 7],
        }),
        has_pnl: u8::from(r.pnl.is_some()),
        pnl: r.pnl.map_or(Default::default(), |d| fb_decimal_t {
            mantissa: d.mantissa,
            scale: d.scale,
            _pad: [0; 7],
        }),
        _pad: [0; 4],
    }
}

/// 委托查询应答 → POD。
pub fn order_qry_rsp_to_pod(r: &QueryOrderRspOwned) -> fb_order_qry_rsp_t {
    fb_order_qry_rsp_t {
        session_status: r.session_status,
        cl_ord_id: r.cl_ord_id,
        security_id: r.security_id,
        market: r.market.raw(),
        side: r.side,
        ord_status: r.ord_status,
        is_last: u8::from(r.is_last),
        price: fb_decimal_t {
            mantissa: r.price.mantissa,
            scale: r.price.scale,
            _pad: [0; 7],
        },
        order_qty: r.order_qty,
        cum_qty: r.cum_qty,
        leaves_qty: r.leaves_qty,
        transact_time: r.transact_time,
    }
}

/// 成交查询应答 → POD。
pub fn trade_qry_rsp_to_pod(r: &QueryTradeRspOwned) -> fb_trade_qry_rsp_t {
    fb_trade_qry_rsp_t {
        session_status: r.session_status,
        cl_ord_id: r.cl_ord_id,
        exec_id: r.exec_id,
        security_id: r.security_id,
        market: r.market.raw(),
        side: r.side,
        ord_status: 0, // 成交查询应答无订单状态（fbsdk-rt owned 类型未携带）
        is_last: u8::from(r.is_last),
        last_px: fb_decimal_t {
            mantissa: r.last_px.mantissa,
            scale: r.last_px.scale,
            _pad: [0; 7],
        },
        last_qty: r.last_qty,
        transact_time: r.transact_time,
    }
}
