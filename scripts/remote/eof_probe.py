#!/usr/bin/env python3
"""eof_probe.py -- 回归"客户端半断开后 host 是否空转"的探针。

流程：握手 -> shutdown(SHUT_WR)（只关写方向，进程继续存活）-> 背景线程排空
对端数据 -> 采样 host CPU -> 再尝试第二个客户端握手。
修复前：host 读线程对 EOF 返回 Ok(None) 当超时 continue，空转占满一核，
        stop 永不置位，会话不结束，第二个客户端连上也不会有 ServerHello。
修复后：CPU 回到 ~0，host 日志出现"会话结束"，第二个客户端正常握手。

用法： eof_probe.py --port 7821 --password 1234 --seconds 5
"""
import argparse
import hashlib
import hmac
import os
import socket
import struct
import sys
import threading
import time

MSG_CLIENT_HELLO = 0x01
MSG_SERVER_HELLO = 0x02
MSG_AUTH_REQUEST = 0x03
MSG_AUTH_RESULT = 0x04
PROTO_VERSION = 1


def send_msg(sock, payload):
    sock.sendall(struct.pack("<I", len(payload)) + payload)


def recv_exact(sock, n, timeout):
    sock.settimeout(timeout)
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("对端关闭")
        buf += chunk
    return buf


def recv_msg(sock, timeout):
    (length,) = struct.unpack("<I", recv_exact(sock, 4, timeout))
    return recv_exact(sock, length, timeout)


def handshake(host, port, password, timeout=5.0):
    sock = socket.create_connection((host, port), timeout=timeout)
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    client_id = os.urandom(16)
    nonce_c = os.urandom(16)
    send_msg(sock, bytes([MSG_CLIENT_HELLO]) + struct.pack("<H", PROTO_VERSION) + client_id + nonce_c)
    payload = recv_msg(sock, timeout)
    if payload[0] != MSG_SERVER_HELLO:
        raise RuntimeError(f"期望 ServerHello，收到 type={payload[0]:#x}")
    width, height = struct.unpack_from("<II", payload, 3)
    nonce_s = payload[13:29]
    mac = hmac.new(password.encode(), nonce_c + nonce_s, hashlib.sha256).digest()
    send_msg(sock, bytes([MSG_AUTH_REQUEST]) + mac)
    payload = recv_msg(sock, timeout)
    if payload[0] != MSG_AUTH_RESULT:
        raise RuntimeError(f"期望 AuthResult，收到 type={payload[0]:#x}")
    return sock, payload[1] == 1, (width, height)


def cpu_ticks(pid):
    with open(f"/proc/{pid}/stat", "r") as f:
        fields = f.read().split()
    return int(fields[13]) + int(fields[14])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--password", default="1234")
    ap.add_argument("--pid", type=int, help="要采样的 host 进程（不给就只做连接判定）")
    ap.add_argument("--seconds", type=float, default=5.0)
    args = ap.parse_args()

    sock, ok, size = handshake(args.host, args.port, args.password)
    print(f"[probe] 握手成功 ok={ok} 画面={size[0]}x{size[1]}")
    if not ok:
        print("[probe] 认证失败，换口令")
        return 2

    # 只关写方向：对端读到 FIN，但我们仍然持有连接（会话没断干净）
    sock.shutdown(socket.SHUT_WR)
    print("[probe] 已 shutdown(SHUT_WR)，继续保持连接")

    stop = threading.Event()

    def drain():
        sock.settimeout(0.2)
        while not stop.is_set():
            try:
                if not sock.recv(65536):
                    break
            except socket.timeout:
                continue
            except OSError:
                break

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()

    hz = os.sysconf("SC_CLK_TCK")
    if args.pid:
        t0 = cpu_ticks(args.pid)
        time.sleep(args.seconds)
        t1 = cpu_ticks(args.pid)
        pct = (t1 - t0) * 100.0 / (hz * args.seconds)
        print(f"[probe] 半断开后 {args.seconds:.0f}s 内 host 单核占用 {pct:.1f}%")
    else:
        time.sleep(args.seconds)

    # 第二个客户端还能不能完成握手
    try:
        sock2, ok2, size2 = handshake(args.host, args.port, args.password, timeout=3.0)
        print(f"[probe] 第二个客户端握手成功 ok={ok2} 画面={size2[0]}x{size2[1]}")
        sock2.close()
        second = True
    except Exception as e:  # noqa: BLE001
        print(f"[probe] 第二个客户端握手失败：{e}")
        second = False

    stop.set()
    sock.close()
    return 0 if second else 1


if __name__ == "__main__":
    sys.exit(main())