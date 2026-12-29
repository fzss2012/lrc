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

将对应平台的助手和许可证放在新版面板旁。测试会创建本地 HTTPS 目录、两个真实 WebRTC 节点和模拟的回环 TCP 被控端，使用临时凭据。在没有可用网卡时跳过直连实测。`TestSTUNMappings` 使用本机 STUN 服务，核对首轮和重试时看到的源端口、应答中的映射和每个端口收到的双向 ICE 检查。测试不访问公网，也不能替代跨 NAT 验证。

在 Windows x64 上运行仓库的 `scripts/release.ps1` 前，在本目录用 PowerShell 构建助手。发布脚本会将已构建的助手、许可证和 `start-lrc-p2p.cmd` 一起放入桌面包。缺少助手或许可证时会报告跳过，账号模式仍可通过网关使用。

```powershell
New-Item -ItemType Directory -Force ../../target/release | Out-Null
go build -trimpath -o ../../target/release/lrc-webrtc.exe .
python -X utf8 licenses.py | Set-Content -Encoding UTF8 ../../target/release/lrc-webrtc-LICENSES.txt
```

## 连接过程

1. 助手在自己的 HTTPS 目录上等待当前设备的 Web 控制请求。仅接受数据通道 SDP。ICE 通过 UDP 尝试局域网和 STUN 获得的映射地址，助手不配置 TURN，也拒绝中继候选。
2. 首轮正常交换候选。浏览器收到应答后约 4.5 秒仍未连通 ICE 时，可以在同一授权下重试一次。助手收到 `retry=true` 后先生成应答，提交应答约 350 毫秒后再添加浏览器候选，给浏览器先发探测的机会。第二轮的 `rtcanswer` 和 `rtcclaim` 都带 `retry=1`，目录会拒绝迟到的首轮请求。已领取的授权不能用于重试。
3. 浏览器与助手建立有序可靠的 `lrc-v1` 数据通道后，助手向目录确认该授权仍处于直连协商阶段。申请被拒绝时不连接本机桌面。
4. 助手向面板指定的本机回环地址发起受管 TCP 握手。双方仍需完成 LRC 账号认证。认证通过后，数据通道发送描述画面尺寸和路径的文本消息，随后用至多 16 KiB 的二进制分片转发带长度前缀的 v1 消息。
5. 助手只接受允许的控制消息。上行队列过载或连接失效时关闭这条会话，后续回退由浏览器和 Web 网关协调。

新版助手在 `rtcwait` 中声明 `can_retry=1`。此前发布的两个版本均会原样回传会话字符串，并将它解码成 16 字节用于桌面握手。目录仅在未声明能力的第二轮下发全大写十六进制标识，借此区分缺少 `retry` 字段的应答和迟到的首轮请求。目录存储的标识、会话密钥和授权期限保持不变。最早版本即使能完成第二轮协商，也无法延迟探测，跨网仍建议更新。

「WebRTC 浏览器直连」时，画面和输入通过 DTLS 加密的 DataChannel 到达助手。直连失败后，浏览器把数据交给网关。若网关和目标同机且网关设置了 `LRC_WEB_LOCAL_PORT=7800`，网关核对设备 ID、允许被控状态和目录授权后，可直接通过回环 TCP 连接受管被控端，页面显示「网关本机 TCP」。其他目标由网关尝试原生 UDP 直连，失败后使用 UDP 中继。

## 网卡与排障

设置 `LRC_UDP_INTERFACE=signal` 时，助手按 STUN 服务器的路由选网卡，也可以使用接口名或 `index:数字`。选择生效后，只在该网卡上收集本机和公网候选，并为 IPv4 UDP 套接字设置 `IP_UNICAST_IF`。无效配置会回退到默认 ICE 候选。以上设置只影响被控端助手，不改变浏览器或系统的路由。物理网卡直连会将其网络地址提供给本次会话的对端。

仅在重试、已选定网卡且该网卡只有一个 IPv4 地址时，助手并行使用三个 UDP 端口查询同一台已配置的 STUN 服务器。每个成功的映射都沿用原套接字与同一个浏览器连接做 ICE 检查。多地址网卡、未指定网卡和未配置 STUN 时保持原有行为。局域网及 IPv6 本机候选继续参与选路。额外端口增加了可尝试的路径，若两侧 NAT 都按目的地址和端口严格限制映射，仍有可能需要中继。

助手在首轮应答后等待约 4.1 秒，未连通时及时释放会话以接收重试。重试添加浏览器候选后等待约 4.5 秒。如果 ICE 已经连通，助手允许 DTLS 和数据通道握手继续，最长等待约 6.2 秒。

若两端共用 VPN 出口，STUN 映射可用时仍可能因客户端隔离或 UDP 回流受限而超时。调整探测顺序无法解决封锁 UDP 的网络策略。定位问题时，可点击网页状态栏的链路名称，再对照助手日志。

- `WebRTC timeout` 中的 `retry` 标识轮次，`ice`、`dtls` 分别表示连通性检查和加密握手的状态。`checks_sent`、`checks_received`、`responses` 汇总候选对上的探测发送、接收和收到的响应次数。
- `WebRTC direct ICE` 表示已选出直连候选对，随后出现 `WebRTC managed session connected` 才表示受管桌面认证成功。

在 Linux 仓库根目录按 [Web 验证说明](../../docs/WEB.md#6-验证记录) 构建依赖后，可用 `python3 -B scripts/verify-web-rtc.py retry local_timeout local_drop` 验证首轮超时重试和两种同机回退。省略用例名可运行全部场景。
