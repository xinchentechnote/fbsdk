package com.fbsdk;

/**
 * FB-SDK Java Trader API（CTP-like）。
 *
 * 生命周期（CTP 同款）：
 *   FbTraderApi api = new FbTraderApi();
 *   api.registerSpi(spi);
 *   api.init("127.0.0.1:9100", "my-strategy", "token", 0, 0);
 *   api.reqOrderInsert(...);
 *   api.join();
 *   api.release();
 *
 * 线程契约：回调在 SDK 专用回调线程触发；C 句柄层会协调并发请求与销毁。
 * TraderSpi 抛出的异常会记录并清除，不会污染后续 JNI 回调。
 */
public final class FbTraderApi {
    static {
        System.loadLibrary("fbsdk_ffi"); // libfbsdk_ffi.so（--features jni 构建）
    }

    private volatile long handle;
    private TraderSpi spi;

    public FbTraderApi() {
        handle = nativeCreate();
        if (handle == 0) {
            throw new IllegalStateException("fb_sdk_create failed");
        }
    }

    /** 注册回调（init 之前）。 */
    public void registerSpi(TraderSpi spi) {
        this.spi = spi;
    }

    /**
     * 启动：连接 → Logon → 交易循环。立即返回，连接结果经回调通知。
     *
     * @param clientId      实例标识（不可为空）
     * @param token         认证凭据（null/空串 = 匿名，不携带）
     * @param heartBtInt    建议心跳秒数（0 = 使用柜台协商值）
     * @param lastReportSeq 断线恢复：上次连续收到的最大回报序号
     */
    public int init(String addr, String clientId, String token,
                    int heartBtInt, long lastReportSeq) {
        if (spi == null) throw new IllegalStateException("registerSpi must be called before init");
        return nativeInit(handle, addr, clientId, token, heartBtInt, lastReportSeq, spi);
    }

    /**
     * 停止 SDK 并等待内部线程退出（主动关停；断线自动重连下不会因断线自然返回）。
     * 不可在回调线程上调用。
     */
    public void join() {
        nativeJoin(handle);
    }

    /**
     * 报单（价格 = mantissa × 10^scale，如 1700.55 → mantissa=170055, scale=-2）。
     * 请求序号由 SDK 自动分配；clOrdId 为调用方订单号，用于回报/查询关联。
     */
    public int reqOrderInsert(long clOrdId, long qty,
                              long pxMantissa, int pxScale,
                              int securityId, int accountId,
                              int market, int side, int ordType) {
        return nativeReqOrderInsert(handle, clOrdId, qty,
                pxMantissa, (byte) pxScale, securityId, accountId,
                (byte) market, (byte) side, (byte) ordType);
    }

    /** 撤单（请求序号由 SDK 自动分配）。 */
    public int reqOrderCancel(long clOrdId, long origClOrdId,
                              int securityId, int accountId, int market, int side) {
        return nativeReqOrderCancel(handle, clOrdId, origClOrdId,
                securityId, accountId, (byte) market, (byte) side);
    }

    /** 资金查询（accountId=0 全部）。 */
    public int reqQueryAccount(int accountId) {
        return nativeReqQueryAccount(handle, accountId);
    }

    /** 持仓查询。 */
    public int reqQueryPosition(int accountId, int securityId) {
        return nativeReqQueryPosition(handle, accountId, securityId);
    }

    /** 当日委托查询。 */
    public int reqQueryOrder(long clOrdId) {
        return nativeReqQueryOrder(handle, clOrdId);
    }

    /** 当日成交查询。 */
    public int reqQueryTrade(long clOrdId, long execId) {
        return nativeReqQueryTrade(handle, clOrdId, execId);
    }

    /** 释放实例并停机；非回调线程调用时等待内部线程退出。 */
    public void release() {
        nativeDestroy(handle);
        handle = 0;
    }

    // ---- native 绑定（JNI 实现见 Rust fbsdk-ffi/src/jni.rs）----
    private static native long nativeCreate();
    private static native void nativeDestroy(long handle);
    private native int nativeInit(long handle, String addr, String clientId, String token,
                                  int heartBtInt, long lastReportSeq, TraderSpi spi);
    private native void nativeJoin(long handle);
    private native int nativeReqOrderInsert(long handle, long clOrdId, long qty,
                                            long pxMantissa, byte pxScale, int securityId,
                                            int accountId, byte market, byte side, byte ordType);
    private native int nativeReqOrderCancel(long handle, long clOrdId, long origClOrdId,
                                            int securityId, int accountId, byte market, byte side);
    private native int nativeReqQueryAccount(long handle, int accountId);
    private native int nativeReqQueryPosition(long handle, int accountId, int securityId);
    private native int nativeReqQueryOrder(long handle, long clOrdId);
    private native int nativeReqQueryTrade(long handle, long clOrdId, long execId);
}
