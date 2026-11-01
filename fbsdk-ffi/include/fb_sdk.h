/*
 * fb_sdk.h — FB-SDK C ABI 头文件
 *
 * 与 Rust fbsdk-ffi crate 的 #[repr(C)] POD 结构一一对应。
 * Rust 侧 tests/layout.rs 中的静态断言与此文件的 FB_SDK_STATIC_ASSERT 互为对拍。
 */
#ifndef FB_SDK_H
#define FB_SDK_H

#include <stdint.h>
#include <stddef.h>

/* 静态断言：C11 用 _Static_assert；C++ 用标准 static_assert
 *（_Static_assert 非 C++ 关键字，g++ 直接报错，clang 当扩展放行不可依赖）。 */
#ifdef __cplusplus
#define FB_SDK_STATIC_ASSERT(cond, msg) static_assert(cond, msg)
#else
#define FB_SDK_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ---- ABI 版本 ---- */
/* 历史：1=初版 2=增加查询应答回调 3=fb_sdk_init 增加 fb_sdk_config_t */
#define FB_SDK_ABI_VERSION 3

/* ---- 错误码 ---- */
#define FB_OK                   0
#define FB_ERR_NULL_HANDLE     -1
#define FB_ERR_NOT_INITIALIZED -2
#define FB_ERR_ALREADY_INIT    -3
#define FB_ERR_SEND_FAILED     -4
#define FB_ERR_PANIC          -99

/* ---- 句柄 ---- */
/* ABI 形态为 void*，但仅是不透明令牌；调用方不得解引用或做指针运算。 */
typedef void* fb_sdk_handle;

/* ---- 会话配置 ---- */
typedef struct fb_sdk_config {
    const char *client_id;      /* 实例标识（UTF-8 NUL 结尾，不可为空） */
    const char *token;          /* 认证凭据（NULL/空串 = 匿名，不携带） */
    uint64_t    last_report_seq;/* 断线恢复：上次连续收到的最大回报序号 */
    uint16_t    heart_bt_int;   /* 建议心跳秒数（0 = 使用柜台协商值） */
    uint8_t     _pad[6];
} fb_sdk_config_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_sdk_config_t) == 32, "fb_sdk_config_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_sdk_config_t, last_report_seq) == 16, "fb_sdk_config_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_sdk_config_t, heart_bt_int) == 24, "fb_sdk_config_t ABI");

/* ---- POD 消息结构（与 Rust #[repr(C)] 一致）---- */

typedef struct fb_decimal {
    int64_t  mantissa;
    int8_t   scale;
    uint8_t  _pad[7];
} fb_decimal_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_decimal_t) == 16, "fb_decimal_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_decimal_t, scale) == 8, "fb_decimal_t ABI");

typedef struct fb_new_order {
    uint64_t      seq_num;      /* 请求通道序号（SDK 自动分配，填 0） */
    uint64_t      cl_ord_id;
    int64_t       order_qty;
    fb_decimal_t  price;
    uint32_t      security_id;
    uint32_t      account_id;
    uint8_t       market;       /* 1=SSE 2=SZSE */
    uint8_t       side;         /* 1=Buy 2=Sell */
    uint8_t       ord_type;
    uint8_t       has_tif;
    uint8_t       time_in_force;
    uint8_t       _reserved[6];
} fb_new_order_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_new_order_t) == 64, "fb_new_order_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_new_order_t, price) == 24, "fb_new_order_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_new_order_t, security_id) == 40, "fb_new_order_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_new_order_t, market) == 48, "fb_new_order_t ABI");

typedef struct fb_confirm {
    uint64_t seq_num;
    int64_t  transact_time;   /* UTC ns */
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;  /* 0=absent */
    int64_t  order_qty;
    int64_t  leaves_qty;
    uint8_t  exec_type;       /* 0=confirm 4=cancel-confirm 8=reject */
    uint8_t  ord_status;
    uint8_t  market;
    uint8_t  side;
    uint8_t  has_rej_reason;
    uint16_t rej_reason;
    uint32_t security_id;
    uint8_t  _pad[4];
} fb_confirm_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_confirm_t) == 64, "fb_confirm_t ABI");

typedef struct fb_trade {
    uint64_t      seq_num;
    int64_t       transact_time;
    uint64_t      cl_ord_id;
    uint64_t      exec_id;
    int64_t       last_qty;
    int64_t       cum_qty;
    int64_t       leaves_qty;
    fb_decimal_t  last_px;
    uint32_t      security_id;
    uint8_t       market;
    uint8_t       side;
    uint8_t       ord_status; /* 1=partial 2=filled */
    uint8_t       _pad[1];
} fb_trade_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_trade_t) == 80, "fb_trade_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_trade_t, last_px) == 56, "fb_trade_t ABI");

typedef struct fb_cancel_reject {
    uint64_t seq_num;
    int64_t  transact_time;
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;
    uint16_t cxl_rej_reason;
    uint8_t  ord_status;
    uint8_t  market;
    uint32_t security_id;
    uint8_t  _pad[4];
} fb_cancel_reject_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_cancel_reject_t) == 48, "fb_cancel_reject_t ABI");

typedef struct fb_cancel {
    uint64_t seq_num;         /* 请求通道序号（SDK 自动分配，填 0） */
    uint64_t cl_ord_id;
    uint64_t orig_cl_ord_id;
    uint32_t security_id;
    uint32_t account_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  _pad[6];
} fb_cancel_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_cancel_t) == 40, "fb_cancel_t ABI");

/* ---- 查询应答 POD ---- */

typedef struct fb_account_rsp {
    uint16_t session_status;
    uint32_t account_id;
    uint8_t  market;
    uint8_t  is_last;
    fb_decimal_t available;
    fb_decimal_t frozen;
    fb_decimal_t total_equity;
    char     currency[16];
} fb_account_rsp_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_account_rsp_t) == 80, "fb_account_rsp_t ABI");
FB_SDK_STATIC_ASSERT(offsetof(fb_account_rsp_t, available) == 16, "fb_account_rsp_t ABI");

typedef struct fb_position_rsp {
    uint16_t session_status;
    uint32_t account_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  is_last;
    int64_t  total_qty;
    int64_t  leaves_qty;
    int64_t  frozen_qty;
    fb_decimal_t cost_price;
    uint8_t  has_market_px;
    fb_decimal_t market_px;
    uint8_t  has_pnl;
    fb_decimal_t pnl;
    uint8_t  _pad[4];
} fb_position_rsp_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_position_rsp_t) == 112, "fb_position_rsp_t ABI");

typedef struct fb_order_qry_rsp {
    uint16_t session_status;
    uint64_t cl_ord_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_status;
    uint8_t  is_last;
    fb_decimal_t price;
    int64_t  order_qty;
    int64_t  cum_qty;
    int64_t  leaves_qty;
    int64_t  transact_time;
} fb_order_qry_rsp_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_order_qry_rsp_t) == 72, "fb_order_qry_rsp_t ABI");

typedef struct fb_trade_qry_rsp {
    uint16_t session_status;
    uint64_t cl_ord_id;
    uint64_t exec_id;
    uint32_t security_id;
    uint8_t  market;
    uint8_t  side;
    uint8_t  ord_status;
    uint8_t  is_last;
    fb_decimal_t last_px;
    int64_t  last_qty;
    int64_t  transact_time;
} fb_trade_qry_rsp_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_trade_qry_rsp_t) == 64, "fb_trade_qry_rsp_t ABI");

/* ---- 回调表 ----
 * init 会复制表本身；函数指针及 user_data 指向的资源须保持有效，直到 join/destroy
 * 完成。若在当前回调内 destroy，则至少保持到该回调返回。 */
typedef struct fb_sdk_spi {
    void *user_data;
    void (*on_front_connected)(void *user_data);
    void (*on_disconnected)(void *user_data, const char *reason);
    void (*on_order_confirm)(void *user_data, const fb_confirm_t *confirm);
    void (*on_trade)(void *user_data, const fb_trade_t *trade);
    void (*on_cancel_reject)(void *user_data, const fb_cancel_reject_t *reject);
    void (*on_query_account_rsp)(void *user_data, const fb_account_rsp_t *rsp);
    void (*on_query_position_rsp)(void *user_data, const fb_position_rsp_t *rsp);
    void (*on_query_order_rsp)(void *user_data, const fb_order_qry_rsp_t *rsp);
    void (*on_query_trade_rsp)(void *user_data, const fb_trade_qry_rsp_t *rsp);
} fb_sdk_spi_t;
FB_SDK_STATIC_ASSERT(sizeof(fb_sdk_spi_t) == 80, "fb_sdk_spi_t ABI");

/* ---- API ---- */
uint32_t fb_sdk_abi_version(void);
fb_sdk_handle fb_sdk_create(void);
/* 停机并销毁句柄（重复调用同一已失效句柄为空操作）。通常会等待后台线程退出；
 * 若从 SPI 回调线程调用，则停机后把等待交给后台回收线程，当前回调返回后不再
 * 触发新回调。函数返回后句柄失效。 */
void fb_sdk_destroy(fb_sdk_handle h);
/* cfg 拷贝保存，调用返回后即可释放 */
int32_t fb_sdk_init(fb_sdk_handle h, const char *addr,
                    const fb_sdk_config_t *cfg, const fb_sdk_spi_t *spi);
/* 停止 SDK 并等待内部线程退出（主动关停；断线自动重连下不会因断线自然返回）。
 * 不可在回调线程上调用。 */
void fb_sdk_join(fb_sdk_handle h);
int32_t fb_sdk_req_order_insert(fb_sdk_handle h, const fb_new_order_t *order);
int32_t fb_sdk_req_order_cancel(fb_sdk_handle h, const fb_cancel_t *cancel);
int32_t fb_sdk_req_query_account(fb_sdk_handle h, uint32_t account_id);
int32_t fb_sdk_req_query_position(fb_sdk_handle h, uint32_t account_id, uint32_t security_id);
int32_t fb_sdk_req_query_order(fb_sdk_handle h, uint64_t cl_ord_id);
int32_t fb_sdk_req_query_trade(fb_sdk_handle h, uint64_t cl_ord_id, uint64_t exec_id);
/* 返回该句柄最近一次失败操作的描述（空串=无错误）。指针指向线程局部缓冲，
 * 有效期为同线程下一次调用本函数之前；需长期持有请自行拷贝。h 为 NULL 返回空串。 */
const char *fb_sdk_last_error(fb_sdk_handle h);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* FB_SDK_H */
