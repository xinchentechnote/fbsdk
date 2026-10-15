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

    /** 资金查询应答（isLast 标记本批结束；价格 = mantissa × 10^scale） */
    void onQueryAccountRsp(int sessionStatus, int accountId, int market,
                           long availableMantissa, int availableScale,
                           long frozenMantissa, int frozenScale,
                           long totalEquityMantissa, int totalEquityScale,
                           String currency, boolean isLast);

    /** 持仓查询应答 */
    void onQueryPositionRsp(int sessionStatus, int accountId, int securityId, int market,
                            long totalQty, long leavesQty, long frozenQty,
                            long costPriceMantissa, int costPriceScale,
                            boolean hasMarketPx, long marketPxMantissa, int marketPxScale,
                            boolean hasPnl, long pnlMantissa, int pnlScale,
                            boolean isLast);

    /** 当日委托查询应答 */
    void onQueryOrderRsp(int sessionStatus, long clOrdId, int securityId, int market,
                         int side, int ordStatus,
                         long priceMantissa, int priceScale,
                         long orderQty, long cumQty, long leavesQty, long transactTime,
                         boolean isLast);

    /** 当日成交查询应答（柜台应答不携带订单状态） */
    void onQueryTradeRsp(int sessionStatus, long clOrdId, long execId, int securityId,
                         int market, int side,
                         long lastPxMantissa, int lastPxScale,
                         long lastQty, long transactTime,
                         boolean isLast);
}
