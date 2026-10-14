// C++ demo：CTP-like 用法示例（编译验证 + 逻辑演示）。
//
// 编译（仓库根目录）：
//   cargo build --release -p fbsdk-ffi
//   clang++ -std=c++17 -Wall fbsdk-ffi/examples/cpp_demo.cpp \
//       -I fbsdk-ffi/include -L target/release -lfbsdk_ffi -o cpp_demo
//   ./cpp_demo 127.0.0.1:9100
//
// 运行需要柜台（或模拟柜台）监听在指定地址。

#include "fb_sdk.hpp"
#include <cstdio>
#include <cstring>

using namespace fbsdk;

class DemoSpi : public TraderSpi {
public:
    void OnFrontConnected() override { std::printf("[connected]\n"); }
    void OnFrontDisconnected(const char* reason) override {
        std::printf("[disconnected] %s\n", reason);
    }
    void OnOrderConfirm(const fb_confirm_t& c) override {
        std::printf("[confirm] cl_ord_id=%llu exec_type=%u status=%u\n",
                    static_cast<unsigned long long>(c.cl_ord_id),
                    c.exec_type, c.ord_status);
    }
    void OnTrade(const fb_trade_t& t) override {
        FbDecimal px{t.last_px.mantissa, t.last_px.scale};
        std::printf("[trade] cl_ord_id=%llu qty=%lld px=%.4f\n",
                    static_cast<unsigned long long>(t.cl_ord_id),
                    static_cast<long long>(t.last_qty), px.to_double());
    }
    void OnCancelReject(const fb_cancel_reject_t& r) override {
        std::printf("[cancel-reject] reason=%u\n", r.cxl_rej_reason);
    }
    void OnQueryPositionRsp(const fb_position_rsp_t& rsp, bool is_last) override {
        std::printf("[position] sec=%u qty=%lld is_last=%d\n",
                    rsp.security_id, static_cast<long long>(rsp.total_qty), is_last ? 1 : 0);
    }
};

int main(int argc, char** argv) {
    const char* addr = argc > 1 ? argv[1] : "127.0.0.1:9100";

    auto* api = FbTraderApi::Create();
    if (!api) {
        std::fprintf(stderr, "create 失败\n");
        return 1;
    }
    std::printf("ABI version: %u\n", fb_sdk_abi_version());

    DemoSpi spi;
    api->RegisterSpi(&spi);

    fbsdk::FbConfig cfg;
    cfg.client_id = "cpp-demo";
    cfg.token = ""; // 柜台启用认证时填写
    if (api->Init(addr, cfg) != FB_OK) {
        std::fprintf(stderr, "init 失败: %s\n", fb_sdk_last_error(nullptr));
        api->Release();
        return 1;
    }

    // 报单（CTP 风格：字段结构体 + Req 调用）
    FbOrderField order{};
    order.seq_num = 1;
    order.cl_ord_id = 100000001;
    order.order_qty = 100;
    order.price = FbDecimal{170055, -2}; // 1700.55
    order.security_id = 600519;
    order.market = 1; // SSE
    order.side = 1;   // Buy
    order.ord_type = 1;
    api->ReqOrderInsert(order);

    api->Join();
    api->Release();
    return 0;
}
