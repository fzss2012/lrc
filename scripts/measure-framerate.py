#!/usr/bin/env python3
"""统计 X11 窗口的真实刷新率（每秒重绘次数）。

原理：用 XDamage 扩展以 NonEmpty 等级监听目标窗口，窗口每重绘一次产生一个
XDamageNotify；处理事件后调用 XDamageSubtract 重新武装。统计每秒事件数即真实
刷新率（静止画面为 0 是正常的）。开始计时前有 1 秒预热，丢弃建窗/首次暴露和合成器
首帧的突发重绘。

只依赖 Python 3 标准库和系统自带的 libX11.so.6 / libXdamage.so.1（ctypes 加载，
不需要编译，也不需要第三方包）。

用法：
    python3 scripts/measure-framerate.py [--display :1] [--seconds 10] [--title relay_udp]

--title 是窗口标题子串（不区分大小写）。lrc 视口连上后标题通常形如
"DESKTOP-KB56TG8 — relay_udp"，断开/重连时会带上状态后缀，所以传 relay_udp、
设备名或 "lrc viewer" 都能匹配。标题优先读 WM_NAME（XFetchName），没有时回退
_NET_WM_NAME（GTK/ToDesk 等窗口只设后者）。

退出码：0 成功；1 打不开 DISPLAY；2 找不到窗口；3 没有 XDamage 扩展或加载失败。
"""

import argparse
import ctypes
import ctypes.util
import math
import os
import select
import statistics
import sys
import time

DAMAGE_REPORT_NON_EMPTY = 3
DAMAGE_NOTIFY = 0
MIN_WIDTH = 640
MIN_HEIGHT = 480
MAX_TREE_DEPTH = 12
MAX_WINDOWS = 20000
EVENT_BUFFER = 192  # XEvent 联合体在 64 位 Linux 上是 192 字节
WARMUP = 1.0  # 预热时间（秒）：丢弃建窗/首次暴露和合成器首帧的重绘，不计入统计


class XRectangle(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_short),
        ("y", ctypes.c_short),
        ("width", ctypes.c_ushort),
        ("height", ctypes.c_ushort),
    ]


class XDamageNotifyEvent(ctypes.Structure):
    # 对应 X11/extensions/Xdamage.h 的 XDamageNotifyEvent（x86_64 上 72 字节）。
    # 这里只需要 type 字段，其余字段按文档布局排好便于排查。
    _fields_ = [
        ("type", ctypes.c_int),
        ("serial", ctypes.c_ulong),
        ("send_event", ctypes.c_int),  # Bool
        ("display", ctypes.c_void_p),
        ("damage", ctypes.c_ulong),
        ("level", ctypes.c_int),
        ("more", ctypes.c_int),  # Bool
        ("timestamp", ctypes.c_ulong),
        ("area", XRectangle),
        ("geometry", XRectangle),
    ]


assert ctypes.sizeof(XDamageNotifyEvent) <= EVENT_BUFFER, "Damage 事件结构体超出 XEvent 缓冲"


def load_library(short_name):
    """ctypes.util.find_library + 常见 SONAME 兜底。"""
    names = []
    found = ctypes.util.find_library(short_name)
    if found:
        names.append(found)
    if short_name == "X11":
        names.extend(["libX11.so.6", "libX11.so"])
    else:
        names.extend(["libXdamage.so.1", "libXdamage.so.1.1.0"])
    errors = []
    for name in names:
        try:
            return ctypes.CDLL(name)
        except OSError as exc:
            errors.append(f"{name}: {exc}")
    raise OSError("；".join(errors))


class Xlib:
    def __init__(self):
        self.lib = load_library("X11")
        lib = self.lib
        lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
        lib.XOpenDisplay.restype = ctypes.c_void_p
        lib.XCloseDisplay.argtypes = [ctypes.c_void_p]
        lib.XCloseDisplay.restype = ctypes.c_int
        lib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        lib.XDefaultRootWindow.restype = ctypes.c_ulong
        lib.XQueryTree.argtypes = [
            ctypes.c_void_p,
            ctypes.c_ulong,
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),
            ctypes.POINTER(ctypes.c_uint),
        ]
        lib.XQueryTree.restype = ctypes.c_int
        lib.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_char_p)]
        lib.XFetchName.restype = ctypes.c_int
        lib.XGetGeometry.argtypes = [
            ctypes.c_void_p,
            ctypes.c_ulong,
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_uint),
            ctypes.POINTER(ctypes.c_uint),
            ctypes.POINTER(ctypes.c_uint),
            ctypes.POINTER(ctypes.c_uint),
        ]
        lib.XGetGeometry.restype = ctypes.c_int
        lib.XFree.argtypes = [ctypes.c_void_p]
        lib.XFree.restype = ctypes.c_int
        lib.XConnectionNumber.argtypes = [ctypes.c_void_p]
        lib.XConnectionNumber.restype = ctypes.c_int
        lib.XPending.argtypes = [ctypes.c_void_p]
        lib.XPending.restype = ctypes.c_int
        lib.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        lib.XNextEvent.restype = ctypes.c_int
        lib.XFlush.argtypes = [ctypes.c_void_p]
        lib.XFlush.restype = ctypes.c_int
        lib.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
        lib.XSync.restype = ctypes.c_int
        lib.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
        lib.XInternAtom.restype = ctypes.c_ulong
        lib.XGetWindowProperty.argtypes = [
            ctypes.c_void_p,
            ctypes.c_ulong,
            ctypes.c_ulong,
            ctypes.c_long,
            ctypes.c_long,
            ctypes.c_int,
            ctypes.c_ulong,
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte)),
        ]
        lib.XGetWindowProperty.restype = ctypes.c_int
        self._net_wm_name_atom = None
        # 遍历窗口时目标可能刚好被销毁；静默 X 协议错误，避免刷屏。
        self._error_handler = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(
            lambda _display, _event: 0
        )
        lib.XSetErrorHandler.argtypes = [ctypes.c_void_p]
        lib.XSetErrorHandler.restype = ctypes.c_void_p
        lib.XSetErrorHandler(ctypes.cast(self._error_handler, ctypes.c_void_p))

    def open_display(self, display):
        return self.lib.XOpenDisplay(display.encode() if display else None)

    def close_display(self, display):
        self.lib.XCloseDisplay(display)

    def atom(self, display, name):
        return self.lib.XInternAtom(display, name.encode(), 0)

    def net_wm_name(self, display, window):
        """读取 _NET_WM_NAME（GTK/ToDesk 等窗口可能只设这个属性）。"""
        if self._net_wm_name_atom is None:
            self._net_wm_name_atom = self.atom(display, "_NET_WM_NAME")
        atom = self._net_wm_name_atom
        if not atom:
            return None
        actual_type = ctypes.c_ulong()
        actual_format = ctypes.c_int()
        nitems = ctypes.c_ulong()
        bytes_after = ctypes.c_ulong()
        prop = ctypes.POINTER(ctypes.c_ubyte)()
        status = self.lib.XGetWindowProperty(
            display,
            window,
            atom,
            0,
            1024,
            0,
            0,
            ctypes.byref(actual_type),
            ctypes.byref(actual_format),
            ctypes.byref(nitems),
            ctypes.byref(bytes_after),
            ctypes.byref(prop),
        )
        try:
            if status != 0 or not prop or actual_format.value != 8 or nitems.value == 0:
                return None
            raw = ctypes.string_at(prop, nitems.value)
            return raw.decode("utf-8", "replace").rstrip(chr(0))
        finally:
            if prop:
                self.lib.XFree(ctypes.cast(prop, ctypes.c_void_p))

    def window_name(self, display, window):
        name = ctypes.c_char_p()
        status = self.lib.XFetchName(display, window, ctypes.byref(name))
        try:
            if status and name.value:
                return name.value.decode("utf-8", "replace")
        finally:
            if status:
                self.lib.XFree(ctypes.cast(name, ctypes.c_void_p))
        # GTK/ToDesk 等窗口的 WM_NAME 是 COMPOUND_TEXT（XFetchName 只认 STRING），
        # 回退读 UTF8_STRING 类型的 _NET_WM_NAME。
        return self.net_wm_name(display, window)

    def window_size(self, display, window):
        root = ctypes.c_ulong()
        x = ctypes.c_int()
        y = ctypes.c_int()
        width = ctypes.c_uint()
        height = ctypes.c_uint()
        border = ctypes.c_uint()
        depth = ctypes.c_uint()
        status = self.lib.XGetGeometry(
            display,
            window,
            ctypes.byref(root),
            ctypes.byref(x),
            ctypes.byref(y),
            ctypes.byref(width),
            ctypes.byref(height),
            ctypes.byref(border),
            ctypes.byref(depth),
        )
        if not status:
            return None
        return width.value, height.value

    def children(self, display, window):
        root = ctypes.c_ulong()
        parent = ctypes.c_ulong()
        children = ctypes.POINTER(ctypes.c_ulong)()
        count = ctypes.c_uint()
        status = self.lib.XQueryTree(
            display,
            window,
            ctypes.byref(root),
            ctypes.byref(parent),
            ctypes.byref(children),
            ctypes.byref(count),
        )
        if not status:
            return []
        try:
            return [children[index] for index in range(count.value)]
        finally:
            if children:
                self.lib.XFree(ctypes.cast(children, ctypes.c_void_p))

    def find_windows(self, display, title, min_width=MIN_WIDTH, min_height=MIN_HEIGHT):
        """递归查找标题包含 title 且宽高达到阈值的窗口，返回 [(id, 标题, 宽, 高)]。"""
        wanted = title.lower()
        root = self.lib.XDefaultRootWindow(display)
        matches = []
        stack = [(root, 0)]
        visited = 0
        while stack:
            window, depth = stack.pop()
            visited += 1
            if visited > MAX_WINDOWS:
                break
            name = self.window_name(display, window)
            size = self.window_size(display, window)
            if name is not None and wanted in name.lower() and size is not None:
                if size[0] >= min_width and size[1] >= min_height:
                    matches.append((window, name, size[0], size[1]))
            if depth < MAX_TREE_DEPTH:
                stack.extend((child, depth + 1) for child in self.children(display, window))
        return matches


class XDamage:
    def __init__(self):
        self.lib = load_library("Xdamage")
        lib = self.lib
        lib.XDamageQueryExtension.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int),
        ]
        lib.XDamageQueryExtension.restype = ctypes.c_int
        lib.XDamageCreate.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int]
        lib.XDamageCreate.restype = ctypes.c_ulong
        lib.XDamageSubtract.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong]
        lib.XDamageSubtract.restype = None
        lib.XDamageDestroy.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        lib.XDamageDestroy.restype = None


def measure(x11, xdamage, display, window, title, width, height, seconds):
    event_base = ctypes.c_int()
    error_base = ctypes.c_int()
    if not xdamage.lib.XDamageQueryExtension(
        display, ctypes.byref(event_base), ctypes.byref(error_base)
    ):
        raise RuntimeError("X 服务器没有 DAMAGE 扩展")
    damage = xdamage.lib.XDamageCreate(display, window, DAMAGE_REPORT_NON_EMPTY)
    if not damage:
        raise RuntimeError("XDamageCreate 失败（窗口可能已销毁）")
    x11.lib.XSync(display, 0)

    fd = x11.lib.XConnectionNumber(display)
    event = ctypes.create_string_buffer(EVENT_BUFFER)
    notify = ctypes.cast(event, ctypes.POINTER(XDamageNotifyEvent))
    counts = []
    updates = 0
    last_event = None
    max_gap = 0.0

    def drain():
        nonlocal updates, last_event, max_gap
        while x11.lib.XPending(display):
            x11.lib.XNextEvent(display, event)
            if notify.contents.type != event_base.value + DAMAGE_NOTIFY:
                continue
            now = time.monotonic()
            if last_event is not None:
                max_gap = max(max_gap, now - last_event)
            last_event = now
            updates += 1
            xdamage.lib.XDamageSubtract(display, damage, 0, 0)
        x11.lib.XFlush(display)

    # 预热：等窗口映射/首次暴露的突发重绘过去，再开始计时。
    warmup_end = time.monotonic() + WARMUP
    while time.monotonic() < warmup_end:
        drain()
        wait = warmup_end - time.monotonic()
        if wait > 0:
            select.select([fd], [], [], wait)
    updates = 0
    last_event = None
    max_gap = 0.0

    print(f"窗口: 0x{window:x} \"{title}\" ({width}x{height})")
    print(f"采样: {seconds} 秒（预热 {int(WARMUP * 1000)} ms 不计入；每秒打印一行实际重绘次数）")
    next_tick = time.monotonic() + 1.0
    try:
        while len(counts) < seconds:
            drain()
            now = time.monotonic()
            if now >= next_tick:
                counts.append(updates)
                updates = 0
                print(f"[{len(counts):3d}s] {counts[-1]:3d} 次", flush=True)
                next_tick += 1.0
                continue
            wait = next_tick - now
            try:
                ready, _, _ = select.select([fd], [], [], wait)
            except InterruptedError:
                continue
            if ready:
                drain()
    except KeyboardInterrupt:
        print("", flush=True)
        print("已中断，输出已采样部分的统计。", flush=True)
    finally:
        xdamage.lib.XDamageDestroy(display, damage)
        x11.lib.XFlush(display)

    print_summary(window, title, width, height, counts, max_gap)
    return 0 if counts else 1


def print_summary(window, title, width, height, counts, max_gap):
    total = sum(counts)
    print()
    print("=== 汇总 ===")
    print(f"窗口: 0x{window:x} \"{title}\" ({width}x{height})")
    print(f"完整采样: {len(counts)} 秒，总更新: {total}")
    if not counts:
        print("没有完整秒的采样。")
        return
    ordered = sorted(counts)
    median = statistics.median(counts)
    p90 = ordered[max(0, math.ceil(len(ordered) * 0.9) - 1)]
    print(f"平均: {total / len(counts):.1f} 次/秒")
    print(f"中位: {median:.1f} 次/秒")
    print(f"p90:  {p90} 次/秒")
    print(f"最大: {max(counts)} 次/秒")
    if max_gap > 0:
        print(f"最大帧间隔: {max_gap * 1000.0:.1f} ms")
    else:
        print("最大帧间隔: n/a（没有连续两次更新）")
    if total == 0:
        print("提示: 静止窗口 0 次/秒是正常的；画面在动仍为 0 时检查 --title 是否匹配。")


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="用 X11 Damage 扩展统计窗口的真实刷新率",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    parser.add_argument(
        "--display",
        default=os.environ.get("DISPLAY") or ":1",
        help="X11 DISPLAY",
    )
    parser.add_argument("--seconds", type=int, default=10, help="采样秒数")
    parser.add_argument("--title", default="relay_udp", help="窗口标题子串（不区分大小写）")
    args = parser.parse_args(argv)
    if args.seconds < 1:
        parser.error("--seconds 必须 >= 1")

    try:
        x11 = Xlib()
    except OSError as exc:
        print(f"错误: 加载 libX11 失败: {exc}", file=sys.stderr)
        return 3
    display = x11.open_display(args.display)
    if not display:
        print(f"错误: 打不开 DISPLAY={args.display}（检查 DISPLAY/XAUTHORITY）", file=sys.stderr)
        return 1
    try:
        matches = x11.find_windows(display, args.title)
        if not matches:
            print(
                f"错误: 找不到标题包含 \"{args.title}\" 且宽高 >= {MIN_WIDTH}x{MIN_HEIGHT} 的窗口。",
                file=sys.stderr,
            )
            print("提示: 用 xwininfo -root -tree 或 xdotool search --name 查看实际标题。", file=sys.stderr)
            return 2
        matches.sort(key=lambda item: item[2] * item[3], reverse=True)
        if len(matches) > 1:
            print(f"匹配到 {len(matches)} 个窗口，取面积最大的一个。")
        window, title, width, height = matches[0]
        try:
            xdamage = XDamage()
        except OSError as exc:
            print(f"错误: 加载 libXdamage 失败: {exc}", file=sys.stderr)
            return 3
        try:
            return measure(x11, xdamage, display, window, title, width, height, args.seconds)
        except RuntimeError as exc:
            print(f"错误: {exc}", file=sys.stderr)
            return 3
    finally:
        x11.close_display(display)


if __name__ == "__main__":
    sys.exit(main())