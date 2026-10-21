"""测试用 mock 柜台（Python 移植自 ``java/src/test/java/com/fbsdk/MockExchange.java``）。

单连接后台线程，三种模式：

* ``DISCARD``：只吞字节——请求提交路径
* ``ECHO_CONFIRM``：每收到一帧回一帧 OrderConfirm 模板——下单回路
* ``FLOOD``：连接后满速推送 OrderConfirm——回报接收路径

回报帧由内嵌模板（fixture）运行时补丁 seq 字节生成；模板与 seq 偏移由
``cargo run -p fbsdk-ffi --example gen_report_fixture`` 生成，fcp tag 升级后
须重新生成。帧解析只读 12B 协议头（magic E5 F1、flags bit3=CRC、body_length），
不依赖任何 flexbin 编解码实现。
"""

from __future__ import annotations

import socket
import threading

# ---- OrderConfirm 模板帧 fixture（gen_report_fixture 生成，共 86 字节）----
TEMPLATE = (
    b"\xe5\xf1\x01\x00\x42\x00\x4a\x00\x00\x00\x12\x00\x83\x02\x40\x00"
    b"\x01\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00"
    b"\x2a\x36\xfe\x9c\x97\x17\x01\xe1\xf5\x05\x00\x00\x00\x00\x00\x00"
    b"\x00\x00\x00\x00\x00\x00\x64\x00\x00\x00\x00\x00\x00\x00\x64\x00"
    b"\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xc7\x29\x09\x00\x01\x01"
    b"\x00\x00\x00\x00\x00\x00"
)
#: 模板中 seq_num（u64 LE）的帧内偏移
SEQ_OFFSET = 22

HEADER_SIZE = 12
FLAG_CRC = 0x0008


def patch_seq(frame: bytearray, off: int, seq: int) -> None:
    for i in range(8):
        frame[off + SEQ_OFFSET + i] = (seq >> (8 * i)) & 0xFF


class MockExchange:
    """基准/测试用 mock 柜台（单连接，后台线程）。"""

    DISCARD = "discard"
    ECHO_CONFIRM = "echo_confirm"
    FLOOD = "flood"

    def __init__(self, mode: str) -> None:
        self.mode = mode
        self._listener: socket.socket | None = None
        self._conn: socket.socket | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> int:
        """启动监听，返回端口。"""
        self._listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._listener.bind(("127.0.0.1", 0))
        self._listener.listen(1)
        self._thread = threading.Thread(
            target=self._serve, name="mock-exchange", daemon=True)
        self._thread.start()
        return self._listener.getsockname()[1]

    def close(self) -> None:
        """关闭连接与监听（mock 线程随即自行退出）。"""
        if self._conn is not None:
            try:
                self._conn.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            self._conn.close()
            self._conn = None
        if self._listener is not None:
            self._listener.close()
            self._listener = None

    def _serve(self) -> None:
        try:
            conn, _ = self._listener.accept()
        except OSError:
            return
        self._conn = conn
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            if self.mode == self.DISCARD:
                self._discard(conn)
            elif self.mode == self.ECHO_CONFIRM:
                self._echo_confirm(conn)
            else:
                self._flood(conn)
        except OSError:
            pass  # 对端关闭即退出（测试 teardown）
        finally:
            try:
                conn.close()
            except OSError:
                pass

    @staticmethod
    def _discard(conn: socket.socket) -> None:
        while conn.recv(65536):
            pass  # 只消费不处理

    def _echo_confirm(self, conn: socket.socket) -> None:
        buf = bytearray()
        out = bytearray()
        seq = 0
        while True:
            data = conn.recv(65536)
            if not data:
                return
            buf += data
            # 先消化缓冲内的完整帧（12B 头定界），确认帧攒批落 socket
            while len(buf) >= HEADER_SIZE:
                flags = buf[10] | (buf[11] << 8)
                body_len = int.from_bytes(buf[6:10], "little")
                total = HEADER_SIZE + body_len + (4 if flags & FLAG_CRC else 0)
                if len(buf) < total:
                    break
                out += TEMPLATE
                seq += 1
                patch_seq(out, len(out) - len(TEMPLATE), seq)
                del buf[:total]
            if out:
                conn.sendall(out)
                out.clear()

    @staticmethod
    def _flood(conn: socket.socket) -> None:
        # 攒满一批再写：逐笔 write 的系统调用开销会反压 SDK 接收路径
        batch = bytearray()
        seq = 0
        while True:
            if len(batch) + len(TEMPLATE) > 32 * 1024:
                conn.sendall(batch)
                batch.clear()
            batch += TEMPLATE
            seq += 1
            patch_seq(batch, len(batch) - len(TEMPLATE), seq)
