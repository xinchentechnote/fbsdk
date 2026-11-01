// fb_sdk.hpp — FB-SDK C++ CTP-like 包装层（header-only）
//
// 用法（与 CTP 同款生命周期）：
//   class MySpi : public fbsdk::TraderSpi { ... };
//   auto* api = fbsdk::FbTraderApi::Create();
//   MySpi spi;
//   api->RegisterSpi(&spi);
//   api->Init("127.0.0.1:9100");
//   api->ReqOrderInsert(order);
//   api->Join();
//   api->Release();
//
// 线程契约：Spi 回调在 SDK 专用回调线程触发；当前同一 FbTraderApi 实例的
// C ABI 会协调同一句柄上的并发调用；C++ 对象自身的 Release/delete 仍须与成员调用串行化。
// TraderSpi 抛出的异常会在回调跳板捕获并写入 stderr，不会越过 C/Rust ABI。

#pragma once
#include "fb_sdk.h"
#include <cmath>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <exception>
#include <new>

namespace fbsdk {

// ---- 业务数据结构（值语义，直接映射 POD）----

struct FbDecimal {
    int64_t mantissa = 0;
    int8_t  scale = 0;
    /// 定点值转 double：价格 = mantissa × 10^scale
    double to_double() const {
        return static_cast<double>(mantissa) * std::pow(10.0, static_cast<double>(scale));
    }
};

struct FbOrderField {
    uint64_t seq_num = 0;      // SDK 自动分配（填 0）
    uint64_t cl_ord_id = 0;    // 调用方订单号，用于回报/查询关联
    int64_t  order_qty = 0;
    FbDecimal price{};
    uint32_t security_id = 0;
    uint32_t account_id = 0;   // 0 = 会话主账户
    uint8_t  market = 1;       // 1=SSE 2=SZSE
    uint8_t  side = 1;         // 1=Buy 2=Sell
    uint8_t  ord_type = 1;     // 1=Limit
    bool     has_tif = false;
    uint8_t  time_in_force = 0;
};

struct FbCancelField {
    uint64_t seq_num = 0;      // SDK 自动分配（填 0）
    uint64_t cl_ord_id = 0;
    uint64_t orig_cl_ord_id = 0;
    uint32_t security_id = 0;
    uint32_t account_id = 0;
    uint8_t  market = 1;
    uint8_t  side = 1;
};

// ---- SPI（用户继承并覆写关心的回调）----

class TraderSpi {
public:
    virtual ~TraderSpi() = default;
    virtual void OnFrontConnected() {}
    virtual void OnFrontDisconnected(const char* /*reason*/) {}
    virtual void OnOrderConfirm(const fb_confirm_t& /*confirm*/) {}
    virtual void OnTrade(const fb_trade_t& /*trade*/) {}
    virtual void OnCancelReject(const fb_cancel_reject_t& /*reject*/) {}
    virtual void OnQueryAccountRsp(const fb_account_rsp_t& /*rsp*/, bool /*is_last*/) {}
    virtual void OnQueryPositionRsp(const fb_position_rsp_t& /*rsp*/, bool /*is_last*/) {}
    virtual void OnQueryOrderRsp(const fb_order_qry_rsp_t& /*rsp*/, bool /*is_last*/) {}
    virtual void OnQueryTradeRsp(const fb_trade_qry_rsp_t& /*rsp*/, bool /*is_last*/) {}
};

// ---- API ----

/// 会话配置（Init 时拷贝入 SDK）。
struct FbConfig {
    const char* client_id = "";    // 实例标识（必填）
    const char* token = "";        // 认证凭据（空 = 匿名，不携带）
    uint64_t last_report_seq = 0;  // 断线恢复：上次连续收到的最大回报序号
    uint16_t heart_bt_int = 0;     // 建议心跳秒数（0 = 柜台协商）
};

class FbTraderApi {
public:
    /// 创建实例（CTP 同款静态 Create；用完 Release）。
    static FbTraderApi* Create() {
        auto* api = new (std::nothrow) FbTraderApi();
        if (!api) return nullptr;
        api->handle_ = fb_sdk_create();
        if (!api->handle_) {
            delete api;
            return nullptr;
        }
        return api;
    }

    /// 销毁实例（CTP 同款）。Release 会停机；非回调线程调用时等待内部线程退出。
    void Release() {
        if (handle_) {
            fb_sdk_destroy(handle_);
            handle_ = nullptr;
        }
        delete this;
    }

    /// 注册回调（Init 之前）。生命周期：调用方持有，Release 前必须有效。
    void RegisterSpi(TraderSpi* spi) { spi_ = spi; }

    /// 启动（连接 → Logon → 交易循环）。立即返回，连接结果经回调通知。
    int Init(const char* addr, const FbConfig& cfg = {}) {
        c_spi_.user_data = this;
        c_spi_.on_front_connected = &FbTraderApi::tramp_connected;
        c_spi_.on_disconnected = &FbTraderApi::tramp_disconnected;
        c_spi_.on_order_confirm = &FbTraderApi::tramp_confirm;
        c_spi_.on_trade = &FbTraderApi::tramp_trade;
        c_spi_.on_cancel_reject = &FbTraderApi::tramp_cancel_reject;
        c_spi_.on_query_account_rsp = &FbTraderApi::tramp_qry_account;
        c_spi_.on_query_position_rsp = &FbTraderApi::tramp_qry_position;
        c_spi_.on_query_order_rsp = &FbTraderApi::tramp_qry_order;
        c_spi_.on_query_trade_rsp = &FbTraderApi::tramp_qry_trade;
        fb_sdk_config_t c{};
        c.client_id = cfg.client_id;
        c.token = cfg.token;
        c.last_report_seq = cfg.last_report_seq;
        c.heart_bt_int = cfg.heart_bt_int;
        return fb_sdk_init(handle_, addr, &c, &c_spi_);
    }

    /// 停止 SDK 并等待内部线程退出（主动关停；断线自动重连下不会因断线
    /// 自然返回）。不可在回调线程上调用。
    void Join() { fb_sdk_join(handle_); }

    /// 报单。
    int ReqOrderInsert(const FbOrderField& f) {
        fb_new_order_t o{};
        o.seq_num = f.seq_num;
        o.cl_ord_id = f.cl_ord_id;
        o.order_qty = f.order_qty;
        o.price.mantissa = f.price.mantissa;
        o.price.scale = f.price.scale;
        o.security_id = f.security_id;
        o.account_id = f.account_id;
        o.market = f.market;
        o.side = f.side;
        o.ord_type = f.ord_type;
        o.has_tif = f.has_tif ? 1 : 0;
        o.time_in_force = f.time_in_force;
        return fb_sdk_req_order_insert(handle_, &o);
    }

    /// 撤单。
    int ReqOrderCancel(const FbCancelField& f) {
        fb_cancel_t c{};
        c.seq_num = f.seq_num;
        c.cl_ord_id = f.cl_ord_id;
        c.orig_cl_ord_id = f.orig_cl_ord_id;
        c.security_id = f.security_id;
        c.account_id = f.account_id;
        c.market = f.market;
        c.side = f.side;
        return fb_sdk_req_order_cancel(handle_, &c);
    }

    int ReqQueryAccount(uint32_t account_id) { return fb_sdk_req_query_account(handle_, account_id); }
    int ReqQueryPosition(uint32_t account_id, uint32_t security_id) {
        return fb_sdk_req_query_position(handle_, account_id, security_id);
    }
    int ReqQueryOrder(uint64_t cl_ord_id) { return fb_sdk_req_query_order(handle_, cl_ord_id); }
    int ReqQueryTrade(uint64_t cl_ord_id, uint64_t exec_id) {
        return fb_sdk_req_query_trade(handle_, cl_ord_id, exec_id);
    }

private:
    FbTraderApi() = default;
    FbTraderApi(const FbTraderApi&) = delete;
    FbTraderApi& operator=(const FbTraderApi&) = delete;

    template <typename F>
    static void invoke_callback(const char* name, F&& callback) noexcept {
        try {
            callback();
        } catch (const std::exception& e) {
            std::fprintf(stderr, "fbsdk: %s callback threw: %s\n", name, e.what());
        } catch (...) {
            std::fprintf(stderr, "fbsdk: %s callback threw an unknown exception\n", name);
        }
    }

    // ---- C 回调跳板（user_data = this；异常不得越过 C ABI）----
    static void tramp_connected(void* ud) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnFrontConnected", [self] {
            if (self->spi_) self->spi_->OnFrontConnected();
        });
    }
    static void tramp_disconnected(void* ud, const char* reason) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnFrontDisconnected", [self, reason] {
            if (self->spi_) self->spi_->OnFrontDisconnected(reason);
        });
    }
    static void tramp_confirm(void* ud, const fb_confirm_t* c) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnOrderConfirm", [self, c] {
            if (self->spi_) self->spi_->OnOrderConfirm(*c);
        });
    }
    static void tramp_trade(void* ud, const fb_trade_t* t) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnTrade", [self, t] {
            if (self->spi_) self->spi_->OnTrade(*t);
        });
    }
    static void tramp_cancel_reject(void* ud, const fb_cancel_reject_t* r) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnCancelReject", [self, r] {
            if (self->spi_) self->spi_->OnCancelReject(*r);
        });
    }
    static void tramp_qry_account(void* ud, const fb_account_rsp_t* r) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnQueryAccountRsp", [self, r] {
            if (self->spi_) self->spi_->OnQueryAccountRsp(*r, r->is_last != 0);
        });
    }
    static void tramp_qry_position(void* ud, const fb_position_rsp_t* r) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnQueryPositionRsp", [self, r] {
            if (self->spi_) self->spi_->OnQueryPositionRsp(*r, r->is_last != 0);
        });
    }
    static void tramp_qry_order(void* ud, const fb_order_qry_rsp_t* r) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnQueryOrderRsp", [self, r] {
            if (self->spi_) self->spi_->OnQueryOrderRsp(*r, r->is_last != 0);
        });
    }
    static void tramp_qry_trade(void* ud, const fb_trade_qry_rsp_t* r) noexcept {
        auto* self = static_cast<FbTraderApi*>(ud);
        invoke_callback("OnQueryTradeRsp", [self, r] {
            if (self->spi_) self->spi_->OnQueryTradeRsp(*r, r->is_last != 0);
        });
    }

    fb_sdk_handle handle_ = nullptr;
    TraderSpi* spi_ = nullptr;
    fb_sdk_spi_t c_spi_{};
};

} // namespace fbsdk
