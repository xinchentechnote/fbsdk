//! # fbsdk-ffi
//!
//! FB-SDK C ABI（cdylib）：句柄式 API + 回调表 + POD 消息按值直传。
//!
//! * C ABI 是唯一稳定边界（C++ 无跨编译器 ABI；JNI 亦基于 C ABI）
//! * panic 一律边界 catch_unwind 转错误码，绝不跨 FFI unwind
//! * 谁分配谁释放；错误码 int32 + `fb_sdk_last_error`
//! * `fb_sdk_abi_version()` 独立 semver

#![allow(non_camel_case_types, non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![deny(missing_docs)]

pub mod pod;

#[cfg(feature = "jni")]
#[allow(missing_docs)]
pub mod jni;

use fbsdk_rt::{FbTraderApi, TraderSpi};
use std::collections::HashMap;
use std::ffi::c_char;
use std::ffi::CStr;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

/// ABI 版号（C ABI 独立 semver，与 crate 版本无关）。
///
/// 历史：1 = 初版；2 = 增加查询应答回调；3 = `fb_sdk_init` 增加 `fb_sdk_config_t`。
pub const FB_SDK_ABI_VERSION: u32 = 3;

/// 错误码。
pub const FB_OK: c_int = 0;
/// 句柄为 NULL。
pub const FB_ERR_NULL_HANDLE: c_int = -1;
/// SDK 未初始化。
pub const FB_ERR_NOT_INITIALIZED: c_int = -2;
/// 重复初始化。
pub const FB_ERR_ALREADY_INIT: c_int = -3;
/// 发送失败。
pub const FB_ERR_SEND_FAILED: c_int = -4;
/// 内部 panic。
pub const FB_ERR_PANIC: c_int = -99;

/// SDK 实例句柄。ABI 形态是 `void*`，实现中承载不可解引用、永不复用的非零令牌。
pub type fb_sdk_handle = *mut std::ffi::c_void;

/// 连接/会话配置（与 C 侧 `fb_sdk_config_t` 布局一致；布局由 `tests/layout.rs` 锁定）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct fb_sdk_config_t {
    /// SDK/策略实例标识（UTF-8 NUL 结尾；不可为空）
    pub client_id: *const c_char,
    /// 认证凭据（UTF-8 NUL 结尾；NULL/空串 = 匿名，不携带）
    pub token: *const c_char,
    /// 上次连续收到的最大回报序号（断线恢复）
    pub last_report_seq: u64,
    /// 建议心跳间隔（秒；0 = 使用柜台协商值）
    pub heart_bt_int: u16,
    /// 填充对齐
    pub _pad: [u8; 6],
}

/// 回调表（C 函数指针；user_data 原样回传）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct fb_sdk_spi_t {
    /// 用户上下文（原样回传到每个回调）
    pub user_data: *mut std::ffi::c_void,
    /// TCP 连接建立
    pub on_front_connected: Option<extern "C" fn(user_data: *mut std::ffi::c_void)>,
    /// 连接断开
    pub on_disconnected:
        Option<extern "C" fn(user_data: *mut std::ffi::c_void, reason: *const c_char)>,
    /// 委托确认（三合一：受理/撤单确认/委托拒绝）
    pub on_order_confirm:
        Option<extern "C" fn(user_data: *mut std::ffi::c_void, confirm: *const pod::fb_confirm_t)>,
    /// 成交回报
    pub on_trade:
        Option<extern "C" fn(user_data: *mut std::ffi::c_void, trade: *const pod::fb_trade_t)>,
    /// 撤单失败
    pub on_cancel_reject: Option<
        extern "C" fn(user_data: *mut std::ffi::c_void, reject: *const pod::fb_cancel_reject_t),
    >,
    /// 资金查询应答（可能多条，is_last 标记结束）
    pub on_query_account_rsp:
        Option<extern "C" fn(user_data: *mut std::ffi::c_void, rsp: *const pod::fb_account_rsp_t)>,
    /// 持仓查询应答
    pub on_query_position_rsp:
        Option<extern "C" fn(user_data: *mut std::ffi::c_void, rsp: *const pod::fb_position_rsp_t)>,
    /// 委托查询应答
    pub on_query_order_rsp: Option<
        extern "C" fn(user_data: *mut std::ffi::c_void, rsp: *const pod::fb_order_qry_rsp_t),
    >,
    /// 成交查询应答
    pub on_query_trade_rsp: Option<
        extern "C" fn(user_data: *mut std::ffi::c_void, rsp: *const pod::fb_trade_qry_rsp_t),
    >,
}

/// 单个令牌对应的可变生命周期状态。
struct SdkInner {
    api: Option<FbTraderApi>,
    joining: bool,
    callback_thread: Option<std::thread::ThreadId>,
    /// 最近一次失败的错误描述（`fb_sdk_last_error` 读取）
    last_error: String,
}

struct SdkState {
    inner: Mutex<SdkInner>,
    idle: Condvar,
}

type SharedSdk = Arc<SdkState>;

// C 句柄是永不复用的非零整数令牌，而不是可被外部并发解引用的 Rust 指针。
// 注册表负责令牌 → Arc 映射；destroy 先摘除映射，之后新调用只能得到无效句柄，
// 已经开始的调用则靠 Arc 保活到返回。
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(1);
static HANDLES: OnceLock<Mutex<HashMap<usize, SharedSdk>>> = OnceLock::new();

fn handles() -> &'static Mutex<HashMap<usize, SharedSdk>> {
    HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn new_handle() -> fb_sdk_handle {
    let Ok(id) =
        NEXT_HANDLE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
    else {
        return std::ptr::null_mut();
    };
    let shared = Arc::new(SdkState {
        inner: Mutex::new(SdkInner {
            api: Some(FbTraderApi::create()),
            joining: false,
            callback_thread: None,
            last_error: String::new(),
        }),
        idle: Condvar::new(),
    });
    lock_recover(handles()).insert(id, shared);
    id as fb_sdk_handle
}

fn get_handle(h: fb_sdk_handle) -> Option<SharedSdk> {
    let id = h as usize;
    if id == 0 {
        return None;
    }
    lock_recover(handles()).get(&id).cloned()
}

fn take_handle(h: fb_sdk_handle) -> Option<SharedSdk> {
    let id = h as usize;
    if id == 0 {
        return None;
    }
    lock_recover(handles()).remove(&id)
}

fn lock_inner(shared: &SharedSdk) -> MutexGuard<'_, SdkInner> {
    lock_recover(&shared.inner)
}

fn wait_while_joining<'a>(
    shared: &'a SharedSdk,
    mut inner: MutexGuard<'a, SdkInner>,
) -> MutexGuard<'a, SdkInner> {
    while inner.joining {
        inner = shared
            .idle
            .wait(inner)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    inner
}

fn stop_api(mut api: FbTraderApi) {
    if api.is_callback_thread() {
        api.request_shutdown();
        // 不能在回调线程 join 自身；把所有权交给短生命周期回收线程。shutdown
        // 已先置位，当前回调返回后不会再分发新的回调。
        let holder = Arc::new(Mutex::new(Some(api)));
        let worker = Arc::clone(&holder);
        if let Err(e) = std::thread::Builder::new()
            .name("fbsdk-reaper".to_string())
            .spawn(move || {
                if let Some(mut api) = lock_recover(&worker).take() {
                    api.join();
                }
            })
        {
            log::error!("fbsdk-ffi: failed to spawn reaper: {e}");
            // 线程创建失败时宁可泄漏已经发出 shutdown 的实例，也不能提前释放仍可能
            // 被当前回调栈使用的跨语言上下文。
            std::mem::forget(holder);
        }
    } else {
        api.join();
    }
}

// ---------------------------------------------------------------- SPI 桥（C 回调表 → Rust trait）

struct SpiBridge {
    c: fb_sdk_spi_t,
}

// SAFETY: the bridge is moved to exactly one callback thread. The foreign caller must keep
// user_data valid until join/destroy has finished, or until the current callback returns when
// destroy is initiated from that callback.
unsafe impl Send for SpiBridge {}

impl TraderSpi for SpiBridge {
    fn on_front_connected(&mut self) {
        if let Some(f) = self.c.on_front_connected {
            f(self.c.user_data);
        }
    }
    fn on_disconnected(&mut self, reason: &str) {
        if let Some(f) = self.c.on_disconnected {
            let cstr = std::ffi::CString::new(reason).unwrap_or_default();
            f(self.c.user_data, cstr.as_ptr());
        }
    }
    fn on_order_confirm(&mut self, confirm: &fcp_proto::business::order_confirm::OrderConfirm) {
        if let Some(f) = self.c.on_order_confirm {
            let pod = pod::confirm_to_pod(confirm);
            f(self.c.user_data, &pod);
        }
    }
    fn on_trade(&mut self, trade: &fcp_proto::business::trade::Trade) {
        if let Some(f) = self.c.on_trade {
            let pod = pod::trade_to_pod(trade);
            f(self.c.user_data, &pod);
        }
    }
    fn on_cancel_reject(&mut self, reject: &fcp_proto::business::cancel_reject::CancelReject) {
        if let Some(f) = self.c.on_cancel_reject {
            let pod = pod::cancel_reject_to_pod(reject);
            f(self.c.user_data, &pod);
        }
    }
    fn on_query_account_rsp(&mut self, rsp: &fbsdk_rt::spi::QueryAccountRspOwned) {
        if let Some(f) = self.c.on_query_account_rsp {
            let pod = pod::account_rsp_to_pod(rsp);
            f(self.c.user_data, &pod);
        }
    }
    fn on_query_position_rsp(&mut self, rsp: &fbsdk_rt::spi::QueryPositionRspOwned) {
        if let Some(f) = self.c.on_query_position_rsp {
            let pod = pod::position_rsp_to_pod(rsp);
            f(self.c.user_data, &pod);
        }
    }
    fn on_query_order_rsp(&mut self, rsp: &fbsdk_rt::spi::QueryOrderRspOwned) {
        if let Some(f) = self.c.on_query_order_rsp {
            let pod = pod::order_qry_rsp_to_pod(rsp);
            f(self.c.user_data, &pod);
        }
    }
    fn on_query_trade_rsp(&mut self, rsp: &fbsdk_rt::spi::QueryTradeRspOwned) {
        if let Some(f) = self.c.on_query_trade_rsp {
            let pod = pod::trade_qry_rsp_to_pod(rsp);
            f(self.c.user_data, &pod);
        }
    }
}

// ---------------------------------------------------------------- C ABI 导出函数

/// ABI 版本号。
#[no_mangle]
pub extern "C" fn fb_sdk_abi_version() -> u32 {
    FB_SDK_ABI_VERSION
}

/// 创建 SDK 实例。返回句柄；NULL 表示失败。
#[no_mangle]
pub extern "C" fn fb_sdk_create() -> fb_sdk_handle {
    catch_unwind(new_handle, std::ptr::null_mut())
}

/// 销毁 SDK 实例。函数会请求停机并等待内部线程退出；从回调线程调用时由
/// 后台回收线程完成等待，当前回调返回后不再触发新回调。
#[no_mangle]
pub extern "C" fn fb_sdk_destroy(h: fb_sdk_handle) {
    catch_unwind(
        || {
            if let Some(shared) = take_handle(h) {
                let inner = lock_inner(&shared);
                if inner.joining && inner.callback_thread == Some(std::thread::current().id()) {
                    // 另一线程已经在 join，并正等待当前回调返回；句柄已从注册表摘除，
                    // 当前回调返回后 join 持有的 Arc 会完成最终回收。
                    return;
                }
                let mut inner = wait_while_joining(&shared, inner);
                if let Some(api) = inner.api.take() {
                    drop(inner);
                    stop_api(api);
                }
            }
        },
        (),
    );
}

/// 初始化（连接 + 注册回调）。`addr` 为 "host:port" C 字符串；`cfg` 为会话配置
/// （拷贝保存，返回后可释放）；`spi` 为回调表（拷贝保存）。
#[no_mangle]
pub extern "C" fn fb_sdk_init(
    h: fb_sdk_handle,
    addr: *const c_char,
    cfg: *const fb_sdk_config_t,
    spi: *const fb_sdk_spi_t,
) -> c_int {
    catch_unwind(
        || -> c_int {
            if addr.is_null() || cfg.is_null() || spi.is_null() {
                return FB_ERR_NULL_HANDLE;
            }
            let Some(shared) = get_handle(h) else {
                return FB_ERR_NULL_HANDLE;
            };
            let mut inner = lock_inner(&shared);
            let api = match inner.api.as_mut() {
                Some(a) => a,
                None => return FB_ERR_ALREADY_INIT,
            };
            if api.has_started() {
                return FB_ERR_ALREADY_INIT;
            }
            let cfg_ref = unsafe { &*cfg };
            let read_str = |p: *const c_char| -> Option<String> {
                if p.is_null() {
                    Some(String::new())
                } else {
                    unsafe { CStr::from_ptr(p) }.to_str().ok().map(String::from)
                }
            };
            let (client_id, token, addr_str) = match (
                read_str(cfg_ref.client_id),
                read_str(cfg_ref.token),
                unsafe { CStr::from_ptr(addr) }.to_str(),
            ) {
                (Some(c), Some(t), Ok(a)) => (c, t, a.to_string()),
                _ => return FB_ERR_NULL_HANDLE,
            };
            let config = fbsdk_rt::SdkConfig {
                client_id,
                token,
                heart_bt_int: cfg_ref.heart_bt_int,
                last_report_seq: cfg_ref.last_report_seq,
            };
            let spi_table = unsafe { std::ptr::read(spi) };
            let bridge = SpiBridge { c: spi_table };
            api.register_spi(bridge);
            let r = api.init(&addr_str, config);
            inner.callback_thread = api.callback_thread_id();
            match r {
                Ok(()) => FB_OK,
                Err(e) => {
                    inner.last_error = e;
                    FB_ERR_SEND_FAILED
                }
            }
        },
        FB_ERR_PANIC,
    )
}

/// 停止 SDK 并等待内部线程退出。
#[no_mangle]
pub extern "C" fn fb_sdk_join(h: fb_sdk_handle) {
    catch_unwind(
        || {
            if let Some(shared) = get_handle(h) {
                let mut inner = lock_inner(&shared);
                if inner.joining {
                    if inner.callback_thread == Some(std::thread::current().id()) {
                        inner.last_error =
                            "fb_sdk_join 不可在 SPI 回调线程调用；请改用 fb_sdk_destroy".into();
                        log::error!(
                            "fbsdk-ffi: fb_sdk_join must not be called from callback thread"
                        );
                        return;
                    }
                    drop(wait_while_joining(&shared, inner));
                    return;
                }
                if inner
                    .api
                    .as_ref()
                    .is_some_and(FbTraderApi::is_callback_thread)
                {
                    inner.last_error =
                        "fb_sdk_join 不可在 SPI 回调线程调用；请改用 fb_sdk_destroy".into();
                    log::error!("fbsdk-ffi: fb_sdk_join must not be called from callback thread");
                    return;
                }
                let Some(mut api) = inner.api.take() else {
                    return;
                };
                inner.joining = true;
                drop(inner);
                api.join();
                let mut inner = lock_inner(&shared);
                inner.api = Some(api);
                inner.joining = false;
                shared.idle.notify_all();
            }
        },
        (),
    );
}

/// 下单。POD 结构按值直传（一次 memcpy 过边界）。
#[no_mangle]
pub extern "C" fn fb_sdk_req_order_insert(
    h: fb_sdk_handle,
    order: *const pod::fb_new_order_t,
) -> c_int {
    catch_unwind(
        || -> c_int {
            if order.is_null() {
                return FB_ERR_NULL_HANDLE;
            }
            let Some(shared) = get_handle(h) else {
                return FB_ERR_NULL_HANDLE;
            };
            let mut inner = lock_inner(&shared);
            let api = match inner.api.as_ref() {
                Some(a) => a,
                None => return FB_ERR_NOT_INITIALIZED,
            };
            let pod_order = unsafe { *order };
            let msg = pod::nos_from_pod(&pod_order);
            let r = api.req_order_insert(msg);
            match r {
                Ok(()) => FB_OK,
                Err(e) => {
                    inner.last_error = e;
                    FB_ERR_SEND_FAILED
                }
            }
        },
        FB_ERR_PANIC,
    )
}

/// 撤单。
#[no_mangle]
pub extern "C" fn fb_sdk_req_order_cancel(
    h: fb_sdk_handle,
    cancel: *const pod::fb_cancel_t,
) -> c_int {
    catch_unwind(
        || -> c_int {
            if cancel.is_null() {
                return FB_ERR_NULL_HANDLE;
            }
            let Some(shared) = get_handle(h) else {
                return FB_ERR_NULL_HANDLE;
            };
            let mut inner = lock_inner(&shared);
            let api = match inner.api.as_ref() {
                Some(a) => a,
                None => return FB_ERR_NOT_INITIALIZED,
            };
            let pod_cancel = unsafe { *cancel };
            let msg = pod::cancel_from_pod(&pod_cancel);
            let r = api.req_order_cancel(msg);
            match r {
                Ok(()) => FB_OK,
                Err(e) => {
                    inner.last_error = e;
                    FB_ERR_SEND_FAILED
                }
            }
        },
        FB_ERR_PANIC,
    )
}

/// 资金查询。
#[no_mangle]
pub extern "C" fn fb_sdk_req_query_account(h: fb_sdk_handle, account_id: u32) -> c_int {
    with_api(h, |api| api.req_query_account(account_id))
}

/// 持仓查询。
#[no_mangle]
pub extern "C" fn fb_sdk_req_query_position(
    h: fb_sdk_handle,
    account_id: u32,
    security_id: u32,
) -> c_int {
    with_api(h, |api| api.req_query_position(account_id, security_id))
}

/// 当日委托查询。
#[no_mangle]
pub extern "C" fn fb_sdk_req_query_order(h: fb_sdk_handle, cl_ord_id: u64) -> c_int {
    with_api(h, |api| api.req_query_order(cl_ord_id))
}

/// 当日成交查询。
#[no_mangle]
pub extern "C" fn fb_sdk_req_query_trade(h: fb_sdk_handle, cl_ord_id: u64, exec_id: u64) -> c_int {
    with_api(h, |api| api.req_query_trade(cl_ord_id, exec_id))
}

/// 最近一次失败的操作描述（按句柄存储；`h` 为 NULL 或无错误时返回空串）。
///
/// 返回线程局部缓冲区指针，**有效期为同线程下一次调用本函数之前**；
/// 需长期持有请自行拷贝。
#[no_mangle]
pub extern "C" fn fb_sdk_last_error(h: fb_sdk_handle) -> *const c_char {
    thread_local! {
        static BUF: std::cell::RefCell<std::ffi::CString> =
            std::cell::RefCell::new(std::ffi::CString::new(String::new()).unwrap());
    }
    let msg = catch_unwind(
        || {
            get_handle(h)
                .map(|shared| lock_inner(&shared).last_error.clone())
                .unwrap_or_default()
        },
        String::new(),
    );
    BUF.with(|buf| {
        let mut buf = buf.borrow_mut();
        *buf = std::ffi::CString::new(msg).unwrap_or_default();
        buf.as_ptr()
    })
}

/// panic 边界隔离：捕获、记日志并返回默认值——panic 绝不跨 FFI。
fn catch_unwind<T>(f: impl FnOnce() -> T + std::panic::UnwindSafe, default: T) -> T {
    match std::panic::catch_unwind(f) {
        Ok(v) => v,
        Err(p) => {
            log::error!("fbsdk-ffi: panic caught at FFI boundary: {p:?}");
            default
        }
    }
}

// ---------------- 内部助手（C ABI 导出与 JNI 绑定共用） ----------------

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn create_handle_internal() -> fb_sdk_handle {
    catch_unwind(new_handle, std::ptr::null_mut())
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn destroy_handle_internal(h: i64) {
    fb_sdk_destroy(h as fb_sdk_handle);
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn init_internal(
    h: i64,
    addr: &str,
    client_id: &str,
    token: &str,
    heart_bt_int: u16,
    last_report_seq: u64,
    spi: Box<dyn fbsdk_rt::TraderSpi>,
) -> c_int {
    let hp = h as fb_sdk_handle;
    catch_unwind(
        std::panic::AssertUnwindSafe(|| -> c_int {
            if addr.is_empty() {
                return FB_ERR_NULL_HANDLE;
            }
            let config = fbsdk_rt::SdkConfig {
                client_id: client_id.to_string(),
                token: token.to_string(),
                heart_bt_int,
                last_report_seq,
            };
            let Some(shared) = get_handle(hp) else {
                return FB_ERR_NULL_HANDLE;
            };
            let mut inner = lock_inner(&shared);
            let r = {
                let api = match inner.api.as_mut() {
                    Some(a) => a,
                    None => return FB_ERR_ALREADY_INIT,
                };
                if api.has_started() {
                    return FB_ERR_ALREADY_INIT;
                }
                api.register_spi(spi);
                let result = api.init(addr, config);
                inner.callback_thread = api.callback_thread_id();
                result
            };
            match r {
                Ok(()) => FB_OK,
                Err(e) => {
                    inner.last_error = e;
                    FB_ERR_SEND_FAILED
                }
            }
        }),
        FB_ERR_PANIC,
    )
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn join_internal(h: i64) {
    fb_sdk_join(h as fb_sdk_handle);
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_insert_internal(
    h: i64,
    m: fcp_proto::business::new_order_single::NewOrderSingle,
) -> c_int {
    with_api(h as fb_sdk_handle, |api| api.req_order_insert(m))
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_cancel_internal(
    h: i64,
    m: fcp_proto::business::order_cancel::OrderCancel,
) -> c_int {
    with_api(h as fb_sdk_handle, |api| api.req_order_cancel(m))
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_query_account_internal(h: i64, account_id: u32) -> c_int {
    with_api(h as fb_sdk_handle, |api| api.req_query_account(account_id))
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_query_position_internal(h: i64, account_id: u32, security_id: u32) -> c_int {
    with_api(h as fb_sdk_handle, |api| {
        api.req_query_position(account_id, security_id)
    })
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_query_order_internal(h: i64, cl_ord_id: u64) -> c_int {
    with_api(h as fb_sdk_handle, |api| api.req_query_order(cl_ord_id))
}

#[allow(dead_code)] // jni feature 关闭时未使用
pub(crate) fn req_query_trade_internal(h: i64, cl_ord_id: u64, exec_id: u64) -> c_int {
    with_api(h as fb_sdk_handle, |api| {
        api.req_query_trade(cl_ord_id, exec_id)
    })
}

/// 句柄 → API 引用的统一入口（空句柄/未初始化返回对应错误码）。
fn with_api(
    h: fb_sdk_handle,
    f: impl FnOnce(&fbsdk_rt::FbTraderApi) -> Result<(), String> + std::panic::UnwindSafe,
) -> c_int {
    catch_unwind(
        || -> c_int {
            let Some(shared) = get_handle(h) else {
                return FB_ERR_NULL_HANDLE;
            };
            let mut inner = lock_inner(&shared);
            let r = {
                let api = match inner.api.as_ref() {
                    Some(a) if a.is_initialized() => a,
                    _ => {
                        inner.last_error = "SDK 未初始化（先 fb_sdk_init）".into();
                        return FB_ERR_NOT_INITIALIZED;
                    }
                };
                f(api)
            };
            match r {
                Ok(()) => FB_OK,
                Err(e) => {
                    inner.last_error = e;
                    FB_ERR_SEND_FAILED
                }
            }
        },
        FB_ERR_PANIC,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fcp_proto::session::logon_rsp::LogonRsp;
    use fcp_proto::types::SessionStatus;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    fn empty_spi(user_data: *mut std::ffi::c_void) -> fb_sdk_spi_t {
        fb_sdk_spi_t {
            user_data,
            on_front_connected: None,
            on_disconnected: None,
            on_order_confirm: None,
            on_trade: None,
            on_cancel_reject: None,
            on_query_account_rsp: None,
            on_query_position_rsp: None,
            on_query_order_rsp: None,
            on_query_trade_rsp: None,
        }
    }

    fn init_handle(h: fb_sdk_handle, addr: &CStr, spi: &fb_sdk_spi_t) -> c_int {
        let client_id = c"ffi-test";
        let cfg = fb_sdk_config_t {
            client_id: client_id.as_ptr(),
            token: std::ptr::null(),
            last_report_seq: 0,
            heart_bt_int: 0,
            _pad: [0; 6],
        };
        fb_sdk_init(h, addr.as_ptr(), &cfg, spi)
    }

    extern "C" fn destroy_from_callback(user_data: *mut std::ffi::c_void) {
        fb_sdk_destroy(user_data as fb_sdk_handle);
    }

    #[test]
    fn last_error_roundtrip() {
        let h = fb_sdk_create();
        assert!(!h.is_null());

        // 无错误 → 空串
        let p = fb_sdk_last_error(h);
        let empty = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert_eq!(empty, "");

        // 未 init 的请求 → NOT_INITIALIZED + 可读的错误描述
        let rc = fb_sdk_req_query_account(h, 0);
        assert_eq!(rc, FB_ERR_NOT_INITIALIZED);
        let p = fb_sdk_last_error(h);
        let msg = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert!(msg.contains("init"), "unexpected last_error: {msg}");

        // NULL 句柄 → 空串
        let p = fb_sdk_last_error(std::ptr::null_mut());
        let empty = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert_eq!(empty, "");

        fb_sdk_destroy(h);
    }

    #[test]
    fn destroy_is_idempotent_and_invalidates_handle() {
        let h = fb_sdk_create();
        assert!(!h.is_null());
        fb_sdk_destroy(h);
        fb_sdk_destroy(h);
        assert_eq!(fb_sdk_req_query_account(h, 0), FB_ERR_NULL_HANDLE);
        let p = fb_sdk_last_error(h);
        assert_eq!(unsafe { CStr::from_ptr(p) }.to_str().unwrap(), "");
    }

    #[test]
    fn concurrent_calls_and_destroy_are_coordinated() {
        let h = fb_sdk_create() as usize;
        assert_ne!(h, 0);
        let callers: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..1_000 {
                        let rc = fb_sdk_req_query_account(h as fb_sdk_handle, 0);
                        assert!(matches!(rc, FB_ERR_NOT_INITIALIZED | FB_ERR_NULL_HANDLE));
                    }
                })
            })
            .collect();
        std::thread::yield_now();
        fb_sdk_destroy(h as fb_sdk_handle);
        for caller in callers {
            caller.join().unwrap();
        }
        assert_eq!(
            fb_sdk_req_query_account(h as fb_sdk_handle, 0),
            FB_ERR_NULL_HANDLE
        );
    }

    #[test]
    fn join_makes_initialized_handle_one_shot() {
        let h = fb_sdk_create();
        let addr = c"127.0.0.1:1";
        let spi = empty_spi(std::ptr::null_mut());
        assert_eq!(init_handle(h, addr, &spi), FB_OK);
        fb_sdk_join(h);
        assert_eq!(init_handle(h, addr, &spi), FB_ERR_ALREADY_INIT);
        fb_sdk_destroy(h);
    }

    #[test]
    fn destroy_from_callback_thread_does_not_deadlock() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std::ffi::CString::new(listener.local_addr().unwrap().to_string()).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 256];
            let _ = stream.read(&mut buf);
            let rsp = LogonRsp {
                session_status: SessionStatus::SUCCESS,
                trade_date: 20261102,
                heart_bt_int: 5,
                account_bindings: Vec::new(),
                text: None,
            };
            let mut out = Vec::new();
            fcp_proto::encode_tlv_frame(0x0047, &rsp, &mut out, false);
            stream.write_all(&out).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });

        let h = fb_sdk_create();
        let mut spi = empty_spi(h);
        spi.on_front_connected = Some(destroy_from_callback);
        assert_eq!(init_handle(h, &addr, &spi), FB_OK);

        let deadline = Instant::now() + Duration::from_secs(2);
        while fb_sdk_req_query_account(h, 0) != FB_ERR_NULL_HANDLE {
            assert!(Instant::now() < deadline, "callback destroy timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();
    }
}
