package com.fbsdk;

/**
 * SDK 事件回调接口（CTP OnRtnXxx 对应物）。
 *
 * 所有回调在 SDK 专用回调线程触发——阻塞回调不影响网络收发，但会延迟后续回报。
 * 查询应答可能多条，isLast 标记本批结束。
 */
public interface TraderSpi {
    /** TCP 连接建立 */
    void onFrontConnected();

    /** 连接断开 */
    void onFrontDisconnected(String reason);

    /**
     * 委托确认（受理 / 撤单确认 / 委托拒绝，execType 区分：0=受理 4=撤单确认 8=拒绝）
     */
    void onOrderConfirm(long seqNum, long transactTime, long clOrdId, long origClOrdId,
                        long orderQty, long leavesQty, long cumQty,
                        int execType, int ordStatus, int securityId, int market, int side,
                        int rejReason, boolean hasRej);

    /**
     * 成交回报
     */
    void onTrade(long seqNum, long transactTime, long clOrdId, long execId,
                 long lastQty, long cumQty, long leavesQty,
                 long lastPxMantissa, int lastPxScale,
                 int securityId, int market, int side, int ordStatus);

    /** 撤单失败 */
    void onCancelReject(long seqNum, long transactTime, long clOrdId, long origClOrdId,
                        int cxlRejReason, int ordStatus, int market, int securityId);
}
