#!/usr/bin/env python3
"""ppm_black_ratio.py -- 统计 PPM(P6) 里全黑采样点的比例，用来抓"脏区渲染漏块"。

用法: ppm_black_ratio.py shot.ppm
退出码 0 = 正常（全黑比例 < 50%），1 = 大片全黑。
"""
import sys


def main() -> int:
    data = open(sys.argv[1], "rb").read()
    parts = []
    i = 0
    while len(parts) < 4:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b"#":
            while data[i:i + 1] != bytes([10]):
                i += 1
            continue
        j = i
        while not data[j:j + 1].isspace():
            j += 1
        parts.append(data[i:j])
        i = j
    i += 1
    w, h = int(parts[1]), int(parts[2])
    px = data[i:]
    if len(px) != w * h * 3:
        print(f"   像素字节 {len(px)} != {w * h * 3}")
        return 1
    step = 3 * 97
    samples = [px[k:k + 3] for k in range(0, len(px) - 3, step)]
    black = sum(1 for s in samples if s == b"\x00\x00\x00")
    ratio = black / max(len(samples), 1)
    print(f"   {w}x{h} 抽样 {len(samples)} 点，全黑 {ratio * 100:.1f}%")
    return 0 if ratio < 0.5 else 1


if __name__ == "__main__":
    sys.exit(main())