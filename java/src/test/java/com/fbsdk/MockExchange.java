package com.fbsdk;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.ServerSocket;
import java.net.Socket;

/**
 * 基准用 mock 柜台（单连接，后台线程）。
 *
 * <ul>
 *   <li>{@link Mode#DISCARD}：只吞字节——请求提交路径基准（JNI 下行 → 请求通道 → 写线程 → socket）
 *   <li>{@link Mode#ECHO_CONFIRM}：每收到一帧回一帧 OrderConfirm——下单回路基准
 *   <li>{@link Mode#FLOOD}：连接后满速推送 OrderConfirm——回报接收路径基准
 * </ul>
 *
 * <p>回报帧由内嵌模板（fixture）运行时补丁 seq 字节生成：模板与偏移由
 * {@code cargo run -p fbsdk-ffi --example gen_report_fixture} 生成，fcp tag
 * 升级后须重新生成；BindingBench 的 setup 自校验覆盖模板漂移（过期即失败，
 * 不会静默测错数据）。
 *
 * <p>帧解析只读 12B 协议头（magic E5 F1、flags bit3=CRC、body_length），
 * 不依赖任何 flexbin 编解码实现。
 */
final class MockExchange {

    enum Mode { DISCARD, ECHO_CONFIRM, FLOOD }

    // ---- OrderConfirm 模板帧 fixture（gen_report_fixture 生成，共 86 字节） ----
    private static final byte[] TEMPLATE = {
        (byte) 0xE5, (byte) 0xF1, 0x01, 0x00, 0x42, 0x00, 0x4A, 0x00, 0x00, 0x00, 0x12, 0x00,
        (byte) 0x83, 0x02, 0x40, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        (byte) 0x2A, 0x36, (byte) 0xFE, (byte) 0x9C, (byte) 0x97, 0x17, 0x01, (byte) 0xE1,
        (byte) 0xF5, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        (byte) 0xC7, 0x29, 0x09, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    };
    /** 模板中 seq_num（u64 LE）的帧内偏移 */
    static final int SEQ_OFFSET = 22;

    private static final int HEADER_SIZE = 12;
    private static final int FLAG_CRC = 0x0008;

    private final Mode mode;
    private ServerSocket listener;
    private Thread thread;
    private Socket conn;

    MockExchange(Mode mode) {
        this.mode = mode;
    }

    /** 启动监听，返回端口。 */
    int start() throws IOException {
        listener = new ServerSocket(0);
        thread = new Thread(this::serve, "bench-mock-exchange");
        thread.setDaemon(true);
        thread.start();
        return listener.getLocalPort();
    }

    /** 停止：关闭连接与监听（mock 线程随即自行退出）。 */
    void close() throws IOException {
        if (conn != null) {
            conn.close();
        }
        listener.close();
    }

    private void serve() {
        try (Socket s = listener.accept()) {
            conn = s;
            s.setTcpNoDelay(true);
            switch (mode) {
                case DISCARD -> discard(s.getInputStream());
                case ECHO_CONFIRM -> echoConfirm(s.getInputStream(), s.getOutputStream());
                case FLOOD -> flood(s.getOutputStream());
            }
        } catch (IOException ignored) {
            // 对端关闭即退出（基准 teardown）
        }
    }

    private static void discard(InputStream in) throws IOException {
        byte[] buf = new byte[8192];
        while (in.read(buf) >= 0) {
            // 只消费不处理
        }
    }

    private void echoConfirm(InputStream in, OutputStream out) throws IOException {
        byte[] buf = new byte[64 * 1024];
        byte[] outBuf = new byte[64 * 1024];
        int outLen = 0;
        int len = 0;
        long seq = 0;
        while (true) {
            // 先消化缓冲内的完整帧（12B 头定界），确认帧攒批落 socket（柜台直发也非逐笔系统调用）
            while (len >= HEADER_SIZE) {
                int flags = (buf[10] & 0xFF) | ((buf[11] & 0xFF) << 8);
                long bodyLength = (buf[6] & 0xFFL)
                        | ((buf[7] & 0xFFL) << 8)
                        | ((buf[8] & 0xFFL) << 16)
                        | ((buf[9] & 0xFFL) << 24);
                int total = HEADER_SIZE + (int) bodyLength + ((flags & FLAG_CRC) != 0 ? 4 : 0);
                if (len < total) {
                    break;
                }
                if (outLen + TEMPLATE.length > outBuf.length) {
                    out.write(outBuf, 0, outLen);
                    outLen = 0;
                }
                System.arraycopy(TEMPLATE, 0, outBuf, outLen, TEMPLATE.length);
                patchSeq(outBuf, outLen, ++seq);
                outLen += TEMPLATE.length;
                len -= total;
                System.arraycopy(buf, total, buf, 0, len);
            }
            if (outLen > 0) {
                out.write(outBuf, 0, outLen);
                outLen = 0;
            }
            int n = in.read(buf, len, buf.length - len);
            if (n < 0) {
                return;
            }
            len += n;
        }
    }

    private static void flood(OutputStream out) throws IOException {
        // 攒满一批再写：单帧 86B 逐笔 write 的系统调用开销会反压 SDK 接收路径，
        // 测量会退化成 mock 自己的 write 吞吐而非 SDK 管线吞吐
        byte[] batch = new byte[32 * 1024];
        int len = 0;
        long seq = 0;
        while (true) {
            if (len + TEMPLATE.length > batch.length) {
                out.write(batch, 0, len);
                len = 0;
            }
            System.arraycopy(TEMPLATE, 0, batch, len, TEMPLATE.length);
            patchSeq(batch, len, ++seq);
            len += TEMPLATE.length;
        }
    }

    private static void patchSeq(byte[] frame, int off, long seq) {
        for (int i = 0; i < 8; i++) {
            frame[off + SEQ_OFFSET + i] = (byte) (seq >>> (8 * i));
        }
    }
}
