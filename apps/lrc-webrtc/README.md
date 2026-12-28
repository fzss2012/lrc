# LRC WebRTC 被控端助手

这是受管桌面面板的子进程。用户允许被控且 P2P 为 `auto` 时，面板通过标准输入发送目录地址、登录令牌、本机回环端口和 STUN 配置。保持管道打开即可维持服务，面板退出时助手随之退出。启动参数和日志不应包含令牌、授权密钥或 SDP。

## 构建与测试

在此目录中使用 Go 1.24 或以上版本执行下列命令。示例在 Linux x64 上构建 Linux 和 Windows 程序，输出放在仓库的 `target` 目录。

```sh
mkdir -p ../../target/release ../../target/x86_64-pc-windows-gnu/release
CGO_ENABLED=0 go build -trimpath -o ../../target/release/lrc-webrtc .
GOOS=windows GOARCH=amd64 CGO_ENABLED=0 go build -trimpath -o ../../target/x86_64-pc-windows-gnu/release/lrc-webrtc.exe .
python3 licenses.py > ../../target/release/lrc-webrtc-LICENSES.txt
go vet ./...
go test -race ./...
```

将对应平台的助手和许可证放在新版面板旁。测试会创建本地 HTTPS 目录、两个真实 WebRTC 节点和模拟的回环 TCP 被控端，使用临时凭据。在没有可用网卡时跳过直连实测。

在 Windows x64 上运行仓库的 `scripts/release.ps1` 前，在本目录用 PowerShell 构建助手。发布脚本会将已构建的助手、许可证和 `start-lrc-p2p.cmd` 一起放入桌面包。缺少助手或许可证时会报告跳过，账号模式仍可通过网关使用。

```powershell
New-Item -ItemType Directory -Force ../../target/release | Out-Null
go build -trimpath -o ../../target/release/lrc-webrtc.exe .
python -X utf8 licenses.py | Set-Content -Encoding UTF8 ../../target/release/lrc-webrtc-LICENSES.txt
```

## 连接过程

1. 助手在自己的 HTTPS 目录上等待当前设备的 Web 控制请求。仅接受数据通道 SDP。ICE 优先尝试局域网和 STUN 获得的公网地址，助手不配置 TURN，也拒绝中继候选。
2. 浏览器与助手建立有序可靠的 `lrc-v1` 数据通道后，助手向目录确认该授权仍处于直连协商阶段。申请被拒绝时不连接本机桌面。
3. 助手向面板指定的本机回环地址发起受管 TCP 握手。双方仍需完成 LRC 账号认证，授权密钥保留在被控端。认证通过后，数据通道发送描述画面尺寸和路径的文本消息，随后用至多 16 KiB 的二进制分片转发带长度前缀的 v1 消息。
4. 助手只接受允许的控制消息。上行队列过载或连接失效时关闭这条会话，后续回退由浏览器和 Web 网关协调。

设置 `LRC_UDP_INTERFACE=signal` 时，助手按 STUN 服务器的路由选网卡，也可以使用接口名或 `index:数字`。选择生效后，只在该网卡上收集本机和公网候选，并为 IPv4 UDP 套接字设置 `IP_UNICAST_IF`。无效配置会回退到默认 ICE 候选。以上设置只影响被控端助手，不改变浏览器或系统的路由。物理网卡直连会将其网络地址提供给本次会话的对端。

完整使用说明见 [LRC 浏览器远程桌面](../../docs/WEB.md)。
