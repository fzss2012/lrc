"""Personal LRC device directory. Serve on loopback behind the bundled TLS proxy."""

import argparse
import contextlib
import getpass
import hashlib
import hmac
import ipaddress
import os
from pathlib import Path
import re
import secrets
import sqlite3
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qsl, quote


WINDOW = 30
MAX_BODY = 16_384
TRANSPORT_PATHS = {"direct_udp", "relay_udp", "tcp", "ssh_tunnel"}
SCHEMA = """
CREATE TABLE IF NOT EXISTS account (
    name TEXT PRIMARY KEY, salt BLOB NOT NULL, verifier BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS device (
    owner TEXT NOT NULL REFERENCES account(name), id TEXT NOT NULL, name TEXT NOT NULL,
    room INTEGER NOT NULL UNIQUE, token_hash BLOB UNIQUE, last_seen INTEGER NOT NULL,
    online INTEGER NOT NULL DEFAULT 0, allow INTEGER NOT NULL DEFAULT 0,
    ready INTEGER NOT NULL DEFAULT 0, tcp TEXT NOT NULL DEFAULT '', tunnel TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (owner, id)
);
CREATE TABLE IF NOT EXISTS session (
    id TEXT PRIMARY KEY, owner TEXT NOT NULL, controller TEXT NOT NULL, target TEXT NOT NULL,
    phase TEXT NOT NULL, path TEXT NOT NULL DEFAULT '', deadline INTEGER, issued INTEGER NOT NULL DEFAULT 0,
    UNIQUE(owner, target),
    FOREIGN KEY (owner, controller) REFERENCES device(owner, id),
    FOREIGN KEY (owner, target) REFERENCES device(owner, id)
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value BLOB NOT NULL);
"""


class Refusal(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


def row(*values):
    return "\t".join(quote(str(value), safe="") for value in values)


def validate_name(value):
    if not value or value != value.strip() or len(value) > 128 or not value.isprintable():
        raise Refusal(400, "名称须为 1 至 128 个可显示字符")
    return value


def verifier(password, salt):
    return hashlib.scrypt(password.encode(), salt=salt, n=32768, r=8, p=1, maxmem=64 << 20)


def usable_endpoint(address, signal):
    if not address:
        return ""
    try:
        host, raw_port = address.rsplit(":", 1)
        if "%" in host or not re.fullmatch(r"[0-9]{1,5}", raw_port):
            return ""
        if host.startswith("[") and host.endswith("]"):
            host = host[1:-1]
        elif ":" in host:
            return ""
        ip = ipaddress.ip_address(host)
        if ip.version == 6 and ip.ipv4_mapped:
            ip = ip.ipv4_mapped
        port = int(raw_port)
        if not 0 < port < 65536 or ip.is_loopback or ip.is_unspecified or ip.is_multicast or ip.is_link_local:
            return ""
        if ip.version == 4 and (int(ip) >> 24 == 0 or ip.is_reserved):
            return ""
        normalized = f"[{ip}]:{port}" if ip.version == 6 else f"{ip}:{port}"
        return "" if normalized == signal else normalized
    except ValueError:
        return ""


class Directory:
    def __init__(self, path, signal, clock=time.time):
        self.path = path
        self.signal = signal
        self.clock = clock
        with self.connection() as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.executescript(SCHEMA)
            db.execute("INSERT OR IGNORE INTO settings VALUES ('session_key',?)", (secrets.token_bytes(32),))
            self.key = db.execute("SELECT value FROM settings WHERE key='session_key'").fetchone()[0]

    @contextlib.contextmanager
    def connection(self):
        db = sqlite3.connect(self.path, timeout=5, isolation_level=None)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        try:
            with db:
                yield db
        finally:
            db.close()

    def configure_account(self, name, password):
        name = validate_name(name)
        if not password or len(password.encode()) > 2048:
            raise ValueError("密码须为 1 至 2048 字节")
        salt = secrets.token_bytes(16)
        digest = verifier(password, salt)
        with self.connection() as db:
            db.execute("BEGIN IMMEDIATE")
            db.execute("""INSERT INTO account VALUES(?,?,?) ON CONFLICT(name) DO UPDATE SET
                salt=excluded.salt, verifier=excluded.verifier""", (name, salt, digest))
            db.execute("UPDATE device SET token_hash=NULL, online=0 WHERE owner=?", (name,))
            db.execute("DELETE FROM session WHERE owner=?", (name,))

    @staticmethod
    def stop_sessions(db, owner, device_id):
        db.execute("DELETE FROM session WHERE owner=? AND (target=? OR controller=?)",
                   (owner, device_id, device_id))

    def revoke(self, owner, device_id):
        with self.connection() as db:
            db.execute("BEGIN IMMEDIATE")
            self.stop_sessions(db, owner, device_id)
            return db.execute("UPDATE device SET token_hash=NULL, online=0 WHERE owner=? AND id=?",
                              (owner, device_id)).rowcount == 1

    def login(self, db, fields, now):
        owner = validate_name(fields["account"])
        name = validate_name(fields["name"])
        device_id = fields["device_id"]
        password = fields["password"]
        if not re.fullmatch(r"[0-9A-Za-z-]{16,64}", device_id):
            raise Refusal(400, "无效的设备标识")
        if len(password.encode()) > 2048:
            raise Refusal(401, "账号或密码错误")
        account = db.execute("SELECT salt,verifier FROM account WHERE name=?", (owner,)).fetchone()
        digest = verifier(password, account["salt"] if account else bytes(16))
        if not account or not hmac.compare_digest(digest, account["verifier"]):
            raise Refusal(401, "账号或密码错误")
        # Verify the account still exists and its password has not rotated during the KDF.
        db.execute("BEGIN IMMEDIATE")
        if not db.execute("SELECT 1 FROM account WHERE name=? AND verifier=?", (owner, digest)).fetchone():
            raise Refusal(401, "账号或密码错误")
        token = secrets.token_hex(32)
        token_hash = hashlib.sha256(token.encode()).digest()
        existing = db.execute("SELECT room FROM device WHERE owner=? AND id=?", (owner, device_id)).fetchone()
        if existing:
            room = existing["room"]
            self.stop_sessions(db, owner, device_id)
            db.execute("""UPDATE device SET token_hash=?, last_seen=?, online=1,
                allow=0, ready=0, tcp='', tunnel='' WHERE owner=? AND id=?""",
                       (token_hash, now, owner, device_id))
        else:
            room = 1 + secrets.randbelow(2**32 - 1)
            while db.execute("SELECT 1 FROM device WHERE room=?", (room,)).fetchone():
                room = 1 + secrets.randbelow(2**32 - 1)
            db.execute("""INSERT INTO device(owner,id,name,room,token_hash,last_seen,online)
                VALUES (?,?,?,?,?,?,1)""", (owner, device_id, name, room, token_hash, now))
        return row(token, room)

    @staticmethod
    def status(device, busy, now):
        if not device["online"] or now - device["last_seen"] >= WINDOW:
            return "offline"
        if not device["allow"]:
            return "disabled"
        if busy:
            return "busy"
        return "available" if device["ready"] else "preparing"

    def snapshot(self, db, owner, actor, now):
        lines = [row("snapshot", now)]
        sessions = db.execute("""SELECT * FROM session WHERE owner=?
            AND (deadline IS NULL OR deadline>?)""", (owner, now)).fetchall()
        busy = {s["target"] for s in sessions}
        for d in db.execute("SELECT * FROM device WHERE owner=? ORDER BY name,id", (owner,)):
            lines.append(row("device", d["id"], d["name"], self.status(d, d["id"] in busy, now),
                             d["last_seen"], d["room"]))
        for s in sessions:
            if actor in (s["controller"], s["target"]):
                lines.append(row("session", s["id"], s["controller"], s["target"], s["phase"], s["path"]))
        return "\n".join(lines)

    def heartbeat(self, db, actor, fields, now):
        owner, identity = actor["owner"], actor["id"]
        allow, ready = fields["allow"], fields["ready"]
        if allow not in ("0", "1") or ready not in ("0", "1"):
            raise Refusal(400, "无效的设备状态")
        db.execute("""UPDATE device SET online=1, last_seen=?, allow=?, ready=?, tcp=?, tunnel=?
            WHERE owner=? AND id=?""", (now, allow, ready, usable_endpoint(fields.get("tcp"), self.signal),
            usable_endpoint(fields.get("tunnel"), self.signal), owner, identity))
        if allow == "0":
            db.execute("DELETE FROM session WHERE owner=? AND target=?", (owner, identity))
        else:
            active = fields.get("active_session", "")
            path = fields.get("active_path", "")
            if active and path in TRANSPORT_PATHS:
                # The authenticated target can attest that a transport stayed live
                # through a directory outage after its grant lookup. Cancellation
                # deletes the record and a newer allocation replaces an expired one.
                db.execute("""UPDATE session SET phase='active', path=?, deadline=NULL
                    WHERE owner=? AND target=? AND id=? AND issued=1""", (path, owner, identity, active))
            # Recover from an unclean host exit, even if the directory was unavailable
            # at the time. A transport that is still authenticated survives an outage.
            deadline = min(now, actor["last_seen"] + WINDOW) + WINDOW
            db.execute("""UPDATE session SET phase='recovering', deadline=? WHERE owner=? AND target=?
                AND phase='active' AND id!=?""", (deadline, owner, identity, active))
            db.execute("DELETE FROM session WHERE owner=? AND target=? AND deadline<=?", (owner, identity, now))
        return self.snapshot(db, owner, identity, now)

    def grant(self, session, target, now):
        secret = hmac.new(self.key, session["id"].encode(), hashlib.sha256).hexdigest()
        ttl = session["deadline"] - now if session["deadline"] is not None else WINDOW
        return row(session["id"], secret, session["controller"], target["id"], target["name"],
                   self.signal, target["room"], target["tcp"], target["tunnel"], ttl)

    def allocate(self, db, actor, target_id, now):
        owner = actor["owner"]
        target = db.execute("SELECT * FROM device WHERE owner=? AND id=?", (owner, target_id)).fetchone()
        if not target or target_id == actor["id"]:
            raise Refusal(404, "目标设备不可用")
        db.execute("DELETE FROM session WHERE owner=? AND target=? AND deadline<=?", (owner, target_id, now))
        busy = db.execute("SELECT 1 FROM session WHERE owner=? AND target=?", (owner, target_id)).fetchone()
        status = self.status(target, busy, now)
        if status != "available":
            raise Refusal(409, {"busy": "设备使用中", "offline": "设备已离线",
                               "disabled": "被控已关闭", "preparing": "设备正在准备"}[status])
        sid = secrets.token_hex(16)
        db.execute("""INSERT INTO session (id,owner,controller,target,phase,deadline)
            VALUES (?,?,?,?,'pending',?)""", (sid, owner, actor["id"], target_id, now + WINDOW))
        return self.grant(db.execute("SELECT * FROM session WHERE id=?", (sid,)).fetchone(), target, now)

    def dispatch(self, action, fields):
        now = int(self.clock())
        with self.connection() as db:
            if action == "login":
                return self.login(db, fields, now)
            db.execute("BEGIN IMMEDIATE")
            token_hash = hashlib.sha256(fields["token"].encode()).digest()
            actor = db.execute("SELECT * FROM device WHERE token_hash=?", (token_hash,)).fetchone()
            if not actor:
                raise Refusal(401, "本机登录已失效")
            owner, identity = actor["owner"], actor["id"]
            if action == "heartbeat":
                return self.heartbeat(db, actor, fields, now)
            if action == "rename":
                db.execute("UPDATE device SET name=? WHERE owner=? AND id=?",
                           (validate_name(fields["name"]), owner, identity))
            elif action in ("logout", "offline"):
                self.stop_sessions(db, owner, identity)
                db.execute("UPDATE device SET online=0,last_seen=? WHERE owner=? AND id=?", (now, owner, identity))
                if action == "logout":
                    db.execute("UPDATE device SET token_hash=NULL WHERE owner=? AND id=?", (owner, identity))
            elif action == "allocate":
                return self.allocate(db, actor, fields["target"], now)
            elif action in ("incoming", "active", "disconnected", "end"):
                sid = fields["session"]
                session = db.execute("SELECT * FROM session WHERE owner=? AND id=?", (owner, sid)).fetchone()
                expired = session and session["deadline"] is not None and session["deadline"] <= now
                if not session or (expired and action != "end"):
                    if action == "end":
                        return ""
                    raise Refusal(410, "对方已结束会话或连接授权已到期")
                if action == "end" and identity in (session["controller"], session["target"]):
                    db.execute("DELETE FROM session WHERE id=?", (sid,))
                elif identity != session["target"] or action == "end":
                    raise Refusal(403, "无权操作此会话")
                elif action == "incoming":
                    if not actor["allow"] or self.status(actor, True, now) == "offline":
                        raise Refusal(409, "设备不可用")
                    db.execute("UPDATE session SET issued=1 WHERE id=?", (sid,))
                    return self.grant(session, actor, now)
                elif action == "active":
                    if not actor["allow"] or not session["issued"] or fields["path"] not in TRANSPORT_PATHS:
                        raise Refusal(409, "画面传输不可用")
                    db.execute("UPDATE session SET phase='active',path=?,deadline=NULL WHERE id=?",
                               (fields["path"], sid))
                elif action == "disconnected":
                    db.execute("""UPDATE session SET phase='recovering', deadline=?
                        WHERE id=? AND phase='active'""", (now + WINDOW, sid))
            else:
                raise Refusal(404, "未知目录操作")
            return ""


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        try:
            route = re.fullmatch(r"/v1/([a-z]+)", self.path)
            if not route:
                raise Refusal(404, "未知目录操作")
            size = int(self.headers.get("Content-Length", "-1"))
            if size < 0 or size > MAX_BODY:
                raise Refusal(400, "请求过长")
            fields = parse_qsl(self.rfile.read(size).decode("ascii"), keep_blank_values=True,
                               strict_parsing=True, errors="strict", max_num_fields=16)
            if len(dict(fields)) != len(fields):
                raise Refusal(400, "重复字段")
            response = self.server.directory.dispatch(route[1], dict(fields))
            status = 200
        except Refusal as exc:
            status, response = exc.status, str(exc)
        except (ValueError, KeyError, UnicodeError):
            status, response = 400, "无效字段"
        except sqlite3.Error:
            status, response = 503, "目录暂不可用"
        data = response.encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, fmt, *args):
        # Account names, tokens and grant material must stay out of access logs.
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True, help="private SQLite database path")
    parser.add_argument("--config", type=Path, default=Path(__file__).with_name("personal-remote.env"))
    commands = parser.add_subparsers(required=True, dest="command")
    commands.add_parser("account", help="create account or rotate password").add_argument("name")
    revoke = commands.add_parser("revoke", help="revoke one device's credential and sessions")
    revoke.add_argument("name")
    revoke.add_argument("device_id")
    commands.add_parser("serve").add_argument("--port", type=int, default=8788)
    args = parser.parse_args()
    os.umask(0o077)
    config = dict(line.strip().split("=", 1) for line in args.config.read_text().splitlines()
                  if line.strip() and not line.startswith("#"))
    directory = Directory(args.db, config["SIGNAL_ENDPOINT"])
    if args.command == "account":
        password = getpass.getpass("Account password: ")
        if password != getpass.getpass("Confirm password: "):
            parser.exit(1, "Passwords do not match\n")
        directory.configure_account(args.name, password)
    elif args.command == "revoke":
        if not directory.revoke(args.name, args.device_id):
            parser.exit(1, "Device not found\n")
    else:
        with ThreadingHTTPServer(("127.0.0.1", args.port), Handler) as server:
            server.directory = directory
            server.serve_forever()


if __name__ == "__main__":
    main()
