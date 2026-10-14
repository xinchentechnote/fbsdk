//! Java JNI 绑定（feature = "jni"；符号并入同一 cdylib——与 C ABI 共享实现）。
//!
//! Java 侧：`com.fbsdk.FbTraderApi` / `com.fbsdk.TraderSpi`（见 java/com/fbsdk/）。
//!
//! 设计要点：
//! * `nativeInit` 捕获 JavaVM + 创建 SPI 全局引用 + 校验回调方法签名（一次完成）
//! * 回调线程经 `attach_current_thread` 附加 JVM 后调用接口方法（原始类型签名——
//!   避免 POJO 字段映射的 JNI 样板；Java 侧可再包装为对象）
//! * `nativeDestroy` 释放全局引用；VM 关闭前 DestroyJavaVM 由 JVM 生命周期管理

#![allow(non_snake_case)]

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::sync::OnceLock;

static VM: OnceLock<JavaVM> = OnceLock::new();

/// JNI SPI 桥：全局引用。
struct JniSpi {
    vm: JavaVM,
    spi: GlobalRef,
}

impl JniSpi {
    fn new(env: &mut JNIEnv, spi: &JObject) -> Result<Self, jni::errors::Error> {
        let vm = env.get_java_vm()?;
        let spi_ref = env.new_global_ref(spi)?;
        let cls = env.get_object_class(spi)?;
        // 预解析全部回调方法做签名校验：与 TraderSpi.java 不符时 init 即刻失败
        for (name, sig) in [
            ("onFrontConnected", "()V"),
            ("onFrontDisconnected", "(Ljava/lang/String;)V"),
            ("onOrderConfirm", "(JJJJJJJIIIIIIZ)V"),
            ("onTrade", "(JJJJJJJJIIIII)V"),
            ("onCancelReject", "(JJJJIIII)V"),
            ("onQueryAccountRsp", "(IIIJIJIJILjava/lang/String;Z)V"),
            ("onQueryPositionRsp", "(IIIIJJJJIZJIZJIZ)V"),
            ("onQueryOrderRsp", "(IJIIIJIJJJJZ)V"),
            ("onQueryTradeRsp", "(IJJIIJIJJZ)V"),
        ] {
            env.get_method_id(&cls, name, sig)?;
        }
        Ok(JniSpi { vm, spi: spi_ref })
    }
}

impl fbsdk_rt::TraderSpi for JniSpi {
    fn on_front_connected(&mut self) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(self.spi.as_obj(), "onFrontConnected", "()V", &[]);
        }
    }

    fn on_disconnected(&mut self, reason: &str) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let jreason = env.new_string(reason).ok();
            let null_obj = JObject::null();
            let obj = jreason.map(JObject::from).unwrap_or(null_obj);
            let _ = env.call_method(
                self.spi.as_obj(),
                "onFrontDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&obj)],
            );
        }
    }

    fn on_order_confirm(&mut self, c: &fcp_proto::business::order_confirm::OrderConfirm) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.spi.as_obj(),
                "onOrderConfirm",
                "(JJJJJJJIIIIIIIZ)V",
                &[
                    JValue::Long(c.seq_num as i64),
                    JValue::Long(c.transact_time.as_nanos()),
                    JValue::Long(c.cl_ord_id.get() as i64),
                    JValue::Long(c.orig_cl_ord_id.map_or(0, |v| v.get()) as i64),
                    JValue::Long(c.order_qty),
                    JValue::Long(c.leaves_qty),
                    JValue::Long(0), // 占位：cum_qty 确认报文未携带
                    JValue::Int(c.exec_type.raw() as i32),
                    JValue::Int(c.ord_status.raw() as i32),
                    JValue::Int(c.security_id.get() as i32),
                    JValue::Int(c.market.raw() as i32),
                    JValue::Int(c.side.raw() as i32),
                    JValue::Int(c.ord_rej_reason.unwrap_or(0) as i32),
                    JValue::Bool(u8::from(c.ord_rej_reason.is_some()) as jni::sys::jboolean),
                ],
            );
        }
    }

    fn on_trade(&mut self, t: &fcp_proto::business::trade::Trade) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.spi.as_obj(),
                "onTrade",
                "(JJJJJJJJIIIII)V".replace(" ", "").as_str(),
                &[
                    JValue::Long(t.seq_num as i64),
                    JValue::Long(t.transact_time.as_nanos()),
                    JValue::Long(t.cl_ord_id.get() as i64),
                    JValue::Long(t.exec_id.get() as i64),
                    JValue::Long(t.last_qty),
                    JValue::Long(t.cum_qty),
                    JValue::Long(t.leaves_qty),
                    JValue::Long(t.last_px.mantissa),
                    JValue::Int(t.last_px.scale as i32),
                    JValue::Int(t.security_id.get() as i32),
                    JValue::Int(t.market.raw() as i32),
                    JValue::Int(t.side.raw() as i32),
                    JValue::Int(t.ord_status.raw() as i32),
                ],
            );
        }
    }

    fn on_cancel_reject(&mut self, r: &fcp_proto::business::cancel_reject::CancelReject) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.spi.as_obj(),
                "onCancelReject",
                "(JJJJIIII)V",
                &[
                    JValue::Long(r.seq_num as i64),
                    JValue::Long(r.transact_time.as_nanos()),
                    JValue::Long(r.cl_ord_id.get() as i64),
                    JValue::Long(r.orig_cl_ord_id.get() as i64),
                    JValue::Int(r.cxl_rej_reason as i32),
                    JValue::Int(r.ord_status.raw() as i32),
                    JValue::Int(r.market.raw() as i32),
                    JValue::Int(r.security_id.get() as i32),
                ],
            );
        }
    }

    fn on_query_account_rsp(&mut self, r: &fbsdk_rt::spi::QueryAccountRspOwned) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let currency = match r.currency.as_deref() {
                Some(s) => env
                    .new_string(s)
                    .map(JObject::from)
                    .unwrap_or(JObject::null()),
                None => JObject::null(),
            };
            let _ = env.call_method(
                self.spi.as_obj(),
                "onQueryAccountRsp",
                "(IIIJIJIJILjava/lang/String;Z)V",
                &[
                    JValue::Int(r.session_status as i32),
                    JValue::Int(r.account_id as i32),
                    JValue::Int(r.market.raw() as i32),
                    JValue::Long(r.available.mantissa),
                    JValue::Int(r.available.scale as i32),
                    JValue::Long(r.frozen.mantissa),
                    JValue::Int(r.frozen.scale as i32),
                    JValue::Long(r.total_equity.mantissa),
                    JValue::Int(r.total_equity.scale as i32),
                    JValue::Object(&currency),
                    JValue::Bool(u8::from(r.is_last) as jni::sys::jboolean),
                ],
            );
        }
    }

    fn on_query_position_rsp(&mut self, r: &fbsdk_rt::spi::QueryPositionRspOwned) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let px = r.market_px.unwrap_or_default();
            let pnl = r.pnl.unwrap_or_default();
            let _ = env.call_method(
                self.spi.as_obj(),
                "onQueryPositionRsp",
                "(IIIIJJJJIZJIZJIZ)V",
                &[
                    JValue::Int(r.session_status as i32),
                    JValue::Int(r.account_id as i32),
                    JValue::Int(r.security_id as i32),
                    JValue::Int(r.market.raw() as i32),
                    JValue::Long(r.total_qty),
                    JValue::Long(r.leaves_qty),
                    JValue::Long(r.frozen_qty),
                    JValue::Long(r.cost_price.mantissa),
                    JValue::Int(r.cost_price.scale as i32),
                    JValue::Bool(u8::from(r.market_px.is_some()) as jni::sys::jboolean),
                    JValue::Long(px.mantissa),
                    JValue::Int(px.scale as i32),
                    JValue::Bool(u8::from(r.pnl.is_some()) as jni::sys::jboolean),
                    JValue::Long(pnl.mantissa),
                    JValue::Int(pnl.scale as i32),
                    JValue::Bool(u8::from(r.is_last) as jni::sys::jboolean),
                ],
            );
        }
    }

    fn on_query_order_rsp(&mut self, r: &fbsdk_rt::spi::QueryOrderRspOwned) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.spi.as_obj(),
                "onQueryOrderRsp",
                "(IJIIIJIJJJJZ)V",
                &[
                    JValue::Int(r.session_status as i32),
                    JValue::Long(r.cl_ord_id as i64),
                    JValue::Int(r.security_id as i32),
                    JValue::Int(r.market.raw() as i32),
                    JValue::Int(r.side as i32),
                    JValue::Int(r.ord_status as i32),
                    JValue::Long(r.price.mantissa),
                    JValue::Int(r.price.scale as i32),
                    JValue::Long(r.order_qty),
                    JValue::Long(r.cum_qty),
                    JValue::Long(r.leaves_qty),
                    JValue::Long(r.transact_time),
                    JValue::Bool(u8::from(r.is_last) as jni::sys::jboolean),
                ],
            );
        }
    }

    fn on_query_trade_rsp(&mut self, r: &fbsdk_rt::spi::QueryTradeRspOwned) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.spi.as_obj(),
                "onQueryTradeRsp",
                "(IJJIIJIJJZ)V",
                &[
                    JValue::Int(r.session_status as i32),
                    JValue::Long(r.cl_ord_id as i64),
                    JValue::Long(r.exec_id as i64),
                    JValue::Int(r.security_id as i32),
                    JValue::Int(r.market.raw() as i32),
                    JValue::Int(r.side as i32),
                    JValue::Long(r.last_px.mantissa),
                    JValue::Int(r.last_px.scale as i32),
                    JValue::Long(r.last_qty),
                    JValue::Long(r.transact_time),
                    JValue::Bool(u8::from(r.is_last) as jni::sys::jboolean),
                ],
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 导出：Java_com_fbsdk_FbTraderApi_nativeXxx
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeCreate(
    _env: &mut JNIEnv,
    _cls: JClass,
) -> i64 {
    super::create_handle_internal() as i64
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeDestroy(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
) {
    super::destroy_handle_internal(handle)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeInit<'local>(
    env: &mut JNIEnv<'local>,
    _cls: JClass<'local>,
    handle: i64,
    addr: JString<'local>,
    client_id: JString<'local>,
    token: JString<'local>,
    heart_bt_int: i32,
    last_report_seq: i64,
    spi: JObject<'local>,
) -> i32 {
    let vm = match env.get_java_vm() {
        Ok(vm) => vm,
        Err(_) => return super::FB_ERR_SEND_FAILED,
    };
    let _ = VM.set(vm);
    let get_str = |env: &mut JNIEnv<'local>, s: &JString<'local>| -> Option<String> {
        env.get_string(s)
            .ok()
            .map(|v| v.to_string_lossy().into_owned())
    };
    let addr = match get_str(env, &addr) {
        Some(s) => s,
        None => return super::FB_ERR_NULL_HANDLE,
    };
    let client_id = get_str(env, &client_id).unwrap_or_default();
    let token = get_str(env, &token).unwrap_or_default();
    let bridge = match JniSpi::new(env, &spi) {
        Ok(b) => b,
        Err(_) => return super::FB_ERR_SEND_FAILED,
    };
    super::init_internal(
        handle,
        &addr,
        &client_id,
        &token,
        heart_bt_int.max(0) as u16,
        last_report_seq as u64,
        Box::new(bridge),
    )
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeJoin(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
) {
    super::join_internal(handle)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqOrderInsert(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
    qty: i64,
    px_mantissa: i64,
    px_scale: i8,
    security_id: i32,
    account_id: i32,
    market: i8,
    side: i8,
    ord_type: i8,
) -> i32 {
    // seq_num 由 rt 层 req_order_insert 自动分配，此处填 0 占位
    let order = fcp_proto::business::new_order_single::NewOrderSingle {
        seq_num: 0,
        cl_ord_id: fcp_proto::types::ClOrdID::new(cl_ord_id as u64),
        order_qty: qty,
        price: flexbin::Decimal::new(px_mantissa, px_scale),
        security_id: fcp_proto::types::SecurityID::new(security_id as u32),
        account_id: fcp_proto::types::AccountID::new(account_id as u32),
        market: fcp_proto::types::Market::from_raw(market as u8),
        side: fcp_proto::types::Side::from_raw(side as u8),
        ord_type: fcp_proto::types::OrdType::from_raw(ord_type as u8),
        time_in_force: None,
    };
    super::req_insert_internal(handle, order)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqOrderCancel(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
    orig_cl_ord_id: i64,
    security_id: i32,
    account_id: i32,
    market: i8,
    side: i8,
) -> i32 {
    let cancel = fcp_proto::business::order_cancel::OrderCancel {
        seq_num: 0, // SDK 自动分配
        cl_ord_id: fcp_proto::types::ClOrdID::new(cl_ord_id as u64),
        orig_cl_ord_id: fcp_proto::types::ClOrdID::new(orig_cl_ord_id as u64),
        security_id: fcp_proto::types::SecurityID::new(security_id as u32),
        account_id: fcp_proto::types::AccountID::new(account_id as u32),
        market: fcp_proto::types::Market::from_raw(market as u8),
        side: fcp_proto::types::Side::from_raw(side as u8),
    };
    super::req_cancel_internal(handle, cancel)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryAccount(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    account_id: i32,
) -> i32 {
    super::req_query_account_internal(handle, account_id as u32)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryPosition(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    account_id: i32,
    security_id: i32,
) -> i32 {
    super::req_query_position_internal(handle, account_id as u32, security_id as u32)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryOrder(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
) -> i32 {
    super::req_query_order_internal(handle, cl_ord_id as u64)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryTrade(
    _env: &mut JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
    exec_id: i64,
) -> i32 {
    super::req_query_trade_internal(handle, cl_ord_id as u64, exec_id as u64)
}
