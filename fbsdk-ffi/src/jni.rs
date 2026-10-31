//! Java JNI 绑定（feature = "jni"；符号并入同一 cdylib——与 C ABI 共享实现）。
//!
//! Java 侧：`com.fbsdk.FbTraderApi` / `com.fbsdk.TraderSpi`（见 java/com/fbsdk/）。
//!
//! 设计要点：
//! * `nativeInit` 捕获 JavaVM + 创建 SPI 全局引用 + 解析并缓存全部回调
//!   `JMethodID`（一次完成：既做签名校验——与 TraderSpi.java 不符时 init 即刻
//!   失败——又免去每条回报回调的 `GetMethodID` 字符串查找）
//! * 回调线程经 `attach_current_thread` 附加 JVM 后调用接口方法（原始类型签名——
//!   避免 POJO 字段映射的 JNI 样板；Java 侧可再包装为对象）
//! * `nativeDestroy` 释放全局引用；VM 关闭前 DestroyJavaVM 由 JVM 生命周期管理

#![allow(non_snake_case)]

use jni::objects::{GlobalRef, JClass, JMethodID, JObject, JString, JValue};
use jni::signature::{Primitive, ReturnType};
use jni::{JNIEnv, JavaVM};
use std::sync::OnceLock;

static VM: OnceLock<JavaVM> = OnceLock::new();

/// 回调方法 ID（`JMethodID` 跨线程有效，随类存活——init 后类不会被卸载）。
struct SpiMethods {
    connected: JMethodID,
    disconnected: JMethodID,
    confirm: JMethodID,
    trade: JMethodID,
    cancel_reject: JMethodID,
    account_rsp: JMethodID,
    position_rsp: JMethodID,
    order_qry_rsp: JMethodID,
    trade_qry_rsp: JMethodID,
}

/// JNI SPI 桥：全局引用 + 缓存的回调方法 ID。
struct JniSpi {
    vm: JavaVM,
    spi: GlobalRef,
    m: SpiMethods,
}

impl JniSpi {
    fn new(env: &mut JNIEnv, spi: &JObject) -> Result<Self, jni::errors::Error> {
        let vm = env.get_java_vm()?;
        let spi_ref = env.new_global_ref(spi)?;
        let cls = env.get_object_class(spi)?;
        // 一次解析全部回调方法：签名不符（TraderSpi.java 漂移）init 即刻失败
        let m = SpiMethods {
            connected: env.get_method_id(&cls, "onFrontConnected", "()V")?,
            disconnected: env.get_method_id(
                &cls,
                "onFrontDisconnected",
                "(Ljava/lang/String;)V",
            )?,
            confirm: env.get_method_id(&cls, "onOrderConfirm", "(JJJJJJJIIIIIIZ)V")?,
            trade: env.get_method_id(&cls, "onTrade", "(JJJJJJJJIIIII)V")?,
            cancel_reject: env.get_method_id(&cls, "onCancelReject", "(JJJJIIII)V")?,
            account_rsp: env.get_method_id(
                &cls,
                "onQueryAccountRsp",
                "(IIIJIJIJILjava/lang/String;Z)V",
            )?,
            position_rsp: env.get_method_id(&cls, "onQueryPositionRsp", "(IIIIJJJJIZJIZJIZ)V")?,
            order_qry_rsp: env.get_method_id(&cls, "onQueryOrderRsp", "(IJIIIIJIJJJJZ)V")?,
            trade_qry_rsp: env.get_method_id(&cls, "onQueryTradeRsp", "(IJJIIIJIJJZ)V")?,
        };
        Ok(JniSpi {
            vm,
            spi: spi_ref,
            m,
        })
    }
}

const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);

impl JniSpi {
    /// 在（可能未附加的）回调线程上执行 JNI 调用。
    ///
    /// scoped `attach_current_thread` 会在 guard drop 时真实 detach 线程——
    /// 每条回报一对待久的 Attach/Detach（~µs 级）成为回调吞吐瓶颈；
    /// 故首次调用改为 daemon 永久附加（不阻塞 JVM 退出），之后
    /// `attach_current_thread` 对已附加线程走 TLS 快路径（不 detach）。
    fn with_env(&self, f: impl FnOnce(&mut JNIEnv)) {
        thread_local! {
            static ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        ATTACHED.with(|attached| {
            if !attached.get() {
                if self.vm.attach_current_thread_as_daemon().is_err() {
                    return;
                }
                attached.set(true);
            }
            if let Ok(mut env) = self.vm.attach_current_thread() {
                f(&mut env);
                match env.exception_check() {
                    Ok(true) => {
                        log::error!("fbsdk-jni: Java TraderSpi callback threw an exception");
                        // 保留 JVM 的异常类型/堆栈诊断，同时保证附加线程不会带着
                        // pending exception 进入下一次回调。
                        let _ = env.exception_describe();
                        let _ = env.exception_clear();
                    }
                    Ok(false) => {}
                    Err(e) => log::error!("fbsdk-jni: failed to inspect callback exception: {e}"),
                }
            }
        });
    }
}

impl fbsdk_rt::TraderSpi for JniSpi {
    fn on_front_connected(&mut self) {
        self.with_env(|env| {
            let _ = unsafe {
                env.call_method_unchecked(self.spi.as_obj(), self.m.connected, VOID, &[])
            };
        });
    }

    fn on_disconnected(&mut self, reason: &str) {
        self.with_env(|env| {
            let jreason = env.new_string(reason).ok();
            let null_obj = JObject::null();
            let obj = jreason.map(JObject::from).unwrap_or(null_obj);
            let args: [JValue; 1] = [JValue::Object(&obj)];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.disconnected,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_order_confirm(&mut self, c: &fcp_proto::business::order_confirm::OrderConfirm) {
        self.with_env(|env| {
            let args: [JValue; 14] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.confirm,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_trade(&mut self, t: &fcp_proto::business::trade::Trade) {
        self.with_env(|env| {
            let args: [JValue; 13] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.trade,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_cancel_reject(&mut self, r: &fcp_proto::business::cancel_reject::CancelReject) {
        self.with_env(|env| {
            let args: [JValue; 8] = [
                JValue::Long(r.seq_num as i64),
                JValue::Long(r.transact_time.as_nanos()),
                JValue::Long(r.cl_ord_id.get() as i64),
                JValue::Long(r.orig_cl_ord_id.get() as i64),
                JValue::Int(r.cxl_rej_reason as i32),
                JValue::Int(r.ord_status.raw() as i32),
                JValue::Int(r.market.raw() as i32),
                JValue::Int(r.security_id.get() as i32),
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.cancel_reject,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_query_account_rsp(&mut self, r: &fbsdk_rt::spi::QueryAccountRspOwned) {
        self.with_env(|env| {
            let currency = match r.currency.as_deref() {
                Some(s) => env
                    .new_string(s)
                    .map(JObject::from)
                    .unwrap_or(JObject::null()),
                None => JObject::null(),
            };
            let args: [JValue; 11] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.account_rsp,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_query_position_rsp(&mut self, r: &fbsdk_rt::spi::QueryPositionRspOwned) {
        self.with_env(|env| {
            let px = r.market_px.unwrap_or_default();
            let pnl = r.pnl.unwrap_or_default();
            let args: [JValue; 16] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.position_rsp,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_query_order_rsp(&mut self, r: &fbsdk_rt::spi::QueryOrderRspOwned) {
        self.with_env(|env| {
            let args: [JValue; 13] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.order_qry_rsp,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }

    fn on_query_trade_rsp(&mut self, r: &fbsdk_rt::spi::QueryTradeRspOwned) {
        self.with_env(|env| {
            let args: [JValue; 11] = [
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
            ];
            let _ = unsafe {
                env.call_method_unchecked(
                    self.spi.as_obj(),
                    self.m.trade_qry_rsp,
                    VOID,
                    &args.each_ref().map(JValue::as_jni),
                )
            };
        });
    }
}

// ---------------------------------------------------------------------------
// 导出：Java_com_fbsdk_FbTraderApi_nativeXxx
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeCreate(_env: JNIEnv, _cls: JClass) -> i64 {
    super::create_handle_internal() as i64
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeDestroy(
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
) {
    super::destroy_handle_internal(handle)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeInit<'local>(
    mut env: JNIEnv<'local>,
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
    let addr = match get_str(&mut env, &addr) {
        Some(s) => s,
        None => return super::FB_ERR_NULL_HANDLE,
    };
    let client_id = get_str(&mut env, &client_id).unwrap_or_default();
    let token = get_str(&mut env, &token).unwrap_or_default();
    let bridge = match JniSpi::new(&mut env, &spi) {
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
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
) {
    super::join_internal(handle)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqOrderInsert(
    _env: JNIEnv,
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
    _env: JNIEnv,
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
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
    account_id: i32,
) -> i32 {
    super::req_query_account_internal(handle, account_id as u32)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryPosition(
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
    account_id: i32,
    security_id: i32,
) -> i32 {
    super::req_query_position_internal(handle, account_id as u32, security_id as u32)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryOrder(
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
) -> i32 {
    super::req_query_order_internal(handle, cl_ord_id as u64)
}

#[no_mangle]
pub extern "system" fn Java_com_fbsdk_FbTraderApi_nativeReqQueryTrade(
    _env: JNIEnv,
    _cls: JClass,
    handle: i64,
    cl_ord_id: i64,
    exec_id: i64,
) -> i32 {
    super::req_query_trade_internal(handle, cl_ord_id as u64, exec_id as u64)
}
