"""Three-device managed-session smoke test on Windows or Linux/X11 (local sockets only).

First build lrc-host, lrc-client and lrc-relay in the selected --bin-dir.
"""
import argparse
from collections import deque
from contextlib import ExitStack
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode, unquote

sys.path.insert(0, str(Path(__file__).with_name("deploy")))
from directory import Directory, Handler


def decode(line):
    return [unquote(s) for s in line.split("\t")]


def start_child(stack, exe, args, source, events):
    options = {}
    if os.name == "nt":
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        startup.wShowWindow = subprocess.SW_HIDE
        options = dict(startupinfo=startup, creationflags=subprocess.CREATE_NO_WINDOW)
    proc = subprocess.Popen([exe, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
                            **options)

    def reader(stream, channel):
        for line in stream:
            events.put((source, channel, line.rstrip()))

    readers = [threading.Thread(target=reader, args=(stream, name), daemon=True)
               for stream, name in [(proc.stdout, "out"), (proc.stderr, "log")]]
    for thread in readers:
        thread.start()

    def close():
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=8)
        for thread in readers:
            thread.join(timeout=2)
        proc.stdin.close()
        proc.stdout.close()
        proc.stderr.close()
    stack.callback(close)
    return proc


def write(proc, line):
    proc.stdin.write(line + "\n")
    proc.stdin.flush()


def run(bins, display):
    events = Queue()
    traces = deque(maxlen=12)
    with tempfile.TemporaryDirectory() as temp, ExitStack() as stack:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as reserve:
            reserve.bind(("127.0.0.1", 0))
            signal = "127.0.0.1:" + str(reserve.getsockname()[1])
        backend = Directory(Path(temp) / "personal.sqlite", signal)
        password = secrets.token_urlsafe(24)
        backend.configure_account("test-account", password)
        http = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        http.directory = backend
        service = threading.Thread(target=http.serve_forever, daemon=True)
        service.start()
        stack.callback(service.join)
        stack.callback(http.shutdown)

        def api(action, expected_status=200, **args):
            conn = HTTPConnection(*http.server_address, timeout=5)
            try:
                conn.request("POST", f"/v1/{action}", urlencode(args))
                response = conn.getresponse()
                body = response.read().decode()
                if response.status != expected_status:
                    raise RuntimeError(f"{action} failed ({response.status}): {body}")
                return body
            finally:
                conn.close()

        labels = ("A", "B", "C")
        ids = {label: secrets.token_hex(16) for label in labels}
        tokens, rooms = {}, {}
        for label in labels:
            result = api("login", account="test-account", password=password,
                         device_id=ids[label], name="controller" if label == "A" else "同名电脑")
            tokens[label], rooms[label] = decode(result)
        assert len(set(rooms.values())) == 3

        start_child(stack, bins / ("lrc-relay.exe" if os.name == "nt" else "lrc-relay"), ["--udp", signal], "relay", events)
        hosts, viewers = {}, {}
        ready, ended = set(), set()
        active, paths, frame_counts, attempts = {}, {}, {}, {"B": 0, "C": 0}
        expected, connections, disconnected = {}, {"B": 0, "C": 0}, set()
        expected_paths = {"B": "direct_udp", "C": "relay_udp"}
        viewer_received = set()
        render_fps = {}
        next_beat = 0

        def launch_host(label):
            mode = "relay" if label == "C" else "auto"
            hosts[label] = start_child(stack, bins / ("lrc-host.exe" if os.name == "nt" else "lrc-host-linux"), [
                "--managed", "--listen", "127.0.0.1:0", "--display", str(display),
                *(["--audio", "off"] if os.name == "nt" else []),
                "--video", "off", "--stats", "--p2p", mode, "--signal", signal, "--room", rooms[label]
            ], label, events)

        for label in ("B", "C"):
            launch_host(label)

        def heartbeat():
            nonlocal next_beat
            for label in labels:
                api("heartbeat", token=tokens[label], allow="0" if label == "A" else "1",
                    ready=str(int(label in ready)), active_session=active.get(label, ""),
                    active_path=paths.get(label, ""))
            next_beat = time.monotonic() + 8

        def pump(timeout=0.1):
            if time.monotonic() >= next_beat:
                heartbeat()
            try:
                label, channel, line = events.get(timeout=timeout)
            except Empty:
                return
            if channel == "log":
                # No secrets are passed to child loggers. Keep only recent diagnostics.
                traces.append(f"{label}: {line}")
                return
            if label in hosts:
                parts = line.split()
                if parts == ["ready"]:
                    ready.add(label)
                elif parts == ["preparing"]:
                    ready.discard(label)
                elif parts[:1] == ["lookup"]:
                    attempts[label] += 1
                    if parts[1] != expected.get(label):
                        raise AssertionError(f"unexpected lookup on device {label}")
                    grant = decode(api("incoming", token=tokens[label], session=parts[1]))
                    assert grant[3] == ids[label]
                    write(hosts[label], f"grant {grant[0]} {grant[1]} {grant[9]}")
                elif parts[:1] == ["connected"]:
                    _, sid, path = parts
                    assert sid == expected[label]
                    assert path == expected_paths[label], f"host {label} chose {path}"
                    api("active", token=tokens[label], session=sid, path=path)
                    active[label], paths[label] = sid, path
                elif parts[:1] == ["disconnected"]:
                    active.pop(label, None)
                elif match := re.search(r"\bsent_frames=(\d+)", line):
                    frame_counts[label] = int(match[1])
            elif label.startswith("viewer-"):
                target = label[-1]
                if line.startswith("connected "):
                    if target in ended:
                        raise AssertionError("viewer reconnected after intentional termination")
                    _, path = line.split()
                    assert path == expected_paths[target], f"viewer for {target} chose {path}"
                    connections[target] += 1
                elif line == "disconnected":
                    disconnected.add(target)
                    viewer_received.discard(target)
                    render_fps.pop(target, None)
                elif line == "ended":
                    ended.add(target)
                elif line.startswith("failed ") or line == "closed":
                    raise RuntimeError(f"{label}: {line}")
                elif line.startswith("fps="):
                    stats = dict(field.split("=", 1) for field in line.split() if "=" in field)
                    if stats.get("path") == expected_paths[target]:
                        assert stats["mode"] == "blocks"
                        assert float(stats["udp_rtt"]) >= 0 and 0 <= int(stats["udp_loss"]) <= 1000
                        if int(stats["fps"]) > 0:
                            viewer_received.add(target)
                        fps = int(stats["render_fps"])
                        if fps > 0:
                            render_fps[target] = fps

        def until(condition, seconds, description):
            deadline = time.monotonic() + seconds
            while not condition():
                if time.monotonic() >= deadline:
                    raise TimeoutError(description + "\n" + "\n".join(traces))
                for name, proc in {**hosts, **viewers}.items():
                    if proc.poll() is not None:
                        raise RuntimeError(f"{name} exited ({proc.returncode})\n" + "\n".join(traces))
                pump()

        until(lambda: len(ready) == 2, 15, "host registration")
        heartbeat()
        for label in ("B", "C"):
            grant = decode(api("allocate", token=tokens["A"], target=ids[label]))
            sid, key, _, target, name, relay, room, tcp, tunnel, _ = grant
            assert (target, name, relay, room) == (ids[label], "同名电脑", signal, rooms[label])
            assert not tcp and not tunnel
            expected[label] = sid
            viewer = start_child(stack, bins / ("lrc-client.exe" if os.name == "nt" else "lrc-client-linux"), ["--managed", "--title", name],
                                 "viewer-" + label, events)
            viewers[label] = viewer
            write(viewer, f"{sid} {key} {relay} {room} - -")
            until(lambda: active.get(label) == sid and connections[label] == 1, 30, f"{label} mutual handshake")
            until(lambda: frame_counts.get(label, 0) > 0 and label in viewer_received and label in render_fps, 15,
                  f"{label} captured and presented a frame")
            print(f"{label} selected room {room}, both peers authenticated via {paths[label]}, "
                  f"sent_frames={frame_counts[label]}, render_fps={render_fps[label]}", flush=True)
            if label == "B":
                # Simulate loss of the transport. The original viewport stays open,
                # and the replacement host asks its supervisor for the same grant.
                lost_at = time.monotonic()
                hosts[label].kill()
                hosts[label].wait(timeout=5)
                active.pop(label)
                ready.discard(label)
                api("disconnected", token=tokens[label], session=sid)
                busy = api("allocate", expected_status=409, token=tokens["C"], target=target)
                assert busy == "设备使用中"
                launch_host(label)
                until(lambda: active.get(label) == sid and connections[label] == 2, 30, "B reconnect")
                assert label in disconnected and viewer.poll() is None
                until(lambda: label in viewer_received and label in render_fps, 15, "B presented a frame after reconnect")
                print(f"B restored original authorization in {time.monotonic() - lost_at:.1f}s; "
                      "C observed busy", flush=True)
            api("end", token=tokens[label], session=sid)
            write(hosts[label], "revoke " + sid)
            until(lambda: label in ended, 12, f"{label} viewer received intentional end")
            active.pop(label, None)
            if label == "B":
                attempts_at_end = dict(attempts)
                until_time = time.monotonic() + 31
                until(lambda: time.monotonic() >= until_time, 33, "observe open viewer")
                assert attempts == attempts_at_end and viewer.poll() is None
                print("B viewer remained open for 31 seconds after end; no further host lookup", flush=True)
        print("PASS two same-name targets selected by device ID", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path(__file__).resolve().parents[1] / "target" / "debug")
    parser.add_argument("--display", default="0" if os.name == "nt" else os.environ.get("DISPLAY", ":0"))
    args = parser.parse_args()
    run(args.bin_dir.resolve(), args.display)
