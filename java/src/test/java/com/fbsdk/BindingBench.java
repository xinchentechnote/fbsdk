package com.fbsdk;

import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Level;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OperationsPerInvocation;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.Setup;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.TearDown;
import org.openjdk.jmh.annotations.Warmup;

import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Java 绑定层基准（JMH）：JNI 桥在请求提交/回报回调两个方向上的开销，
 * 以及经真实 socket + SDK 三线程模型的端到端管线吞吐。
 *
 * <p>运行（仓库根目录构建好 jni cdylib 后）：
 * <pre>
 *   cargo build --release -p fbsdk-ffi --features jni
 *   ./scripts/bench_java.sh                # 全部基准
 *   ./scripts/bench_java.sh req            # 按名过滤（JMH 正则）
 * </pre>
 *
 * <p>注解放在各 @State 内嵌类上（JMH 不继承外层类注解）。
 * <p>三个基准与 Rust 侧 {@code fbsdk-rt/benches/pipeline.rs} 的 e2e 组一一对应，
 * 差值即 Java 绑定层（JNI 下行 + JNI 上行回调）附加成本。
 */
public class BindingBench {

    /** 批量大小：摊薄线程调度噪声，经 @OperationsPerInvocation 换算为单笔耗时 */
    static final int BATCH = 128;

    /** 等待回报的截止时间（本地回环下远超实际需要；超时说明管线断死） */
    private static final long WAIT_SECONDS = 10;

    /** 回调计数桩（仅计数，字段解包成本在真实策略里才有意义） */
    static final class CountingSpi implements TraderSpi {
        final AtomicBoolean connected = new AtomicBoolean(false);
        final AtomicLong confirms = new AtomicLong(0);

        @Override
        public void onFrontConnected() {
            connected.set(true);
        }

        @Override
        public void onFrontDisconnected(String reason) {}

        @Override
        public void onOrderConfirm(long seqNum, long transactTime, long clOrdId,
                                   long origClOrdId, long orderQty, long leavesQty,
                                   long cumQty, int execType, int ordStatus,
                                   int securityId, int market, int side,
                                   int rejReason, boolean hasRej) {
            confirms.incrementAndGet();
        }

        @Override
        public void onTrade(long seqNum, long transactTime, long clOrdId, long execId,
                            long lastQty, long cumQty, long leavesQty,
                            long lastPxMantissa, int lastPxScale,
                            int securityId, int market, int side, int ordStatus) {}

        @Override
        public void onCancelReject(long seqNum, long transactTime, long clOrdId,
                                   long origClOrdId, int cxlRejReason, int ordStatus,
                                   int market, int securityId) {}

        @Override
        public void onQueryAccountRsp(int sessionStatus, int accountId, int market,
                                      long availableMantissa, int availableScale,
                                      long frozenMantissa, int frozenScale,
                                      long totalEquityMantissa, int totalEquityScale,
                                      String currency, boolean isLast) {}

        @Override
        public void onQueryPositionRsp(int sessionStatus, int accountId, int securityId,
                                       int market, long totalQty, long leavesQty,
                                       long frozenQty, long costPriceMantissa,
                                       int costPriceScale, boolean hasMarketPx,
                                       long marketPxMantissa, int marketPxScale,
                                       boolean hasPnl, long pnlMantissa, int pnlScale,
                                       boolean isLast) {}

        @Override
        public void onQueryOrderRsp(int sessionStatus, long clOrdId, int securityId,
                                    int market, int side, int ordStatus,
                                    long priceMantissa, int priceScale,
                                    long orderQty, long cumQty, long leavesQty,
                                    long transactTime, boolean isLast) {}

        @Override
        public void onQueryTradeRsp(int sessionStatus, long clOrdId, long execId,
                                    int securityId, int market, int side,
                                    long lastPxMantissa, int lastPxScale,
                                    long lastQty, long transactTime, boolean isLast) {}
    }

    /** 轮询等待条件成立（带截止时间；基准不允许无限自旋）。 */
    private static void waitUntil(AtomicLong value, long target) {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(WAIT_SECONDS);
        while (value.get() < target) {
            if (System.nanoTime() > deadline) {
                throw new IllegalStateException(
                        "等待回报超时：expect>=" + target + ", actual=" + value.get());
            }
            Thread.onSpinWait();
        }
    }

    private static void waitConnected(CountingSpi spi) {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (!spi.connected.get()) {
            if (System.nanoTime() > deadline) {
                throw new IllegalStateException("等待连接超时");
            }
            Thread.onSpinWait();
        }
    }

    private static FbTraderApi connect(MockExchange mock, int port, CountingSpi spi) {
        FbTraderApi api = new FbTraderApi();
        api.registerSpi(spi);
        // heartBtInt=30：活性超时 180s，短时基准内不会因空闲断连（DISCARD 模式无下行流量）
        int rc = api.init("127.0.0.1:" + port, "bench-client", "", 30, 0);
        if (rc != 0) {
            throw new IllegalStateException("init failed rc=" + rc);
        }
        return api;
    }

    private static void teardown(FbTraderApi api, MockExchange mock) {
        api.join();
        api.release();
        try {
            mock.close();
        } catch (Exception ignored) {
            // teardown 期关闭异常不影响结论
        }
    }

    /** 请求提交路径：JNI 下行 → 请求通道 → 写线程 → socket（mock 只吞字节）。 */
    @BenchmarkMode(Mode.AverageTime)
    @OutputTimeUnit(TimeUnit.MICROSECONDS)
    @Warmup(iterations = 3, time = 1)
    @Measurement(iterations = 5, time = 1)
    @Fork(1)
    @State(Scope.Benchmark)
    public static class ReqPath {
        MockExchange mock;
        FbTraderApi api;
        CountingSpi spi;
        long clOrdId;

        @Setup(Level.Trial)
        public void setup() throws Exception {
            BenchNative.load();
            mock = new MockExchange(MockExchange.Mode.DISCARD);
            int port = mock.start();
            spi = new CountingSpi();
            api = connect(mock, port, spi);
            waitConnected(spi);
            api.reqOrderInsert(1, 100, 170055, -2, 600519, 0, 1, 1, 1); // 预热 JNI 快路径
        }

        @TearDown(Level.Trial)
        public void tearDown() {
            teardown(api, mock);
        }

        @Benchmark
        public int reqOrderInsert() {
            return api.reqOrderInsert(++clOrdId, 100, 170055, -2, 600519, 0, 1, 1, 1);
        }
    }

    /** 下单回路：提交 → 线上 → 解码 → 序号跟踪 → JNI 上行回调（mock 逐帧回确认）。 */
    @BenchmarkMode(Mode.AverageTime)
    @OutputTimeUnit(TimeUnit.MICROSECONDS)
    @Warmup(iterations = 3, time = 1)
    @Measurement(iterations = 5, time = 1)
    @Fork(1)
    @State(Scope.Benchmark)
    public static class Roundtrip {
        MockExchange mock;
        FbTraderApi api;
        CountingSpi spi;
        long clOrdId;

        @Setup(Level.Trial)
        public void setup() throws Exception {
            BenchNative.load();
            mock = new MockExchange(MockExchange.Mode.ECHO_CONFIRM);
            int port = mock.start();
            spi = new CountingSpi();
            api = connect(mock, port, spi);
            waitConnected(spi);
            // fixture 自校验：一笔下单必须换来一条确认（模板过期在此失败）
            api.reqOrderInsert(1, 100, 170055, -2, 600519, 0, 1, 1, 1);
            waitUntil(spi.confirms, 1);
        }

        @TearDown(Level.Trial)
        public void tearDown() {
            teardown(api, mock);
        }

        @Benchmark
        @OperationsPerInvocation(BATCH)
        public void orderRoundtrip() {
            long base = spi.confirms.get();
            for (int i = 0; i < BATCH; i++) {
                api.reqOrderInsert(++clOrdId, 100, 170055, -2, 600519, 0, 1, 1, 1);
            }
            waitUntil(spi.confirms, base + BATCH);
        }
    }

    /** 回报接收路径：mock 满速推送，测解码 + 序号跟踪 + JNI 上行的持续吞吐。 */
    @BenchmarkMode(Mode.AverageTime)
    @OutputTimeUnit(TimeUnit.MICROSECONDS)
    @Warmup(iterations = 3, time = 1)
    @Measurement(iterations = 5, time = 1)
    @Fork(1)
    @State(Scope.Benchmark)
    public static class ReportFlood {
        MockExchange mock;
        FbTraderApi api;
        CountingSpi spi;

        @Setup(Level.Trial)
        public void setup() throws Exception {
            BenchNative.load();
            mock = new MockExchange(MockExchange.Mode.FLOOD);
            int port = mock.start();
            spi = new CountingSpi();
            api = connect(mock, port, spi);
            waitConnected(spi);
            // fixture 自校验 + 管线预热：持续洪泛必须送达（模板过期在此失败）
            waitUntil(spi.confirms, 1000);
        }

        @TearDown(Level.Trial)
        public void tearDown() {
            teardown(api, mock);
        }

        @Benchmark
        @OperationsPerInvocation(BATCH)
        public void reportFlood() {
            long base = spi.confirms.get();
            waitUntil(spi.confirms, base + BATCH);
        }
    }
}
