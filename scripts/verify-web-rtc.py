"""Exercise WebRTC and both UDP fallbacks with Chrome and an isolated X11 desktop.

Run from the workspace root with the release binaries in target/release (including
lrc-webrtc). Requires Playwright for Node, Chrome, openssl, Xvfb, Tk and xdotool.
Optionally set LRC_TEST_STUN=stun:IPv4:port to check a real STUN server and
the helper's signaling interface. Set LRC_TEST_IDLE_SECONDS=65 to suspend
browser JS across host and gateway timeouts. Accounts and desktop stay local.
"""
import contextlib
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/deploy"))
from directory import Directory, Handler, Refusal


def free_address(kind=socket.SOCK_STREAM):
    with socket.socket(type=kind) as sock:
        sock.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{sock.getsockname()[1]}"


# A click must travel to the test host and cause *new pixels* in Chrome.
# Keep the desktop completely idle between clicks, including after a lost delta.
CLICK_DESKTOP = """
import tkinter as tk
root = tk.Tk()
root.overrideredirect(True)
root.geometry(f'{root.winfo_screenwidth()}x{root.winfo_screenheight()}+0+0')
root.configure(bg='#157ea6')
def clicked(event):
    root.configure(bg='#bb5511' if root.cget('bg') == '#157ea6' else '#157ea6')
root.bind('<ButtonPress-1>', clicked)
root.update()
print('ready', flush=True)
root.mainloop()
"""


def exercise(mode, temp, stack):
    bins = ROOT / "target/release"
    signal = free_address(socket.SOCK_DGRAM)
    desktop = free_address()
    web = free_address()
    cert, key = temp / "test.crt", temp / "test.key"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
                    "-keyout", key, "-out", cert], check=True, stderr=subprocess.DEVNULL)
    directory = Directory(temp / "test.sqlite", signal)
    password = secrets.token_hex(12)
    directory.configure_account("test", password)
    target_id = secrets.token_hex(16)
    token, room = directory.dispatch("login", dict(account="test", password=password,
                                     device_id=target_id, name="Xvfb")).split("\t")
    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
    server.directory = directory
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    endpoint = f"https://127.0.0.1:{server.server_port}"
    env = dict(PATH=os.environ["PATH"], HOME=str(temp), NO_PROXY="*", SSL_CERT_FILE=str(cert),
               CURL_CA_BUNDLE=str(cert), RUST_LOG="lrc_web=info")

    def start(*args, stdout=subprocess.DEVNULL):
        child = stack.enter_context(subprocess.Popen(args, cwd=temp, env=env, text=True, bufsize=1,
                                                    stdin=subprocess.PIPE, stdout=stdout))
        stack.callback(child.terminate)
        return child

    size = "1920x1080x24" if mode == "legacy" else "800x600x24"
    display = start("Xvfb", "-displayfd", "1", "-screen", "0", size, "-nolisten", "tcp",
                    "-noreset", stdout=subprocess.PIPE)
    num = display.stdout.readline().strip()
    assert num.isdigit()
    env["DISPLAY"] = ":" + num
    surface = start(sys.executable, "-c", CLICK_DESKTOP, stdout=subprocess.PIPE)
    assert surface.stdout.readline().strip() == "ready"
    start(bins / "lrc-relay", "--udp", signal)
    # Same host for direct/local cases. Even a working loopback listener
    # must be ignored if the chosen target is a different machine.
    own_id = target_id if mode in ("direct", "retry", "local_timeout", "local_drop") else secrets.token_hex(16)
    prefs = temp / ".config/lrc/personal-device.txt"
    prefs.parent.mkdir(parents=True, exist_ok=True)
    prefs.write_text(f"{own_id}\ntrue\nfalse\nfalse\n")
    env["LRC_WEB_LOCAL_PORT"] = desktop.split(":")[1]
    start(bins / "lrc-web", "--listen", web, "--directory", endpoint)
    host = start(bins / "lrc-host-linux", "--managed", "--listen", desktop, "--display", env["DISPLAY"],
                 "--video", "off", "--p2p", "relay" if mode == "legacy" else "auto",
                 "--signal", signal, "--room", room, stdout=subprocess.PIPE)
    connected = []
    ready = threading.Event()
    done = threading.Event()

    def supervise():
        active = {}
        for line in host.stdout:
            if done.is_set():
                return
            args = line.split()
            try:
                if args == ["ready"]:
                    # The relay periodically re-registers even while a TCP
                    # desktop is active. Report that desktop like the panel
                    # does, or the directory starts the recovery countdown.
                    directory.dispatch("heartbeat", dict(token=token, allow="1", ready="1", **active))
                    ready.set()
                elif args[:1] == ["lookup"]:
                    grant = directory.dispatch("incoming", dict(token=token, session=args[1]))
                    fields = [unquote(s) for s in grant.split("\t")]
                    host.stdin.write(f"grant {fields[0]} {fields[1]} {fields[9]}\n")
                    host.stdin.flush()
                elif args[:1] == ["connected"]:
                    directory.dispatch("active", dict(token=token, session=args[1], path=args[2]))
                    active = dict(active_session=args[1], active_path=args[2])
                    with directory.connection() as db:
                        connected.append(db.execute("SELECT id,path FROM session").fetchone())
                elif args[:1] == ["disconnected"]:
                    active = {}
                    directory.dispatch("disconnected", dict(token=token, session=args[1]))
            except Refusal as exc:
                if exc.status != 410:
                    raise

    threading.Thread(target=supervise, daemon=True).start()
    stack.callback(done.set)
    assert ready.wait(8), "isolated host did not start"
    if mode != "legacy":
        stun = os.environ.get("LRC_TEST_STUN")
        if stun:
            env["LRC_UDP_INTERFACE"] = "signal"
        helper = start(bins / "lrc-webrtc")
        helper.stdin.write(json.dumps(dict(directory=endpoint, token=token, local=desktop,
                                           stun=stun or "stun:" + signal)) + "\n")
        helper.stdin.flush()
        with directory.rtc.changed:
            assert directory.rtc.changed.wait_for(lambda: bool(directory.rtc.polls), 6), "missing rtcwait"
    subprocess.run(["node", ROOT / "scripts/verify-web-rtc.cjs", "http://" + web, mode],
                   input=password, text=True, check=True, timeout=50 + int(os.environ.get("LRC_TEST_IDLE_SECONDS", "0")),
                   env=dict(os.environ, DISPLAY=env["DISPLAY"], HOME=str(temp)))
    paths = [r["path"] for r in connected]
    assert paths == {"direct": ["webrtc"], "broken": ["direct_udp"], "drop": ["webrtc", "direct_udp"],
                     "retry": ["webrtc"], "local_timeout": ["tcp"], "local_drop": ["webrtc", "tcp"],
                     "legacy": ["relay_udp"]}[mode], paths
    assert len({r["id"] for r in connected}) == 1
    with directory.connection() as db:
        assert db.execute("SELECT count(*) FROM session").fetchone()[0] == 0
        assert db.execute("SELECT count(*) FROM rtc").fetchone()[0] == 0
        assert db.execute("SELECT count(*) FROM device").fetchone()[0] == 1
    print("PASS", mode, paths, flush=True)


if __name__ == "__main__":
    for case in sys.argv[1:] or ["direct", "retry", "local_timeout", "local_drop", "broken", "drop", "legacy"]:
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as children:
            exercise(case, Path(folder), children)
