#!/usr/bin/env python3
"""panel_assert.py -- lrc-panel-linux 验收辅助（纯标准库，不依赖 PIL）。

子命令：
  shot <file.ppm> [--max-black R] [--min-nonbg R] [--min-colors N]
      截图断言：全黑比例 <= R（默认 0.6），非主色像素比例 >= R2（默认 0.01），
      抽样到的不同颜色数 >= N（默认 4）。失败退出码 1。
  diff <a.ppm> <b.ppm> [--region x,y,w,h] [--min-changed R]
      两张同尺寸截图的差异像素比例 >= R（默认 0.005）。失败退出码 1。
  port <port>
      127.0.0.1:<port> 能建连退出 0，否则 1。
  ipc <port> <key>
      连监督器发 status，打印 key 的值；找不到 key 退出 1。

ppm_black_ratio.py 只统计全黑比例，这里补"非纯色 / 两态差异"的断言，供
verify-panel-linux.sh 用。
"""
import socket
import sys
from collections import Counter


def read_ppm(path):
    data = open(path, "rb").read()
    parts = []
    i = 0
    while len(parts) < 4:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b"#":
            while data[i:i + 1] not in (b"\n", b""):
                i += 1
            continue
        j = i
        while not data[j:j + 1].isspace():
            j += 1
        parts.append(data[i:j])
        i = j
    i += 1
    w, h = int(parts[1]), int(parts[2])
    maxval = int(parts[3])
    if maxval != 255:
        raise SystemExit(f"只支持 8 位 PPM（maxval={maxval}）")
    px = data[i:i + w * h * 3]
    if len(px) != w * h * 3:
        raise SystemExit(f"像素数据不完整：{len(px)} != {w * h * 3}")
    return w, h, px


def arg_value(args, name, default, conv=float):
    if name in args:
        return conv(args[args.index(name) + 1])
    return default


def cmd_shot(args):
    path = args[0]
    max_black = arg_value(args, "--max-black", 0.6)
    min_nonbg = arg_value(args, "--min-nonbg", 0.01)
    min_colors = int(arg_value(args, "--min-colors", 4, int))
    w, h, px = read_ppm(path)
    step = 3 * 97
    samples = [px[k:k + 3] for k in range(0, len(px) - 3, step)]
    n = len(samples)
    black = sum(1 for s in samples if s == b"\x00\x00\x00")
    counts = Counter(bytes(s) for s in samples)
    dominant = max(counts.values()) / n if n else 1.0
    nonbg = 1.0 - dominant
    colors = len(counts)
    black_ratio = black / n if n else 1.0
    print(f"   {w}x{h} 抽样 {n} 点：全黑 {black_ratio:.1%}，主色 {dominant:.1%}，"
          f"非背景 {nonbg:.1%}，颜色 {colors}")
    ok = True
    if black_ratio > max_black:
        print(f"   [FAIL] 全黑比例 {black_ratio:.1%} > {max_black:.0%}")
        ok = False
    if nonbg < min_nonbg:
        print(f"   [FAIL] 非背景像素 {nonbg:.1%} < {min_nonbg:.0%}（画面可能是纯色）")
        ok = False
    if colors < min_colors:
        print(f"   [FAIL] 颜色数 {colors} < {min_colors}")
        ok = False
    return 0 if ok else 1


def cmd_diff(args):
    a, b = args[0], args[1]
    w, h, pa = read_ppm(a)
    w2, h2, pb = read_ppm(b)
    if (w, h) != (w2, h2):
        print(f"   [FAIL] 尺寸不同 {w}x{h} vs {w2}x{h2}")
        return 1
    min_changed = arg_value(args, "--min-changed", 0.005)
    region = arg_value(args, "--region", "", str)
    x0, y0, rw, rh = 0, 0, w, h
    if region:
        x0, y0, rw, rh = (int(v) for v in region.split(","))
    changed = 0
    total = 0
    for y in range(y0, min(y0 + rh, h), 7):
        for x in range(x0, min(x0 + rw, w), 7):
            k = (y * w + x) * 3
            total += 1
            if abs(pa[k] - pb[k]) + abs(pa[k + 1] - pb[k + 1]) + abs(pa[k + 2] - pb[k + 2]) > 24:
                changed += 1
    ratio = changed / total if total else 0.0
    print(f"   区域 {x0},{y0} {rw}x{rh}：差异 {ratio:.2%}（阈值 {min_changed:.2%}）")
    if ratio < min_changed:
        print("   [FAIL] 两态画面几乎一样（状态区没变化？）")
        return 1
    return 0


def cmd_port(args):
    port = int(args[0])
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=0.5)
        s.close()
        return 0
    except OSError:
        return 1


def cmd_ipc(args):
    port, key = int(args[0]), args[1]
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=1.0)
        s.settimeout(2.0)
        s.sendall(b"status\n")
        s.shutdown(socket.SHUT_WR)
        chunks = []
        while True:
            d = s.recv(65536)
            if not d:
                break
            chunks.append(d)
        s.close()
    except OSError as e:
        print(f"   [FAIL] IPC {port} 连不上：{e}")
        return 1
    text = b"".join(chunks).decode("utf-8", "replace")
    for line in text.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            if k.strip() == key:
                print(v.strip())
                return 0
    print(f"   [FAIL] status 里没有 {key}")
    return 1


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    cmd, args = argv[1], argv[2:]
    try:
        if cmd == "shot":
            return cmd_shot(args)
        if cmd == "diff":
            return cmd_diff(args)
        if cmd == "port":
            return cmd_port(args)
        if cmd == "ipc":
            return cmd_ipc(args)
    except (IndexError, ValueError) as e:
        print(f"参数错误：{e}")
        return 2
    print(f"未知子命令 {cmd}")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
