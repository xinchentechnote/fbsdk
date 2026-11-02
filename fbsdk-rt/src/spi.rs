//! TraderSpi：SDK 回调接口（用户实现，在**回调线程**上被调用）。
//!
//! 查询应答使用 owned 结构（跨线程移交，字符串自行持有）。

use fcp_proto::business::cancel_reject::CancelReject;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::business::trade::Trade;
use fcp_proto::types::Market;
use flexbin::Decimal;

/// 资金查询应答（owned）。
#[derive(Clone, Debug)]
pub struct QueryAccountRspOwned {
    /// 状态码
    pub session_status: u16,
    /// 账户
    pub account_id: u32,
    /// 市场
    pub market: Market,
    /// 可用
    pub available: Decimal,
    /// 冻结
    pub frozen: Decimal,
    /// 总资金
    pub total_equity: Decimal,
    /// 币种
    pub currency: Option<String>,
    /// 最后一条
    pub is_last: bool,
}

/// 持仓查询应答（owned）。
#[derive(Clone, Debug)]
pub struct QueryPositionRspOwned {
    /// 状态码
    pub session_status: u16,
    /// 账户
    pub account_id: u32,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: Market,
    /// 总持仓
    pub total_qty: i64,
    /// 可用
    pub leaves_qty: i64,
    /// 冻结
    pub frozen_qty: i64,
    /// 成本价
    pub cost_price: Decimal,
    /// 最新价
    pub market_px: Option<Decimal>,
    /// 浮盈
    pub pnl: Option<Decimal>,
    /// 最后一条
    pub is_last: bool,
}

/// 委托查询应答（owned）。
#[derive(Clone, Debug)]
pub struct QueryOrderRspOwned {
    /// 状态码
    pub session_status: u16,
    /// 订单号
    pub cl_ord_id: u64,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: Market,
    /// 方向
    pub side: u8,
    /// 状态
    pub ord_status: u8,
    /// 委托价
    pub price: Decimal,
    /// 委托量
    pub order_qty: i64,
    /// 累计成交
    pub cum_qty: i64,
    /// 剩余
    pub leaves_qty: i64,
    /// 最后变更（纳秒）
    pub transact_time: i64,
    /// 最后一条
    pub is_last: bool,
}

/// 成交查询应答（owned）。
#[derive(Clone, Debug)]
pub struct QueryTradeRspOwned {
    /// 状态码
    pub session_status: u16,
    /// 订单号
    pub cl_ord_id: u64,
    /// 成交编号
    pub exec_id: u64,
    /// 证券
    pub security_id: u32,
    /// 市场
    pub market: Market,
    /// 方向
    pub side: u8,
    /// 成交价
    pub last_px: Decimal,
    /// 成交量
    pub last_qty: i64,
    /// 成交时间（纳秒）
    pub transact_time: i64,
    /// 最后一条
    pub is_last: bool,
}

/// SDK 事件回调（CTP OnRtnXxx 对应物）。所有方法提供默认空实现。
///
/// 回调在专用回调线程上执行——阻塞此线程不影响 IO 收发但延迟回报。
pub trait TraderSpi: Send + 'static {
    /// TCP 连接并完成 LogonRsp(SUCCESS)
    fn on_front_connected(&mut self);
    /// 连接断开
    fn on_disconnected(&mut self, _reason: &str);
    /// 委托确认（含受理/撤单确认/委托拒绝）
    fn on_order_confirm(&mut self, _confirm: &OrderConfirm);
    /// 成交回报
    fn on_trade(&mut self, _trade: &Trade);
    /// 撤单失败
    fn on_cancel_reject(&mut self, _reject: &CancelReject);

    // ---- 查询应答（可能多条，is_last 标记结束） ----

    /// 资金查询应答
    fn on_query_account_rsp(&mut self, _rsp: &QueryAccountRspOwned) {}
    /// 持仓查询应答
    fn on_query_position_rsp(&mut self, _rsp: &QueryPositionRspOwned) {}
    /// 委托查询应答
    fn on_query_order_rsp(&mut self, _rsp: &QueryOrderRspOwned) {}
    /// 成交查询应答
    fn on_query_trade_rsp(&mut self, _rsp: &QueryTradeRspOwned) {}
}

// Box<dyn TraderSpi> 直传支持（FFI/JNI 桥使用）
impl TraderSpi for Box<dyn TraderSpi> {
    fn on_front_connected(&mut self) {
        (**self).on_front_connected()
    }
    fn on_disconnected(&mut self, reason: &str) {
        (**self).on_disconnected(reason)
    }
    fn on_order_confirm(&mut self, c: &OrderConfirm) {
        (**self).on_order_confirm(c)
    }
    fn on_trade(&mut self, t: &Trade) {
        (**self).on_trade(t)
    }
    fn on_cancel_reject(&mut self, r: &CancelReject) {
        (**self).on_cancel_reject(r)
    }
    fn on_query_account_rsp(&mut self, r: &QueryAccountRspOwned) {
        (**self).on_query_account_rsp(r)
    }
    fn on_query_position_rsp(&mut self, r: &QueryPositionRspOwned) {
        (**self).on_query_position_rsp(r)
    }
    fn on_query_order_rsp(&mut self, r: &QueryOrderRspOwned) {
        (**self).on_query_order_rsp(r)
    }
    fn on_query_trade_rsp(&mut self, r: &QueryTradeRspOwned) {
        (**self).on_query_trade_rsp(r)
    }
}
