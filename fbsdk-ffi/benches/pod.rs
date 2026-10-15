//! POD 转换基准（criterion）：FFI 边界每条消息的 `#[repr(C)]` 直传转换开销。
//!
//! 覆盖请求方向（POD → FB-SDK）与回报方向（FB-SDK/owned → POD）两组；
//! 对应 SpiBridge / 导出函数在每条消息上的转换工作量。
//!
//! 运行：`cargo bench -p fbsdk-ffi`。

use criterion::{criterion_group, criterion_main, Criterion};
use fbsdk_ffi::pod::{
    account_rsp_to_pod, cancel_from_pod, cancel_reject_to_pod, confirm_to_pod, nos_from_pod,
    nos_to_pod, order_qry_rsp_to_pod, position_rsp_to_pod, trade_qry_rsp_to_pod, trade_to_pod,
};
use fbsdk_rt::spi::{
    QueryAccountRspOwned, QueryOrderRspOwned, QueryPositionRspOwned, QueryTradeRspOwned,
};
use fcp_proto::business::cancel_reject::CancelReject;
use fcp_proto::business::new_order_single::NewOrderSingle;
use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::business::trade::Trade;
use fcp_proto::types::{AccountID, ClOrdID, Market, OrdType, SecurityID, Side};
use flexbin::Decimal;

fn sample_order() -> NewOrderSingle {
    NewOrderSingle {
        seq_num: 1,
        cl_ord_id: ClOrdID::new(100000001),
        order_qty: 100,
        price: Decimal::new(170055, -2),
        security_id: SecurityID::new(600519),
        account_id: AccountID::new(0),
        market: Market::Sse,
        side: Side::Buy,
        ord_type: OrdType::Limit,
        time_in_force: None,
    }
}

fn sample_account_rsp() -> QueryAccountRspOwned {
    QueryAccountRspOwned {
        session_status: 0,
        account_id: 1,
        market: Market::Sse,
        available: Decimal::new(100000000, -2),
        frozen: Decimal::new(500000, -2),
        total_equity: Decimal::new(100500000, -2),
        currency: Some("CNY".into()),
        is_last: true,
    }
}

fn sample_position_rsp() -> QueryPositionRspOwned {
    QueryPositionRspOwned {
        session_status: 0,
        account_id: 1,
        security_id: 600519,
        market: Market::Sse,
        total_qty: 1000,
        leaves_qty: 800,
        frozen_qty: 200,
        cost_price: Decimal::new(165000, -2),
        market_px: Some(Decimal::new(170055, -2)),
        pnl: Some(Decimal::new(505500, -2)),
        is_last: true,
    }
}

fn sample_order_qry_rsp() -> QueryOrderRspOwned {
    QueryOrderRspOwned {
        session_status: 0,
        cl_ord_id: 100000001,
        security_id: 600519,
        market: Market::Sse,
        side: 1,
        ord_status: 2,
        price: Decimal::new(170055, -2),
        order_qty: 100,
        cum_qty: 100,
        leaves_qty: 0,
        transact_time: 1_700_000_000_000_000_000,
        is_last: true,
    }
}

fn sample_trade_qry_rsp() -> QueryTradeRspOwned {
    QueryTradeRspOwned {
        session_status: 0,
        cl_ord_id: 100000001,
        exec_id: 42,
        security_id: 600519,
        market: Market::Sse,
        side: 1,
        last_px: Decimal::new(170055, -2),
        last_qty: 100,
        transact_time: 1_700_000_000_000_000_000,
        is_last: true,
    }
}

fn bench_pod(c: &mut Criterion) {
    let order = sample_order();
    let confirm = OrderConfirm {
        seq_num: 1,
        cl_ord_id: ClOrdID::new(100000001),
        order_qty: 100,
        leaves_qty: 100,
        security_id: SecurityID::new(600519),
        ..Default::default()
    };
    let trade = Trade {
        seq_num: 2,
        cl_ord_id: ClOrdID::new(100000001),
        last_qty: 100,
        cum_qty: 100,
        last_px: Decimal::new(170055, -2),
        security_id: SecurityID::new(600519),
        ..Default::default()
    };
    let reject = CancelReject {
        seq_num: 3,
        cl_ord_id: ClOrdID::new(100000002),
        ..Default::default()
    };
    let account_rsp = sample_account_rsp();
    let position_rsp = sample_position_rsp();
    let order_qry_rsp = sample_order_qry_rsp();
    let trade_qry_rsp = sample_trade_qry_rsp();
    // nos_from_pod 的输入
    let pod_order = nos_to_pod(&order);
    let pod_cancel = fbsdk_ffi::pod::fb_cancel_t {
        seq_num: 2,
        cl_ord_id: 100000002,
        orig_cl_ord_id: 100000001,
        security_id: 600519,
        account_id: 0,
        market: Market::Sse.raw(),
        side: Side::Buy.raw(),
        _pad: [0; 6],
    };

    let mut g = c.benchmark_group("pod");

    // 请求方向：POD → FB-SDK（导出函数每次调用的工作量）
    g.bench_function("nos_from_pod", |b| {
        b.iter(|| std::hint::black_box(nos_from_pod(std::hint::black_box(&pod_order))))
    });
    g.bench_function("cancel_from_pod", |b| {
        b.iter(|| std::hint::black_box(cancel_from_pod(std::hint::black_box(&pod_cancel))))
    });

    // 回报方向：FB-SDK → POD（SpiBridge 每条回调的工作量）
    g.bench_function("nos_to_pod", |b| {
        b.iter(|| std::hint::black_box(nos_to_pod(std::hint::black_box(&order))))
    });
    g.bench_function("confirm_to_pod", |b| {
        b.iter(|| std::hint::black_box(confirm_to_pod(std::hint::black_box(&confirm))))
    });
    g.bench_function("trade_to_pod", |b| {
        b.iter(|| std::hint::black_box(trade_to_pod(std::hint::black_box(&trade))))
    });
    g.bench_function("cancel_reject_to_pod", |b| {
        b.iter(|| std::hint::black_box(cancel_reject_to_pod(std::hint::black_box(&reject))))
    });
    g.bench_function("account_rsp_to_pod", |b| {
        b.iter(|| std::hint::black_box(account_rsp_to_pod(std::hint::black_box(&account_rsp))))
    });
    g.bench_function("position_rsp_to_pod", |b| {
        b.iter(|| std::hint::black_box(position_rsp_to_pod(std::hint::black_box(&position_rsp))))
    });
    g.bench_function("order_qry_rsp_to_pod", |b| {
        b.iter(|| std::hint::black_box(order_qry_rsp_to_pod(std::hint::black_box(&order_qry_rsp))))
    });
    g.bench_function("trade_qry_rsp_to_pod", |b| {
        b.iter(|| std::hint::black_box(trade_qry_rsp_to_pod(std::hint::black_box(&trade_qry_rsp))))
    });

    g.finish();
}

criterion_group!(benches, bench_pod);
criterion_main!(benches);
