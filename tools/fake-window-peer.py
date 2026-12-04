"""伪造窗口模式被控端（窗口模式规范 §10.2 无对端联调用）。

TCP 17802，完成 lrc v1 握手后：
  - 下发 WINDOW_LIST（2 个窗口：100 记事本 / 200 最小化的浏览器）
  - 处理 SELECT_WINDOW / REQUEST_FULL / FRAME_RATE / VIDEO_ACK
  - 选中窗口 100：视口切到 640x360，持续推 full 帧（动画）
  - 选中窗口 200：视口切到 640x360 但暂停发帧，并重发列表让客户端显示“已最小化”
  - 选中 0（桌面）：视口回 1920x1080，推局部帧
"""
import socket
import struct
import sys
import threading
import time

HOST = "0.0.0.0"
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 17802
W, H = 1920, 1080
WIN_W, WIN_H = 640, 360
BS = 64
LOG = lambda *a: print("[fake-window-peer]", *a, flush=True)

MSG_CLIENT_HELLO = 0x01
MSG_SERVER_HELLO = 0x02
MSG_AUTH_REQUEST = 0x03
MSG_AUTH_RESULT = 0x04
MSG_VIDEO_FRAME = 0x10
MSG_VIDEO_ACK = 0x13
MSG_REQUEST_FULL = 0x30
MSG_WINDOW_LIST = 0x33
MSG_SELECT_WINDOW = 0x34
MSG_CAPTURE_RECT = 0x35
MSG_FRAME_RATE = 0x36

CODEC_RAW = 2
FULL = 1


def u16(v):
    return struct.pack("<H", v & 0xFFFF)


def u32(v):
    return struct.pack("<I", v & 0xFFFFFFFF)


def i32(v):
    return struct.pack("<i", v)


def recv_exact(sock, n):
    buf = b""
    while len(buf) < n:
        part = sock.recv(n - len(buf))
        if not part:
            return None
        buf += part
    return buf


def read_msg(sock):
    hdr = recv_exact(sock, 4)
    if hdr is None:
        return None
    (n,) = struct.unpack("<I", hdr)
    if n <= 0 or n > 32 * 1024 * 1024:
        return None
    return recv_exact(sock, n)


def send_msg(sock, payload):
    sock.sendall(struct.pack("<I", len(payload)) + payload)


def window_list_payload():
    entries = [
        (100, 10, 20, WIN_W, WIN_H, 0x01, "记事本 — 窗口模式演示"),
        (200, 300, 40, 1280, 720, 0x02, "浏览器（已最小化）"),
    ]
    out = bytes([MSG_WINDOW_LIST, len(entries)])
    for (wid, x, y, w, h, flags, title) in entries:
        t = title.encode("utf-8")
        out += u32(wid) + i32(x) + i32(y) + u32(w) + u32(h) + bytes([flags]) + u16(len(t)) + t
    return out


def capture_rect_payload(ox, oy, w, h, reason):
    return bytes([MSG_CAPTURE_RECT]) + i32(ox) + i32(oy) + u32(w) + u32(h) + bytes([reason])


def block_bgra(w, h, color_rgb, t):
    # 稍微随时间变化，便于肉眼确认画面在动
    r, g, b = color_rgb
    row = bytes([(b + t) & 0xFF, (g + t * 2) & 0xFF, (r + t * 3) & 0xFF, 0xFF])
    return row * (w * h)


def frame_payload(seq, viewport_w, viewport_h, t, full=True):
    if viewport_w > 1000:
        # 桌面：只发左上角 2x2 个 64px 块（够证明流在动，避免整屏拷贝）
        bx, by, bsz = 2, 2, BS
    else:
        bx = (viewport_w + BS - 1) // BS
        by = (viewport_h + BS - 1) // BS
        bsz = BS
    entries = []
    x = 0
    for iy in range(by):
        for ix in range(bx):
            bw = min(bsz, viewport_w - ix * bsz)
            bh = min(bsz, viewport_h - iy * bsz)
            if bw <= 0 or bh <= 0:
                continue
            color = ((ix * 40 + t * 3) % 256, (iy * 30 + t * 5) % 256, 160)
            entries.append((x, block_bgra(bw, bh, color, t)))
            x += 1
    out = bytes([MSG_VIDEO_FRAME]) + u32(seq) + bytes([FULL if full else 0]) + u32(0)
    out += u16(bsz) + u16(bx) + u16(by) + u16(len(entries))
    for (idx, data) in entries:
        out += u32(idx) + bytes([CODEC_RAW]) + u32(len(data)) + data
    return out


class Session:
    def __init__(self, sock):
        self.sock = sock
        self.viewport = (W, H)
        self.window_id = 0
        self.seq = 0
        self.lock = threading.Lock()
        self.running = True

    def send(self, payload):
        try:
            with self.lock:
                send_msg(self.sock, payload)
        except Exception:
            self.running = False

    def send_frame(self, t):
        self.seq += 1
        vw, vh = self.viewport
        self.send(frame_payload(self.seq, vw, vh, t))

    def stream_loop(self):
        t = 0
        while self.running:
            time.sleep(0.1)
            t += 1
            if self.window_id == 200:
                continue  # 最小化：对端暂停发帧
            self.send_frame(t)

    def handle(self):
        hello = read_msg(self.sock)
        if hello is None or hello[0] != MSG_CLIENT_HELLO:
            LOG("期望 ClientHello，收到", hello[:1] if hello else None)
            return
        LOG("ClientHello version=", struct.unpack("<H", hello[1:3])[0])
        sh = bytes([MSG_SERVER_HELLO]) + u16(1) + u32(W) + u32(H) + u16(0) + bytes(16)
        self.send(sh)
        auth = read_msg(self.sock)
        if auth is None or auth[0] != MSG_AUTH_REQUEST:
            return
        LOG("AuthRequest mac=", auth[1:5].hex(), "...（伪造对端不校验密码）")
        self.send(bytes([MSG_AUTH_RESULT, 1, 0]))
        LOG("鉴权完成，下发 WINDOW_LIST")
        self.send(window_list_payload())
        threading.Thread(target=self.stream_loop, daemon=True).start()
        self.send_frame(0)
        while self.running:
            msg = read_msg(self.sock)
            if msg is None:
                break
            mtype = msg[0]
            if mtype == MSG_SELECT_WINDOW:
                wid = struct.unpack("<I", msg[1:5])[0]
                LOG("SELECT_WINDOW id=", wid)
                if wid == 0xFFFFFFFF:
                    self.send(window_list_payload())
                elif wid == 0:
                    self.window_id = 0
                    self.viewport = (W, H)
                    self.send(capture_rect_payload(0, 0, W, H, 3))
                    self.send_frame(1)
                elif wid == 100:
                    self.window_id = 100
                    self.viewport = (WIN_W, WIN_H)
                    self.send(capture_rect_payload(10, 20, WIN_W, WIN_H, 0))
                    self.send_frame(1)
                elif wid == 200:
                    self.window_id = 200
                    self.viewport = (WIN_W, WIN_H)
                    self.send(capture_rect_payload(300, 40, WIN_W, WIN_H, 0))
                    # 重发列表（带最小化位），客户端据此显示覆盖层
                    self.send(window_list_payload())
                else:
                    LOG("未知窗口 id，回 WINDOW_LIST 刷新")
                    self.send(window_list_payload())
            elif mtype == MSG_REQUEST_FULL:
                self.send_frame(1)
            elif mtype == MSG_FRAME_RATE:
                fps = struct.unpack("<H", msg[1:3])[0]
                LOG("FRAME_RATE fps=", fps)
            elif mtype == MSG_VIDEO_ACK:
                pass
        LOG("会话结束")
        try:
            self.sock.close()
        except Exception:
            pass


def main():
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((HOST, PORT))
    server.listen(4)
    LOG("监听", HOST + ":" + str(PORT), "窗口视口", str(WIN_W) + "x" + str(WIN_H))
    while True:
        conn, addr = server.accept()
        LOG("客户端接入", addr)
        s = Session(conn)
        threading.Thread(target=s.handle, daemon=True).start()


if __name__ == "__main__":
    main()
