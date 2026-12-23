"""PICO 的本地语音转写后端。只监听回环地址，外部接入由同机 HTTPS 反代处理。"""

import argparse
from collections import deque
import hmac
from http import HTTPStatus
import json
import logging
import os
from pathlib import Path
import re
import struct
import threading
import time


MAX_BODY = 2_000_000
MAX_PCM = 60 * 16_000 * 2
PCM_FORMAT = struct.pack("<HHIIHH", 1, 1, 16_000, 32_000, 2, 16)


def wav_pcm(body: bytes) -> bytes:
    """只接收单个 16 kHz、单声道、16 位 PCM 数据块，允许附带 WAV 元数据。"""
    if (body[:4] != b"RIFF" or body[8:12] != b"WAVE"
            or int.from_bytes(body[4:8], "little") != len(body) - 8):
        raise ValueError
    offset, fmt, pcm = 12, False, None
    while offset < len(body):
        if offset + 8 > len(body):
            raise ValueError
        kind, size = struct.unpack_from("<4sI", body, offset)
        start = offset + 8
        end = start + size
        offset = end + (size & 1)
        if offset > len(body):
            raise ValueError
        if kind == b"fmt ":
            if fmt or size < 16 or body[start:start + 16] != PCM_FORMAT:
                raise ValueError
            fmt = True
        elif kind == b"data":
            if not fmt or pcm is not None or not 0 < size <= MAX_PCM or size % 2:
                raise ValueError
            pcm = body[start:end]
    if pcm is None:
        raise ValueError
    return pcm


class Terms:
    """匹配完整词项，长词优先，一次替换，避免把更正结果再次替换。"""

    def __init__(self, config):
        if not isinstance(config, dict) or config.keys() - {"prompt", "corrections"}:
            raise ValueError("术语文件只接受 prompt 和 corrections")
        self.prompt = config.get("prompt", "")
        self.words = config.get("corrections", {})
        if not isinstance(self.prompt, str) or not isinstance(self.words, dict) or any(
            not k.strip() or not isinstance(v, str) for k, v in self.words.items()
        ):
            raise ValueError("prompt 应为字符串，corrections 应为非空词项到字符串的映射")
        keys = sorted(self.words, key=len, reverse=True)
        pattern = "|".join(re.escape(k) for k in keys)
        self.pattern = re.compile(r"(?<!\w)(?:" + pattern + r")(?!\w)") if keys else None

    def correct(self, text):
        if not self.pattern:
            return text
        return self.pattern.sub(lambda m: self.words[m.group()], text)


def load_transcriber(model_path: Path, device: str, language: str, terms: Terms):
    # 缺 tokenizer.json 时，部分版本会尝试从 Hub 加载默认 tokenizer。
    for filename in ("model.bin", "config.json", "tokenizer.json"):
        if not (model_path / filename).is_file():
            raise ValueError(f"缺少本地模型文件 {model_path / filename}，请准备完整的 faster-whisper 模型目录")
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    import numpy as np
    from faster_whisper import WhisperModel

    logging.getLogger("faster_whisper").disabled = True
    model = WhisperModel(
        str(model_path), device=device, compute_type="int8" if device == "cpu" else "float16",
        local_files_only=True, num_workers=1,
    )

    def transcribe(pcm):
        samples = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768.0
        segments, _ = model.transcribe(
            samples, language=None if language == "auto" else language,
            initial_prompt=terms.prompt or None, vad_filter=True,
        )
        return terms.correct("".join(s.text for s in segments).strip())

    return transcribe


class Limit:
    """单进程、单令牌共用一个滑动时间窗。"""

    def __init__(self, per_minute):
        self.per_minute = per_minute
        self.times = deque()
        self.lock = threading.Lock()

    def allow(self):
        with self.lock:
            now = time.monotonic()
            while self.times and self.times[0] <= now - 60:
                self.times.popleft()
            if len(self.times) >= self.per_minute:
                return False
            self.times.append(now)
            return True


def make_app(token, transcribe):
    if not re.fullmatch(r"[a-zA-Z0-9._~+/-]{32,256}={0,2}", token):
        raise ValueError("请将 LRC_VOICE_TOKEN 设为至少 32 位随机 Bearer 令牌")
    expected = ("Bearer " + token).encode("ascii")
    active = threading.Lock()
    requests, failures = Limit(20), Limit(30)

    def app(env, start_response):
        def reply(status, data):
            body = json.dumps(data, ensure_ascii=False).encode("utf-8")
            headers = [("Content-Type", "application/json; charset=utf-8"),
                       ("Content-Length", str(len(body))), ("Cache-Control", "no-store")]
            if status == 401:
                headers.append(("WWW-Authenticate", "Bearer"))
            if status == 405:
                headers.append(("Allow", "POST"))
            start_response(f"{status} {HTTPStatus(status).phrase}", headers)
            return [body]

        if env.get("PATH_INFO") != "/transcribe" or env.get("QUERY_STRING"):
            return reply(404, {"error": "not_found"})
        if env.get("REQUEST_METHOD") != "POST":
            return reply(405, {"error": "method_not_allowed"})
        auth = env.get("HTTP_AUTHORIZATION", "").encode("utf-8")
        if not hmac.compare_digest(auth, expected):
            if not failures.allow():
                return reply(429, {"error": "rate_limited"})
            return reply(401, {"error": "unauthorized"})
        if not requests.allow():
            return reply(429, {"error": "rate_limited"})
        if env.get("CONTENT_TYPE", "").partition(";")[0].strip().lower() != "audio/wav":
            return reply(415, {"error": "expected_audio_wav"})
        length = env.get("CONTENT_LENGTH", "")
        if not re.fullmatch("[0-9]{1,12}", length):
            return reply(411, {"error": "length_required"})
        size = int(length)
        if size > MAX_BODY:
            return reply(413, {"error": "too_large"})
        if not active.acquire(blocking=False):
            return reply(429, {"error": "busy"})
        try:
            body = env["wsgi.input"].read(size)
            if len(body) != size:
                return reply(400, {"error": "truncated_body"})
            try:
                pcm = wav_pcm(body)
            except ValueError:
                return reply(400, {"error": "invalid_wav"})
            try:
                text = transcribe(pcm)
            except Exception:
                # 模型异常可能含提示词、内容或本机路径，禁止记录与透传。
                return reply(503, {"error": "transcription_failed"})
            return reply(200, {"text": text})
        finally:
            active.release()

    return app


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="本地 faster-whisper 模型目录")
    parser.add_argument("--terms", type=Path, help="JSON 术语文件")
    parser.add_argument("--language", default="zh", help="语言代码，auto 为自动检测")
    parser.add_argument("--device", choices=("cpu", "cuda"), default="cpu")
    parser.add_argument("--port", type=int, default=17831)
    args = parser.parse_args()
    try:
        terms = Terms(json.loads(args.terms.read_text("utf-8")) if args.terms else {})
        transcribe = load_transcriber(args.model, args.device, args.language, terms)
        app = make_app(os.environ.get("LRC_VOICE_TOKEN", ""), transcribe)
        from waitress import serve
    except ImportError:
        parser.error("依赖未就绪，请先执行 python -m pip install -r requirements.txt")
    except (ValueError, OSError, RuntimeError) as error:
        parser.error(str(error))
    # 请求体上限小于输入缓冲的落盘阈值，录音只在内存中处理。
    serve(app, host="127.0.0.1", port=args.port, threads=4, connection_limit=16,
          channel_timeout=90, max_request_body_size=MAX_BODY + 1, max_request_header_size=8192,
          inbuf_overflow=MAX_BODY * 2, expose_tracebacks=False, log_socket_errors=False)


if __name__ == "__main__":
    main()
