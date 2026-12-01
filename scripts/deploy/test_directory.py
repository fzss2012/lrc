import concurrent.futures
import http.client
import tempfile
import threading
import unittest
from pathlib import Path
from urllib.parse import urlencode, unquote
from http.server import ThreadingHTTPServer

from directory import Directory, Handler, Refusal, WINDOW, usable_endpoint


def fields(line):
    return [unquote(s) for s in line.split("\t")]


class DirectoryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "account.sqlite"
        self.now = 2000
        self.signal = "203.0.113.1:7801"
        self.reopen()
        self.directory.configure_account("personal", "中文+%& pass")
        self.devices = [str(i) * 16 for i in range(1, 4)]
        self.tokens = [self.login(d) for d in self.devices]
        for i in range(3):
            self.beat(i)

    def reopen(self):
        self.directory = Directory(self.path, self.signal, clock=lambda: self.now)

    def login(self, device, owner="personal", password="中文+%& pass"):
        reply = self.directory.dispatch("login", dict(account=owner, password=password, device_id=device, name="同名 +&"))
        return fields(reply)[0]

    def act(self, who, action, **args):
        return self.directory.dispatch(action, dict(token=self.tokens[who], **args))

    def beat(self, who, allow="1", ready="1", **args):
        return [fields(line) for line in self.act(who, "heartbeat", allow=allow, ready=ready, **args).splitlines()]

    def allocate(self, who=0, target=1):
        return fields(self.act(who, "allocate", target=self.devices[target]))

    def test_identity_rename_offline_and_restart(self):
        self.act(1, "rename", name="家里台式机")
        self.act(1, "offline")
        self.reopen()
        devices = {r[1]: r for r in self.beat(0) if r[0] == "device"}
        self.assertEqual(len(devices), 3)
        self.assertEqual(len({d[5] for d in devices.values()}), 3)
        original = devices[self.devices[1]]
        self.assertEqual(original[2:5], ["家里台式机", "offline", "2000"])
        self.now += 2
        self.assertEqual(self.beat(1)[0], ["snapshot", "2002"])
        self.assertEqual(self.allocate()[4:7], ["家里台式机", self.signal, original[5]])
        self.now += WINDOW
        with self.assertRaisesRegex(Refusal, "离线"):
            self.allocate()

    def test_roles_cancel_disconnect_and_timeout(self):
        self.beat(1, tcp="10.2.3.4:7800", tunnel="127.0.0.1:7801")
        grant = self.allocate()
        sid = grant[0]
        self.assertEqual(grant[2:4], self.devices[:2])
        self.assertEqual(grant[7:], ["10.2.3.4:7800", "", "30"])
        self.assertEqual(fields(self.act(1, "incoming", session=sid)), grant)
        self.assertEqual(len(sid), 32)
        for action in ["active", "incoming", "disconnected", "end"]:
            with self.assertRaises(Refusal) as err:
                self.act(2, action, session=sid, path="direct_udp")
            self.assertEqual(err.exception.status, 403)
        with self.assertRaises(Refusal):
            self.act(0, "incoming", session=sid)
        self.act(1, "active", session=sid, path="direct_udp")
        self.now += 300  # directory outage; the transport remained healthy
        rows = self.beat(1, active_session=sid)
        self.assertIn(["session", sid, *self.devices[:2], "active", "direct_udp"], rows)
        self.act(1, "disconnected", session=sid)
        self.now += 29
        self.beat(1)
        self.assertEqual(fields(self.act(1, "incoming", session=sid))[-1], "1")
        self.act(1, "active", session=sid, path="relay_udp")
        with self.assertRaisesRegex(Refusal, "使用中"):
            self.allocate(2)
        self.act(1, "disconnected", session=sid)
        self.now += WINDOW
        self.beat(1)
        with self.assertRaises(Refusal):
            self.act(1, "incoming", session=sid)
        replacement = self.allocate(2)
        self.assertNotEqual(replacement[:2], grant[:2])
        self.act(2, "end", session=replacement[0])
        with self.assertRaises(Refusal):
            self.act(1, "incoming", session=replacement[0])

    def test_simultaneous_selection_and_inbound_switch(self):
        def compete(i):
            try:
                return self.allocate(i)
            except Refusal as exc:
                self.assertEqual(exc.status, 409)
                return None
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            grants = [g for g in pool.map(compete, (0, 2)) if g]
        self.assertEqual(len(grants), 1)
        self.beat(1, allow="0")
        with self.assertRaisesRegex(Refusal, "已关闭"):
            self.allocate()
        with self.assertRaises(Refusal):
            self.act(1, "incoming", session=grants[0][0])
        self.assertEqual(self.allocate(1, 2)[3], self.devices[2])

    def test_directory_restart_between_transport_authentication_and_active_report(self):
        sid = self.allocate()[0]
        self.act(1, "incoming", session=sid)
        self.now += 600
        self.reopen()
        self.beat(0)
        with self.assertRaises(Refusal):
            self.act(1, "incoming", session=sid)
        rows = self.beat(1, active_session=sid, active_path="direct_udp")
        self.assertIn(["session", sid, *self.devices[:2], "active", "direct_udp"], rows)
        self.act(0, "end", session=sid)
        self.assertFalse(any(r[0] == "session" for r in self.beat(1, active_session=sid, active_path="direct_udp")))

    def test_account_and_device_boundaries(self):
        self.directory.configure_account("other", "other password")
        alien = self.login(self.devices[1], "other", "other password")
        rows = self.directory.dispatch("heartbeat", dict(token=alien, allow="1", ready="1")).splitlines()
        self.assertEqual(len(rows), 2)
        with self.assertRaises(Refusal):
            self.directory.dispatch("allocate", dict(token=alien, target=self.devices[0]))
        with self.assertRaises(Refusal) as err:
            self.login(self.devices[0], password="wrong")
        self.assertEqual(err.exception.status, 401)
        grant = self.allocate()
        with self.assertRaises(Refusal):
            self.directory.dispatch("incoming", dict(token=alien, session=grant[0]))
        self.act(1, "logout")
        with self.assertRaises(Refusal) as err:
            self.beat(1)
        self.assertEqual(err.exception.status, 401)
        self.beat(0)
        self.assertTrue(self.directory.revoke("personal", self.devices[2]))
        with self.assertRaises(Refusal):
            self.beat(2)

    def test_pending_expiry_and_unsuitable_endpoints(self):
        sid = self.allocate()[0]
        self.now += WINDOW
        self.beat(1)
        with self.assertRaises(Refusal):
            self.act(1, "incoming", session=sid)
        for address in ("localhost:22", "myssh", "::1:1", "[::1]:22", "[::ffff:127.0.0.1]:22",
                        "10.0.0.1:0", "0.0.0.0:22", "127.4.5.6:22", "255.255.255.255:1", self.signal):
            self.assertEqual(usable_endpoint(address, self.signal), "", address)
        self.assertEqual(usable_endpoint("[2001:db8::1]:443", self.signal), "[2001:db8::1]:443")

    def test_wire_login_and_status_codes(self):
        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server.directory = self.directory
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                connection = http.client.HTTPConnection(*server.server_address, timeout=3)
                for password, status in (("bad", 401), ("中文+%& pass", 200)):
                    payload = urlencode(dict(account="personal", password=password, device_id=self.devices[0], name="中文 +%"))
                    connection.request("POST", "/v1/login", payload)
                    response = connection.getresponse()
                    self.assertEqual(response.status, status)
                    body = response.read().decode()
                    self.assertNotIn(password, body)
                    if status == 200:
                        self.assertEqual(len(fields(body)[0]), 64)
                connection.close()
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
