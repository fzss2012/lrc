# PICO 可选本机语音转写

在电脑上运行 faster-whisper，PICO 通过 HTTPS 把一段录音发给这台电脑，得到可编辑的文字。这个服务只转写，不连接远控会话，不把文字送入目标窗口。使用前确认电脑和反向代理都由你信任的人管理。

## 1. 准备 Python 与模型

进入仓库的 `scripts/voice` 目录，在虚拟环境中安装依赖。以下示例使用 Python 3.12。

**Linux / macOS**

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r requirements.txt
```

**Windows PowerShell**

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt
```

将已下载的多语言 [faster-whisper 模型](https://github.com/SYSTRAN/faster-whisper#model-conversion)完整目录放到 `models/small`，例如 [faster-whisper-small](https://huggingface.co/Systran/faster-whisper-small/tree/main)。至少要有实际的 `model.bin`、`config.json` 和 `tokenizer.json`，不要使用 Git LFS 指针。离线部署可以在另一台电脑准备好依赖与模型后拷贝。服务启动时只读本地目录，缺文件会提示文件名并退出，不会自动下载。

## 2. 启动本机服务

为这个服务单独生成随机令牌，放在当前进程的 `LRC_VOICE_TOKEN` 环境变量中。请在私密终端查看生成的值，填到 PICO 的语音服务令牌栏。请勿复用远控密码、把令牌写进仓库或放进 URL。重新生成后需在 PICO 上同步更新。

**Linux / macOS**

```sh
export LRC_VOICE_TOKEN="$(python -c 'import secrets; print(secrets.token_urlsafe(32))')"
python server.py --model models/small
```

**Windows PowerShell**

```powershell
$env:LRC_VOICE_TOKEN = .\.venv\Scripts\python.exe -c "import secrets; print(secrets.token_urlsafe(32))"
.\.venv\Scripts\python.exe server.py --model models/small
```

默认监听 `127.0.0.1:17831`，可用 `--port` 改端口。默认使用 CPU int8 和中文识别。多语言可用 `--language auto`，有匹配的 CUDA 运行环境可用 `--device cuda`。按 Ctrl+C 停止。

建议先测试无提示词版本，避免小模型在短音频中复述提示词。需要术语纠正时可把 [terms.example.json](terms.example.json) 复制为 `terms.json`，改用 `--terms terms.json` 并重启。省略该选项即禁用词表。`prompt` 传给模型的 `initial_prompt`，建议仅填写常用术语和简短语言提示。`corrections` 在转写结束后精确匹配完整词项，区分大小写，长词优先，只替换一次。词项两侧不能紧邻 Unicode 字母、汉字、数字或下划线。例如 `Git Hub，` 可改成 `GitHub，`，`Git Hub2` 和 `用Git Hub` 保持原样。连续中文词语优先放进提示词。

## 3. 配置同机 HTTPS 反代

只让 PICO 通过受信任的 HTTPS 域名访问。将域名解析到电脑上 PICO 能到达的地址，在防火墙上限制来源。证书的域名与完整证书链必须被头显信任。不要关闭证书校验，也不要直接对外暴露 17831 端口。

下例使用 [Caddy 的请求体限制](https://caddyserver.com/docs/caddyfile/directives/request_body) 和 [反向代理](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy)。将域名和已有证书路径换成本机实际值，在同一台电脑上用 `caddy validate --config Caddyfile` 检查，再按现有 Caddy 部署方式加载配置。

```caddyfile
voice.example.com {
    tls /path/to/fullchain.pem /path/to/privkey.pem
    @speech {
        path /transcribe
        method POST
    }
    handle @speech {
        request_body {
            max_size 2000000
        }
        reverse_proxy 127.0.0.1:17831
    }
    handle {
        respond 404
    }
}
```

PICO 的完整请求地址为 `https://voice.example.com/transcribe`。请禁用代理的请求体、鉴权头和响应内容记录，并避免代理将上传体缓冲到临时文件。Python 后端把 [Waitress 的内存阈值](https://docs.pylonsproject.org/projects/waitress/en/stable/arguments.html) 设在上传上限以上，直接在内存中处理音频，不写录音文件，不打印转写内容或令牌。系统交换分区、崩溃转储和其他程序的记录由部署环境控制。

## 4. 检查接口

`POST /transcribe` 需要 `Authorization: Bearer <token>`、`Content-Type: audio/wav` 和请求长度。请求体为单个 WAV 文件，16 kHz、单声道、16 位小端 PCM，最长 60 秒，文件上限 2,000,000 字节。成功返回 UTF-8 JSON `{"text":"你好"}`，无语音时可能返回空字符串。每进程只允许一段音频在转写，已鉴权请求每分钟最多 20 次，错误令牌另限每分钟 30 次。

| HTTP 状态 | 检查项 |
| --- | --- |
| 400 / 411 / 413 / 415 | WAV 格式、请求长度、文件大小和内容类型 |
| 401 | PICO 和服务的令牌是否一致 |
| 429 | 当前有任务或请求过于频繁，请稍后再操作 |
| 503 | 检查模型与设备配置，可改用 CPU 复测 |

用一段不敏感的测试 WAV 做端到端验证。在有相同令牌环境变量的终端运行下面的 Python 代码，替换域名和样本路径。示例只显示 HTTP 状态和文字长度。

```python
import http.client, json, os, pathlib

conn = http.client.HTTPSConnection("voice.example.com", timeout=90)
try:
    conn.request("POST", "/transcribe", pathlib.Path("sample.wav").read_bytes(),
                 {"Authorization": "Bearer " + os.environ["LRC_VOICE_TOKEN"],
                  "Content-Type": "audio/wav"})
    response = conn.getresponse()
    print(response.status, len(json.load(response)["text"]) if response.status == 200 else 0)
finally:
    conn.close()
```

只检查接口逻辑时，在本目录运行 `python -B -m unittest -v test_server`，无需模型、第三方依赖或监听端口。
