//! 生成 Java/C++ 端到端基准用的回报模板帧 fixture（println 到 stdout）。
//!
//! Java（`java/src/test/java/.../MockExchange.java`）与 C++
//! （`fbsdk-ffi/examples/cpp_bench.cpp`）各自内嵌该模板 hex 与 seq 偏移，
//! 运行时按连接内递增序号补丁 seq 字节，驱动真实回报回调路径；
//! 两者 setup 阶段均做投喂自校验，模板过期（fcp 协议变更）时报错退出。
//!
//! fcp 依赖 tag 升级后重新生成：
//!
//! ```sh
//! cargo run -p fbsdk-ffi --example gen_report_fixture
//! ```
//!
//! seq 偏移不由本程序硬编码，而是编码两帧仅 seq 不同的回报后差分推导，
//! 并断言差异窗口恰为 8 字节连续——布局意外变化会在此处直接 panic。

use fcp_proto::business::order_confirm::OrderConfirm;
use fcp_proto::codec::encode_fastpath_frame;
use fcp_proto::types::{ClOrdID, Market, SecurityID, Side};

fn template(seq_num: u64) -> Vec<u8> {
    let confirm = OrderConfirm {
        seq_num,
        transact_time: fcp_proto::Timestamp::from_nanos(1_700_000_000_000_000_000),
        cl_ord_id: ClOrdID::new(100000001),
        order_qty: 100,
        leaves_qty: 100,
        security_id: SecurityID::new(600519),
        market: Market::Sse,
        side: Side::Buy,
        ..Default::default()
    };
    let mut out = Vec::new();
    encode_fastpath_frame(&confirm, &mut out, false);
    out
}

fn main() {
    let base = template(1);
    let probe = template(0x01_02_03_04_05_06_07_08);
    assert_eq!(base.len(), probe.len(), "模板帧长度随 seq 变化？");

    let diff: Vec<usize> = (0..base.len()).filter(|&i| base[i] != probe[i]).collect();
    let (start, end) = (diff[0], diff[diff.len() - 1]);
    assert_eq!(
        end - start + 1,
        8,
        "seq 差异窗口非 8 字节连续（帧布局变化），禁止生成 fixture"
    );

    println!(
        "// OrderConfirm 模板帧（seq_num=1，cl_ord_id=100000001，共 {} 字节）",
        base.len()
    );
    println!(
        "// 由 cargo run -p fbsdk-ffi --example gen_report_fixture 生成；fcp tag 升级后须重新生成"
    );
    println!("TEMPLATE_HEX = \\");
    for chunk in base.chunks(32) {
        let hex: Vec<String> = chunk.iter().map(|b| format!(r#"\x{b:02x}"#)).collect();
        println!(r#"    "{}"#, hex.join(""));
    }
    println!("SEQ_OFFSET = {start}");
}
