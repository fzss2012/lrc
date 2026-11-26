#!/usr/bin/env python3
"""给指定 X11 窗口发 WM_DELETE_WINDOW（等价于点标题栏的关闭按钮）。

xdotool windowclose 是 XDestroyWindow（直接销毁，不走 WM 协议），
不能用来验证"关窗缩后台"；这里用 libX11 的 XSendEvent 发标准 ClientMessage。
"""
import ctypes
import ctypes.util
import sys

lib = ctypes.CDLL(ctypes.util.find_library("X11"))
lib.XOpenDisplay.restype = ctypes.c_void_p
lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
lib.XInternAtom.restype = ctypes.c_ulong
lib.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
lib.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
lib.XFlush.argtypes = [ctypes.c_void_p]
lib.XCloseDisplay.argtypes = [ctypes.c_void_p]


def send_wm_delete(display_name: str, window: int) -> int:
    dpy = lib.XOpenDisplay(display_name.encode())
    if not dpy:
        raise SystemExit("XOpenDisplay 失败")
    wm_protocols = lib.XInternAtom(dpy, b"WM_PROTOCOLS", 0)
    wm_delete = lib.XInternAtom(dpy, b"WM_DELETE_WINDOW", 0)
    ev = ctypes.create_string_buffer(192)

    def put(off, val, fmt="i"):
        ctypes.memmove(ctypes.byref(ev, off), ctypes.byref(ctypes.c_int(val)), 4) if fmt == "i" else ctypes.memmove(ctypes.byref(ev, off), ctypes.byref(ctypes.c_ulong(val)), 8)

    put(0, 33)                      # XClientMessage
    put(16, 1)                      # send_event
    ctypes.memmove(ctypes.byref(ev, 24), ctypes.byref(ctypes.c_void_p(dpy)), 8)
    put(32, window, "l")            # window
    put(40, wm_protocols, "l")      # message_type
    put(48, 32)                     # format
    put(56, wm_delete, "l")         # data.l[0] = WM_DELETE_WINDOW
    put(64, 0, "l")                 # data.l[1] = CurrentTime
    ok = lib.XSendEvent(dpy, window, 0, 0, ev)
    lib.XFlush(dpy)
    lib.XCloseDisplay(dpy)
    return ok


if __name__ == "__main__":
    if len(sys.argv) != 3:
        print("用法: wm_delete.py <DISPLAY> <WINDOW_ID(十进制)>", file=sys.stderr)
        sys.exit(2)
    sys.exit(0 if send_wm_delete(sys.argv[1], int(sys.argv[2])) else 1)
