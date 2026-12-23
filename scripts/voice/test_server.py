"""仅用标准库测试 WSGI 接口。测试不绑定端口，不读取录音，不下载模型。"""

import io
import json
from pathlib import Path
import unittest
from unittest.mock import Mock, patch
import wave

import server


TOKEN = "t" * 43


def wav(frames=160, hz=16_000, channels=1, width=2):
    target = io.BytesIO()
    with wave.open(target, "wb") as f:
        f.setparams((channels, width, hz, frames, "NONE", ""))
        f.writeframes(bytes(frames * channels * width))
    return target.getvalue()


def request(app, body=None, **kwargs):
    body = wav() if body is None else body
    env = {
        "PATH_INFO": "/transcribe", "REQUEST_METHOD": "POST",
        "HTTP_AUTHORIZATION": "Bearer " + TOKEN, "CONTENT_TYPE": "audio/wav",
        "CONTENT_LENGTH": str(len(body)), "wsgi.input": io.BytesIO(body),
    }
    env.update(kwargs)
    start = Mock()
    response = b"".join(app(env, start))
    status, headers = start.call_args.args
    assert dict(headers)["Cache-Control"] == "no-store"
    return int(status[:3]), json.loads(response)


class VoiceTests(unittest.TestCase):
    def setUp(self):
        self.decode = Mock(return_value="你好，PICO！")
        self.app = server.make_app(TOKEN, self.decode)

    def test_missing_local_model(self):
        with self.assertRaisesRegex(ValueError, "model.bin"):
            server.load_transcriber(Path(__file__), "cpu", "zh", server.Terms({}))

    def test_requires_token_and_exact_endpoint(self):
        for token in ("", "short", "x" * 40 + "\n"):
            with self.assertRaises(ValueError):
                server.make_app(token, self.decode)
        for expected, args in (
            (404, {"PATH_INFO": "/other"}), (404, {"QUERY_STRING": "token=x"}),
            (405, {"REQUEST_METHOD": "GET"}), (401, {"HTTP_AUTHORIZATION": ""}),
            (401, {"HTTP_AUTHORIZATION": "Bearer " + "x" * 43}),
            (415, {"CONTENT_TYPE": "audio/mp3"}), (411, {"CONTENT_LENGTH": ""}),
            (413, {"CONTENT_LENGTH": str(server.MAX_BODY + 1)}),
            (400, {"CONTENT_LENGTH": "1000"}),
        ):
            self.assertEqual(request(self.app, **args)[0], expected)
        self.decode.assert_not_called()

    def test_audio_limit_and_utf8(self):
        self.assertEqual(request(self.app, wav(60 * 16_000)), (200, {"text": "你好，PICO！"}))
        self.decode.assert_called_once_with(bytes(server.MAX_PCM))

    def test_rejects_invalid_and_oversize_pcm(self):
        for body in [b"", b"1234", wav(0), wav(hz=8000), wav(channels=2), wav(width=1),
                     wav()[:-1], wav(60 * 16_000 + 1), wav() + b"trailing"]:
            self.assertEqual(request(self.app, body)[0], 400)
        self.decode.assert_not_called()

    def test_whole_word_literal_and_single_pass(self):
        terms = server.Terms({"prompt": "LRC", "corrections": {
            "Git": "git", "Git Hub": "GitHub", "GitHub": "other", "C++": "CPP", "例": "示例",
        }})
        self.assertEqual(terms.correct("Git Hub, GitHub / XGit / Git2 / C++ / 例如，例。"),
                         "GitHub, other / XGit / Git2 / CPP / 例如，示例。")
        with self.assertRaises(ValueError):
            server.Terms({"corrections": {"": "x"}})

    def test_no_exception_details_and_releases_busy_slot(self):
        self.decode.side_effect = RuntimeError("private text")
        self.assertEqual(request(self.app), (503, {"error": "transcription_failed"}))
        self.decode.side_effect = None
        self.assertEqual(request(self.app)[0], 200)

    def test_serializes_model_calls(self):
        def nested(_):
            self.assertEqual(request(self.app), (429, {"error": "busy"}))
            return ""

        self.decode.side_effect = nested
        self.assertEqual(request(self.app), (200, {"text": ""}))
        self.decode.assert_called_once()

    def test_rate_limit_resets_and_auth_failures_have_separate_quota(self):
        with patch.object(server.time, "monotonic", return_value=10) as now:
            for _ in range(30):
                self.assertEqual(request(self.app, HTTP_AUTHORIZATION="")[0], 401)
            self.assertEqual(request(self.app, HTTP_AUTHORIZATION="")[0], 429)
            for _ in range(20):
                self.assertEqual(request(self.app)[0], 200)
            self.assertEqual(request(self.app)[0], 429)
            now.return_value = 70
            self.assertEqual(request(self.app)[0], 200)


if __name__ == "__main__":
    unittest.main()
