import concurrent.futures
import http.client
import json
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlencode, unquote
from http.server import ThreadingHTTPServer

from directory import Directory, Handler, Refusal, RTC_WINDOW, WINDOW, usable_endpoint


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

    def web_login(self, n):
        device_id = f"web-{n:032x}"
        self.devices.append(device_id)
        self.tokens.append(self.login(device_id))
        return len(self.tokens) - 1

    def stored_ids(self):
        with self.directory.connection() as db:
            self.assertEqual(db.execute("PRAGMA foreign_key_check").fetchall(), [])
            return {r["id"] for r in db.execute("SELECT id FROM device WHERE owner='personal'")}

    def test_web_logins_are_controllers_only_and_leave_no_offline_devices(self):
        self.act(2, "rename", name="Web 浏览器")
        self.act(2, "logout")
        computers = {r[1]: r for r in self.beat(0) if r[0] == "device"}
        self.assertEqual(computers[self.devices[2]][2:4], ["Web 浏览器", "offline"])
        a, b = self.web_login(1), self.web_login(2)
        for i in (0, a, b):
            rows = self.beat(i) if i == 0 else self.beat(i, allow="0", ready="0")
            self.assertEqual({r[1]: r for r in rows if r[0] == "device"}, computers)
        with self.assertRaises(Refusal):
            self.beat(a)
        with self.assertRaises(Refusal):
            self.allocate(b, a)
        grant = self.allocate(a)
        self.assertEqual(grant[2:4], [self.devices[a], self.devices[1]])
        self.assertEqual(fields(self.act(1, "incoming", session=grant[0])), grant)
        self.act(1, "active", session=grant[0], path="direct_udp")
        self.act(b, "logout")
        self.assertIn(["session", grant[0], *grant[2:4], "active", "direct_udp"],
                      self.beat(a, allow="0", ready="0"))
        self.act(a, "logout")
        self.assertFalse(any(r[0] == "session" for r in self.beat(1)))
        self.assertEqual(self.stored_ids(), set(computers))

    def test_web_cleanup_handles_legacy_rows_expiry_and_live_sessions(self):
        # An old gateway left a logged-out Web entry. A similar non-Web ID must survive.
        similar = "web-" + "g" * 32
        self.directory.dispatch("logout", dict(token=self.login(similar)))
        legacy = self.web_login(10)
        with self.directory.connection() as db:
            db.execute("UPDATE device SET online=0, token_hash=NULL WHERE id=?", (self.devices[legacy],))
        self.reopen()
        expected = set(self.devices[:3]) | {similar}
        self.beat(0)
        self.assertEqual(self.stored_ids(), expected)

        idle, pending, live = (self.web_login(n) for n in (11, 12, 13))
        self.allocate(pending, 2)
        sid = self.allocate(live)[0]
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="relay_udp")
        self.now += WINDOW
        self.reopen()
        self.beat(0)
        self.assertEqual(self.stored_ids(), expected | {self.devices[live]})
        with self.assertRaises(Refusal):
            self.beat(idle, allow="0", ready="0")
        self.assertIn(["session", sid, self.devices[live], self.devices[1], "active", "relay_udp"],
                      self.beat(1, active_session=sid, active_path="relay_udp"))
        self.act(live, "end", session=sid)
        self.beat(0)
        self.assertEqual(self.stored_ids(), expected)

    def test_web_grant_survives_a_delayed_target_confirmation(self):
        web = self.web_login(1)
        sid = self.allocate(web)[0]
        self.act(1, "incoming", session=sid)
        self.now += 2 * WINDOW
        self.reopen()
        self.beat(0)  # Another device reaches the directory before the target does.
        rows = self.beat(1, active_session=sid, active_path="direct_udp")
        self.assertIn(["session", sid, self.devices[web], self.devices[1], "active", "direct_udp"], rows)
        self.act(1, "disconnected", session=sid)
        self.now += WINDOW
        self.beat(1)
        self.assertEqual(self.stored_ids(), set(self.devices[:3]))

    def test_web_relogin_and_credential_revocation(self):
        first, second = self.web_login(1), self.web_login(1)
        with self.assertRaises(Refusal):
            self.act(first, "logout")
        self.beat(second, allow="0", ready="0")
        self.act(second, "offline")
        self.assertEqual(self.stored_ids(), set(self.devices[:3]))
        web = self.web_login(2)
        self.assertTrue(self.directory.revoke("personal", self.devices[web]))
        self.assertEqual(self.stored_ids(), set(self.devices[:3]))
        self.web_login(3)
        self.directory.configure_account("personal", "new password")
        self.assertEqual(self.stored_ids(), set(self.devices[:3]))

    def rtc_waiter(self, pool, target=1, *, legacy=False):
        options = {} if legacy else {"can_retry": "1"}
        waiting = pool.submit(self.act, target, "rtcwait", **options)
        signals = self.directory.rtc
        with signals.changed:
            self.assertTrue(signals.changed.wait_for(lambda: bool(signals.polls), 2))
        return waiting

    def negotiate(self, web, answer="v=0\r\na=answer\r\n"):
        grant = self.allocate(web)
        offer = "v=0\r\na=offer=+%&\r\n"
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            waiting = self.rtc_waiter(pool)
            reply = pool.submit(self.act, web, "rtcoffer", session=grant[0], offer=offer)
            self.assertEqual(json.loads(waiting.result(2)), {"session": grant[0], "offer": offer})
            self.act(1, "rtcanswer", session=grant[0], answer=answer)
            self.assertEqual(reply.result(2), answer)
        return grant

    def test_rtc_claim_is_once_and_managed_host_still_needs_incoming(self):
        web = self.web_login(1)
        grant = self.negotiate(web)
        sid = grant[0]
        with self.assertRaises(Refusal):
            self.act(2, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(web, "rtcclaim", session=sid)
        self.assertEqual(self.act(1, "rtcclaim", session=sid), grant[1])
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="tcp")
        self.assertEqual(fields(self.act(1, "incoming", session=sid)), grant)
        self.act(1, "active", session=sid, path="tcp")
        self.reopen()
        rows = self.beat(1, active_session=sid, active_path="tcp")
        self.assertIn(["session", sid, *grant[2:4], "active", "webrtc"], rows)
        self.assertEqual(self.act(web, "rtcfallback", session=sid), "draining")
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="tcp")
        self.act(1, "disconnected", session=sid)
        self.assertEqual(self.act(web, "rtcfallback", session=sid), "")
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="direct_udp")
        rows = self.beat(1, active_session=sid, active_path="direct_udp")
        self.assertIn(["session", sid, *grant[2:4], "active", "direct_udp"], rows)
        self.act(web, "end", session=sid)
        with self.assertRaises(Refusal) as error:
            self.act(web, "rtcfallback", session=sid)
        self.assertEqual(error.exception.status, 410)
        with self.directory.connection() as db:
            self.assertEqual(db.execute("SELECT count(*) FROM rtc").fetchone()[0], 0)

    def test_rtc_retry_with_shipped_helpers_keeps_binary_id_and_checks_generation(self):
        web = self.web_login(1)
        # Both previously shipped helpers poll without a capability field.
        # The earliest build doesn't send a retry field on answer/claim either.
        for flags in ({}, {"retry": "1"}):
            with patch("directory.secrets.token_hex", side_effect=["9" * 32, "ab" * 16]):
                grant = self.negotiate(web)
            sid = grant[0]
            self.assertEqual(sid, "ab" * 16)
            with self.assertRaises(Refusal):
                self.act(1, "rtcclaim", session=sid.upper())
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                waiting = self.rtc_waiter(pool, legacy=True)
                reply = pool.submit(self.act, web, "rtcoffer", session=sid, offer="new", retry="1", describe="1")
                request = json.loads(waiting.result(2))
                wire_id = request["session"]
                self.assertNotEqual(sid, wire_id)
                self.assertEqual(bytes.fromhex(sid), bytes.fromhex(wire_id))
                self.assertEqual(request["offer"], "new")
                for rejected in [sid, sid.capitalize()]:
                    with self.assertRaises(Refusal):
                        self.act(1, "rtcanswer", session=rejected, answer="late")
                with self.assertRaises(Refusal):
                    self.act(1, "rtcanswer", session=wire_id, answer="late", retry="0")
                self.act(1, "rtcanswer", session=wire_id, answer="new-answer", **flags)
                self.assertEqual(fields(reply.result(2)), ["rtc", "browser-first" if flags else "legacy", "new-answer"])
            for who, wrong in [(1, sid), (2, wire_id), (web, wire_id)]:
                with self.assertRaises(Refusal):
                    self.act(who, "rtcclaim", session=wrong)
            self.assertEqual(self.act(1, "rtcclaim", session=wire_id, **flags), grant[1])
            with self.assertRaises(Refusal):
                self.act(1, "rtcclaim", session=wire_id, **flags)
            self.assertEqual(fields(self.act(1, "incoming", session=sid)), grant)
            self.act(1, "active", session=sid, path="tcp")
            self.assertIn(["session", sid, *grant[2:4], "active", "webrtc"],
                          self.beat(1, active_session=sid, active_path="tcp"))
            self.act(web, "end", session=sid)

    def test_rtc_retry_is_once_and_rejects_late_first_answer_and_claim(self):
        web = self.web_login(1)
        grant = self.negotiate(web)
        sid = grant[0]
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid, retry="1")
        self.now += RTC_WINDOW - 1
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            waiting = self.rtc_waiter(pool)
            reply = pool.submit(self.act, web, "rtcoffer", session=sid, offer="second", retry="1")
            self.assertEqual(json.loads(waiting.result(2)), {"session": sid, "offer": "second", "retry": True})
            with self.assertRaises(Refusal):
                self.act(1, "rtcanswer", session=sid.upper(), answer="unexpected alias")
            with self.assertRaises(Refusal):
                self.act(1, "rtcanswer", session=sid, answer="late")
            with self.assertRaises(Refusal):
                self.act(1, "rtcclaim", session=sid)
            with self.assertRaises(Refusal):
                self.act(web, "rtcoffer", session=sid, offer="third", retry="1")
            self.act(1, "rtcanswer", session=sid, answer="second-answer", retry="1")
            self.assertEqual(reply.result(2), "second-answer")
        self.now += 2  # The first negotiation expired. The original grant did not.
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(web, "rtcoffer", session=sid, offer="third", retry="1")
        self.assertEqual(self.act(1, "rtcclaim", session=sid, retry="1"), grant[1])
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid, retry="1")
        incoming = fields(self.act(1, "incoming", session=sid))
        self.assertEqual(incoming[:-1], grant[:-1])
        self.assertEqual(int(incoming[-1]), int(grant[-1]) - RTC_WINDOW - 1)
        self.act(1, "active", session=sid, path="tcp")
        self.assertIn(["session", sid, *grant[2:4], "active", "webrtc"],
                      self.beat(1, active_session=sid, active_path="tcp"))

    def test_rtc_retry_requires_unclaimed_unexpired_first_answer(self):
        web = self.web_login(1)
        for state in ("unanswered", "claimed", "issued", "expired", "fallback"):
            grant = self.allocate(web) if state == "unanswered" else self.negotiate(web)
            sid = grant[0]
            if state == "claimed":
                self.act(1, "rtcclaim", session=sid)
            elif state == "issued":
                self.act(1, "incoming", session=sid)
            elif state == "expired":
                self.now += RTC_WINDOW
            elif state == "fallback":
                self.act(web, "rtcfallback", session=sid)
            with self.assertRaises(Refusal, msg=state):
                self.act(web, "rtcoffer", session=sid, offer="second", retry="1")
            self.act(web, "end", session=sid)

    def test_rtc_retry_declined_still_allows_gateway(self):
        web = self.web_login(1)
        sid = self.negotiate(web)[0]
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            waiting = self.rtc_waiter(pool)
            reply = pool.submit(self.act, web, "rtcoffer", session=sid, offer="second", retry="1")
            self.assertTrue(json.loads(waiting.result(2))["retry"])
            self.act(1, "rtcanswer", session=sid, answer="", retry="1")
            self.assertEqual(reply.result(2), "")
        self.assertEqual(self.act(web, "rtcfallback", session=sid, local="1"), "local_tcp")
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="tcp")

    def test_local_fallback_needs_fresh_target_admission_after_webrtc(self):
        web = self.web_login(1)
        grant = self.negotiate(web)
        sid = grant[0]
        self.act(1, "rtcclaim", session=sid)
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="tcp")
        self.assertEqual(self.act(web, "rtcfallback", session=sid, local="1"), "draining")
        self.act(1, "disconnected", session=sid)
        self.assertEqual(self.act(web, "rtcfallback", session=sid, local="1"), "local_tcp")
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="tcp")
        with self.assertRaises(Refusal):
            self.act(2, "incoming", session=sid)
        self.act(1, "incoming", session=sid)
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="webrtc")
        self.act(1, "active", session=sid, path="tcp")
        self.reopen()
        self.assertIn(["session", sid, *grant[2:4], "active", "tcp"],
                      self.beat(1, active_session=sid, active_path="tcp"))
        self.act(web, "end", session=sid)
        with self.assertRaises(Refusal):
            self.act(web, "rtcfallback", session=sid, local="1")

    def test_local_fallback_without_rtc_and_failed_local_retry(self):
        web = self.web_login(1)
        grant = self.allocate(web)
        sid = grant[0]
        with self.assertRaises(Refusal):
            self.act(1, "rtcfallback", session=sid, local="1")
        with self.assertRaises(Refusal):
            self.act(web, "rtcfallback", session=sid, local="127.0.0.1:80")
        self.assertEqual(self.act(web, "rtcfallback", session=sid, local="1"), "local_tcp")
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="tcp")
        self.act(1, "incoming", session=sid)
        self.assertEqual(self.act(web, "rtcfallback", session=sid), "")
        with self.assertRaises(Refusal):
            self.act(1, "active", session=sid, path="tcp")
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="direct_udp")
        self.assertIn(["session", sid, *grant[2:4], "active", "direct_udp"],
                      self.beat(1, active_session=sid, active_path="direct_udp"))
        self.beat(1, allow="0")
        with self.assertRaises(Refusal):
            self.act(web, "rtcfallback", session=sid, local="1")

    def test_rtc_unsupported_timeout_and_fallback_keep_udp_available(self):
        web = self.web_login(1)
        sid = self.allocate(web)[0]
        self.assertEqual(self.act(web, "rtcoffer", session=sid, offer="v=0"), "")
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        self.act(1, "incoming", session=sid)
        self.act(1, "active", session=sid, path="relay_udp")
        self.act(web, "end", session=sid)
        sid = self.negotiate(web, answer="")[0]
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        self.act(web, "end", session=sid)
        sid = self.allocate(web)[0]
        with patch("directory.RTC_ANSWER", 0.2), concurrent.futures.ThreadPoolExecutor() as pool:
            waiting = self.rtc_waiter(pool)
            self.assertEqual(self.act(web, "rtcoffer", session=sid, offer="v=0"), "")
            self.assertEqual(json.loads(waiting.result(2))["session"], sid)
        with self.assertRaises(Refusal):
            self.act(1, "rtcanswer", session=sid, answer="late")
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        self.assertFalse(self.directory.rtc.answers)
        self.assertFalse(self.directory.rtc.polls)

    def test_rtc_fallback_wins_against_late_claim_and_expiry(self):
        web = self.web_login(1)
        sid = self.negotiate(web)[0]
        self.act(web, "rtcfallback", session=sid)
        self.reopen()
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(web, "rtcoffer", session=sid, offer="v=0")
        self.act(web, "end", session=sid)
        sid = self.negotiate(web)[0]
        self.now += RTC_WINDOW
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        self.act(web, "rtcfallback", session=sid)
        self.now += WINDOW
        with self.assertRaises(Refusal):
            self.act(web, "rtcfallback", session=sid)

    def test_rtc_target_relogin_or_disabled_host_invalidates_the_answer(self):
        web = self.web_login(1)
        sid = self.negotiate(web)[0]
        self.beat(1, ready="0")
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        self.tokens[1] = self.login(self.devices[1])
        self.beat(1)
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        sid = self.negotiate(web)[0]
        self.beat(1, allow="0")
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)
        with self.assertRaises(Refusal):
            self.act(web, "rtcfallback", session=sid)

    def test_rtc_roles_accounts_and_logout_during_offer(self):
        web = self.web_login(1)
        self.directory.configure_account("other", "other password")
        alien = self.login(self.devices[1], "other", "other password")
        with self.assertRaises(Refusal):
            self.act(web, "rtcwait")
        sid = self.allocate()[0]
        with self.assertRaises(Refusal):
            self.act(0, "rtcoffer", session=sid, offer="v=0")
        self.act(0, "end", session=sid)
        sid = self.allocate(web)[0]
        with self.assertRaises(Refusal):
            self.act(web, "rtcoffer", session=sid, offer="o" * 16384)
        with patch("directory.RTC_ANSWER", 0.5), concurrent.futures.ThreadPoolExecutor() as pool:
            waiting = self.rtc_waiter(pool)
            with self.assertRaises(Refusal):
                self.act(1, "rtcwait")
            reply = pool.submit(self.act, web, "rtcoffer", session=sid, offer="v=0")
            self.assertEqual(json.loads(waiting.result(2))["session"], sid)
            with self.assertRaises(Refusal):
                self.directory.dispatch("rtcanswer", dict(token=alien, session=sid, answer="v=0"))
            with self.assertRaises(Refusal):
                self.act(2, "rtcanswer", session=sid, answer="v=0")
            with self.assertRaises(Refusal):
                self.act(1, "rtcfallback", session=sid)
            self.act(web, "logout")
            with self.assertRaises(Refusal):
                self.act(1, "rtcanswer", session=sid, answer="v=0")
            with self.assertRaises(Refusal):
                reply.result(2)
        with self.assertRaises(Refusal):
            self.act(1, "rtcclaim", session=sid)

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
