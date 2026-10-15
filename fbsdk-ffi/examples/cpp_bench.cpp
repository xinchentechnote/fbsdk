// C++ 接入层基准：请求提交 / 下单回路 / 回报洪泛（与 Rust fbsdk-rt、Java JMH 基准一一对应）。
//
// 编译运行（仓库根目录）：./scripts/bench_cpp.sh
//   等价于：cargo build --release -p fbsdk-ffi 之后
//   c++ -std=c++17 -Wall -O2 fbsdk-ffi/examples/cpp_bench.cpp
//       -I fbsdk-ffi/include -L target/release -lfbsdk_ffi -o target/cpp_bench
// （注意 // 注释行尾不能有反斜杠——行拼接发生在注释处理之前，会触发 -Wcomment）
//
// 回报模板帧 fixture 与 Java 侧共享同一来源（gen_report_fixture 生成）：
// mock 柜台运行时补丁 seq 字节驱动真实回报回调路径；setup 自校验覆盖模板漂移
// （fcp tag 升级后须运行 cargo run -p fbsdk-ffi --example gen_report_fixture 重新生成）。

#include "fb_sdk.hpp"

#include <arpa/inet.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

namespace {

constexpr int kBatch = 128;          // 每样本批量：摊薄调度噪声
constexpr int kSamples = 9;
constexpr int kWarmupMs = 300;       // 预热时长：socket 窗口/线程调度进稳态
constexpr int kWaitSeconds = 10;

// ---- OrderConfirm 模板帧 fixture（86 字节，seq_num=1，gen_report_fixture 生成）----
const unsigned char kTemplate[] = {
    0xE5, 0xF1, 0x01, 0x00, 0x42, 0x00, 0x4A, 0x00, 0x00, 0x00, 0x12, 0x00,
    0x83, 0x02, 0x40, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x2A, 0x36, 0xFE, 0x9C, 0x97, 0x17, 0x01, 0xE1,
    0xF5, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xC7, 0x29, 0x09, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
};
constexpr size_t kTemplateLen = sizeof(kTemplate);
constexpr size_t kSeqOffset = 22;    // 模板中 seq_num（u64 LE）帧内偏移
constexpr size_t kHeaderSize = 12;   // flexbin 协议头
constexpr uint16_t kFlagCrc = 0x0008;

static_assert(kTemplateLen == 86, "fixture 尺寸与生成器输出不一致");

// ---------------------------------------------------------------- mock 柜台

void PatchSeq(unsigned char* frame, size_t off, uint64_t seq) {
    for (size_t i = 0; i < 8; i++) {
        frame[off + kSeqOffset + i] = static_cast<unsigned char>(seq >> (8 * i));
    }
}

bool SendAll(int fd, const unsigned char* data, size_t len) {
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = ::send(fd, data + sent, len - sent, MSG_NOSIGNAL);
        if (n <= 0) return false;
        sent += static_cast<size_t>(n);
    }
    return true;
}

class MockExchange {
public:
    enum class Mode { kDiscard, kEchoConfirm, kFlood };

    explicit MockExchange(Mode mode) : mode_(mode) {}

    ~MockExchange() { Stop(); }

    int Start() {
        listener_ = ::socket(AF_INET, SOCK_STREAM, 0);
        int reuse = 1;
        ::setsockopt(listener_, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));
        sockaddr_in addr{};
        addr.sin_family = AF_INET;
        addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        addr.sin_port = 0;
        if (::bind(listener_, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0 ||
            ::listen(listener_, 1) != 0) {
            std::perror("mock bind/listen");
            ::close(listener_);
            listener_ = -1;
            return -1;
        }
        socklen_t len = sizeof(addr);
        ::getsockname(listener_, reinterpret_cast<sockaddr*>(&addr), &len);
        thread_ = std::thread([this] { Serve(); });
        return ntohs(addr.sin_port);
    }

    void Stop() {
        if (thread_.joinable()) {
            // 先 shutdown 再 close：Linux 上 close 不保证唤醒阻塞在 accept() 的
            // 线程（macOS 会）；shutdown 对未 accept 的监听套接字返回 ENOTCONN，
            // 无害。正常路径下服务线程已因对端断开自行退出，此处只是兜底。
            ::shutdown(listener_, SHUT_RDWR);
            ::close(listener_);
            listener_ = -1;
            thread_.join();
        }
    }

private:
    void Serve() {
        int conn = ::accept(listener_, nullptr, nullptr);
        if (conn < 0) return;
        int nodelay = 1;
        ::setsockopt(conn, IPPROTO_TCP, TCP_NODELAY, &nodelay, sizeof(nodelay));
        switch (mode_) {
            case Mode::kDiscard: Discard(conn); break;
            case Mode::kEchoConfirm: EchoConfirm(conn); break;
            case Mode::kFlood: Flood(conn); break;
        }
        ::close(conn);
    }

    static void Discard(int conn) {
        unsigned char buf[8192];
        while (::recv(conn, buf, sizeof(buf), 0) > 0) {
        }
    }

    void EchoConfirm(int conn) {
        std::vector<unsigned char> buf(64 * 1024);
        std::vector<unsigned char> out(64 * 1024);
        size_t len = 0;
        size_t out_len = 0;
        uint64_t seq = 0;
        while (true) {
            // 消化缓冲内完整帧（12B 头定界），确认帧攒批落 socket
            while (len >= kHeaderSize) {
                uint16_t flags = static_cast<uint16_t>(buf[10] | (buf[11] << 8));
                uint32_t body = 0;
                std::memcpy(&body, &buf[6], 4);
                size_t total = kHeaderSize + body + ((flags & kFlagCrc) ? 4 : 0);
                if (len < total) break;
                if (out_len + kTemplateLen > out.size()) {
                    if (!SendAll(conn, out.data(), out_len)) return;
                    out_len = 0;
                }
                std::memcpy(out.data() + out_len, kTemplate, kTemplateLen);
                PatchSeq(out.data(), out_len, ++seq);
                out_len += kTemplateLen;
                len -= total;
                std::memmove(buf.data(), buf.data() + total, len);
            }
            if (out_len > 0) {
                if (!SendAll(conn, out.data(), out_len)) return;
                out_len = 0;
            }
            ssize_t n = ::recv(conn, buf.data() + len, buf.size() - len, 0);
            if (n <= 0) return;
            len += static_cast<size_t>(n);
        }
    }

    static void Flood(int conn) {
        std::vector<unsigned char> batch(32 * 1024);
        uint64_t seq = 0;
        size_t len = 0;
        while (true) {
            if (len + kTemplateLen > batch.size()) {
                if (!SendAll(conn, batch.data(), len)) return;
                len = 0;
            }
            std::memcpy(batch.data() + len, kTemplate, kTemplateLen);
            PatchSeq(batch.data(), len, ++seq);
            len += kTemplateLen;
        }
    }

    Mode mode_;
    int listener_ = -1;
    std::thread thread_;
};

// ---------------------------------------------------------------- SPI 计数桩

class CountingSpi : public fbsdk::TraderSpi {
public:
    std::atomic<bool> connected{false};
    std::atomic<uint64_t> confirms{0};

    void OnFrontConnected() override { connected.store(true, std::memory_order_release); }
    void OnOrderConfirm(const fb_confirm_t&) override {
        confirms.fetch_add(1, std::memory_order_acq_rel);
    }
};

// ---------------------------------------------------------------- 会话脚手架

struct Session {
    MockExchange mock;
    CountingSpi spi;
    fbsdk::FbTraderApi* api = nullptr;

    explicit Session(MockExchange::Mode mode) : mock(mode) {}

    void Setup() {
        int port = mock.Start();
        api = fbsdk::FbTraderApi::Create();
        api->RegisterSpi(&spi);
        fbsdk::FbConfig cfg;
        cfg.client_id = "cpp-bench";
        cfg.heart_bt_int = 30;  // 活性超时 180s，短时基准内不因空闲断连
        if (api->Init(("127.0.0.1:" + std::to_string(port)).c_str(), cfg) != FB_OK) {
            std::fprintf(stderr, "init failed\n");
            std::exit(1);
        }
        WaitUntil(spi.connected, true);
    }

    void Teardown() {
        api->Join();
        api->Release();
    }

    template <typename T>
    static void WaitUntil(const std::atomic<T>& value, T target) {
        auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(kWaitSeconds);
        // 纯自旋（与 Java 侧 onSpinWait 一致）：yield 的唤醒延迟会污染回路时延
        while (value.load(std::memory_order_acquire) < target) {
            if (std::chrono::steady_clock::now() > deadline) {
                std::fprintf(stderr, "bench wait timed out\n");
                std::exit(1);
            }
        }
    }

    static fbsdk::FbOrderField SampleOrder(uint64_t cl_ord_id) {
        fbsdk::FbOrderField o{};
        o.cl_ord_id = cl_ord_id;
        o.order_qty = 100;
        o.price = fbsdk::FbDecimal{170055, -2};  // 1700.55
        o.security_id = 600519;
        o.market = 1;  // SSE
        o.side = 1;    // Buy
        o.ord_type = 1;
        return o;
    }
};

// ---------------------------------------------------------------- 计时 harness

/// 批量计时：预热后取 kSamples 个样本（每样本 batch 次 op），报告 min/中位/均值。
template <typename Fn>
void Bench(const char* name, Fn&& fn) {
    using clock = std::chrono::steady_clock;
    std::vector<double> us_per_op;
    auto warmup_end = clock::now() + std::chrono::milliseconds(kWarmupMs);
    for (int i = 0;; i++) {
        auto t0 = clock::now();
        fn(kBatch);
        double ns = std::chrono::duration_cast<std::chrono::nanoseconds>(clock::now() - t0).count();
        if (clock::now() >= warmup_end && i >= 3) {
            us_per_op.push_back(ns / (kBatch * 1000.0));
        }
        if (static_cast<int>(us_per_op.size()) >= kSamples) break;
    }
    std::sort(us_per_op.begin(), us_per_op.end());
    double sum = 0;
    for (double v : us_per_op) sum += v;
    std::printf("  %-28s min %8.3f  median %8.3f  mean %8.3f  us/op  (batch=%d, samples=%d)\n",
                name, us_per_op.front(), us_per_op[us_per_op.size() / 2], sum / us_per_op.size(),
                kBatch, kSamples);
}

void BenchReqPath() {
    std::puts("bench/req_order_insert  (mock 只吞字节，JNI/C-ABI 下行 → 请求通道 → 写线程)");
    Session s(MockExchange::Mode::kDiscard);
    s.Setup();
    s.api->ReqOrderInsert(Session::SampleOrder(1));  // 预热
    uint64_t cl_ord_id = 0;
    Bench("req_order_insert", [&](int batch) {
        for (int i = 0; i < batch; i++) {
            s.api->ReqOrderInsert(Session::SampleOrder(++cl_ord_id));
        }
    });
    s.Teardown();
}

void BenchRoundtrip() {
    std::puts("bench/order_roundtrip  (提交 → 线上 → 解码 → 序号跟踪 → C 回调)");
    Session s(MockExchange::Mode::kEchoConfirm);
    s.Setup();
    s.api->ReqOrderInsert(Session::SampleOrder(1));
    Session::WaitUntil(s.spi.confirms, static_cast<uint64_t>(1));  // fixture 自校验
    uint64_t cl_ord_id = 0;
    Bench("order_roundtrip", [&](int batch) {
        uint64_t base = s.spi.confirms.load(std::memory_order_acquire);
        for (int i = 0; i < batch; i++) {
            s.api->ReqOrderInsert(Session::SampleOrder(++cl_ord_id));
        }
        Session::WaitUntil(s.spi.confirms, base + static_cast<uint64_t>(batch));
    });
    s.Teardown();
}

void BenchReportFlood() {
    std::puts("bench/report_flood  (mock 满速推送，纯接收路径：解码 + 序号跟踪 + C 回调)");
    Session s(MockExchange::Mode::kFlood);
    s.Setup();
    Session::WaitUntil(s.spi.confirms, static_cast<uint64_t>(1000));  // fixture 自校验 + 管线预热
    Bench("report_flood", [&](int batch) {
        uint64_t base = s.spi.confirms.load(std::memory_order_acquire);
        Session::WaitUntil(s.spi.confirms, base + static_cast<uint64_t>(batch));
    });
    s.Teardown();
}

}  // namespace

int main() {
    std::signal(SIGPIPE, SIG_IGN);  // mock 写已关闭 socket 时忽略（以 EPIPE 返回）
    std::printf("FB-SDK C++ 接入基准  (ABI v%u, %d 批量/样本, %d 样本)\n",
                fb_sdk_abi_version(), kBatch, kSamples);
    BenchReqPath();
    BenchRoundtrip();
    BenchReportFlood();
    return 0;
}
