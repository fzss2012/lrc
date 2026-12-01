# 入口与设备登记（"通讯录"）迁移提案

> **状态**：提案 / 待评审  
> **提出**：2026-12-01  
> **关联**：`docs/VPS-DEPLOY.md`（VPS 部署与排障）、`docs/LINUX.md`（yanfa2 接入）  
> **涉及资产**：成都 VPS `118.24.79.47`、首尔 VPS `43.131.233.31`、域名 `twinasset.art`

---

## 0. 摘要

当前自建入口的能力已经**接近一个设备登记簿**，但缺一个东西：**稳定的设备主键**。

现状是"位置寻址"——用 `IP:端口` 加一条手工分配的反向隧道端口来标识一台机器；目标是"身份寻址"——每台机器一个不随 IP/端口变化的 `device_id`，所有入口、授权、离线状态都挂在它上面。

本文把这件事拆成 7 个工作项（W0–W6，另有可选项 W2-alt）并给出验收标准。**其中 W0/W1 已完成，W2 是当前最大的可用性缺口。**

**不建议做的事**：把传输层换成商业远控（ToDesk 等），或自研 NAT 穿透。理由见 §6。

---

## 1. 问题陈述

### 1.1 现象

| # | 现象 | 用户可感知的后果 |
|---|---|---|
| P1 | 域名 `dsh.twinasset.art` 解析到**首尔** `43.131.233.31`，但该机只有 Caddy 的 `twinasset.art` / `www` / `s3` 三个站点，**没有任何 dsh 配置** | 输入域名打不开（TLS 握手失败，`status=000`）；只能用 IP |
| P2 | DSH 每次启动随机取端口（近 6 天：52847 / 55883 / 59464 / 49494 / 53459 / 54348） | 隧道守护脚本靠"探测哪个端口返回 401"来猜；机器重启后入口短暂失效 |
| P3 | 反向隧道远端端口 `39080–39085` 靠**人工排号**，新增设备需改 `backends.json` + 重跑 `dsh-portal-refresh` | 加第 8 台设备时开始出现端口分配冲突风险 |
| P4 | 门户只有**一把共享钥匙**（`dsh_sso`，30 天有效），所有设备共用 | 无法回答"谁连了哪台"；无法按人授权；泄露即全开 |
| P5 | 隧道掉线无明确状态 | 掉线时用户看到 502，而不是"这台设备离线" |
| P6 | VPS **未安装 fail2ban**（`systemctl is-active` → inactive）；8443 每日被 Censys / zgrab 等扫描 | 暴力破解无自动封禁，只靠 nginx `limit_req` 限速 |
| P7 | 两个隧道守护脚本并存：计划任务 `DSHReverseTunnel` 指向 `dsh_rev_loop.ps1`，开机启动 `dsh_rev_tunnel_chengdu.vbs` 指向 `dsh_rev_loop_chengdu.ps1` | 两者靠互斥锁避免重复（日志有 `another instance is running, exit`），但配置来源不唯一，排障时容易看错脚本 |

### 1.2 量化证据

**端口漂移**（`~/.ssh/dsh_rev_chengdu_loop.log`，`port probe` 行）：

```
2026-11-26 08:55:58  port probe: 52847 -> 401 (selected)
2026-11-27 09:59:16  port probe: 55883 -> 401 (selected)
2026-11-28 10:09:52  port probe: 59464 -> 401 (selected)
2026-11-29 11:35:19  port probe: 49494 -> 401 (selected)
2026-11-30 20:48:36  port probe: 53459 -> 401 (selected)
2026-12-01 13:00:31  port probe: 54348 -> 401 (selected)
```

**隧道掉线次数**（同日志，`ssh exited` 计数）：

| 日期 | 掉线次数 | 备注 |
|---|---|---|
| 2026-11-20 | **429** | 走 TUN 出口，每 16–30 s 被掐 |
| 2026-11-21 | **354** | 同上；脚本里已有 `-b 192.168.124.3` 绑定物理网卡的注释证据 |
| 2026-11-22 / 23 | 2 / 2 | 绑定物理网卡后恢复 |
| 2026-11-30 | 2 | 含一次服务端僵死监听（`stale holder cleanup -> FREE`） |
| 2026-12-01 | 0 | — |

**门户认证日志**（`journalctl -u dsh-sso`，近 30 天）：`/_auth` 返回 401 共 **1657** 行。其中绝大多数是本机 nginx 对未登录请求的例行拒绝，但也说明登录门是**唯一**的访问控制点。

**公网暴露面**（`/var/log/nginx/ip-minio.access.log`，共 3545 行）：`POST /api/v1/login` **仅 1 次且返回 401**，其余根路径命中来自 zgrab / CensysInspect / ForestEngine 等扫描器。见 §3.1。

---

## 2. 现状快照（2026-12-01 实测）

### 2.1 拓扑

```
[浏览器]
   │  https://118.24.79.47/            ← 当前唯一可用入口（证书不匹配，需手动继续）
   │  https://118.24.79.47:8443/       ← 与 443 同一 server 块，历史入口
   ▼
[成都 VPS 118.24.79.47]
   │  nginx 1.24.0
   │    · 登录门：dsh_sso 签名 cookie（127.0.0.1:4011，30 天）+ htpasswd 兜底
   │    · /portal 选实例 → cookie dsh_backend 路由；/dsh1/ … /dsh7/ 路径入口
   │    · proxy_pass → 127.0.0.1:39NNN（隧道落点）
   ▼
[ssh -R 127.0.0.1:39080:127.0.0.1:<随机端口>]   ← 本机主动外连，RTT 11 ms
   ▼
[本机 Windows] DeepSeek Harness Web，监听 127.0.0.1:<随机端口>（401，需 dsh web 的 token）
```

### 2.2 已登记设备（`/etc/dsh-portal/backends.json`，共 7 台）

| id | 标题 | 分组 | 路径入口 | 隧道落点 |
|---|---|---|---|---|
| `local` | 本机 dsh | home | `/dsh1` | 127.0.0.1:39080 |
| `sa-win` | 工单助手（Windows） | home | `/dsh6` | 127.0.0.1:39084 |
| `box3` | yanfa2 开发机 dsh | company | `/dsh4` | 127.0.0.1:39081 |
| `sa-yanfa2` | 工单助手（yanfa2） | company | `/dsh7` | 127.0.0.1:39085 |
| `lh` | 成都 dsh | cloud | `/dsh2` | 127.0.0.1:3080 |
| `sa` | Superagent | cloud | `/dsh3` | 127.0.0.1:3082 |
| `sa-local` | 工单助手（成都） | cloud | `/dsh5` | 127.0.0.1:3084 |

> 注意：`backends.json` 里的 `"note"` 字段仍写着 `127.0.0.1:3908x`——**隧道落点即身份**，这正是本提案要拆掉的东西。

### 2.3 证书

`/etc/letsencrypt/live/twinasset.art/fullchain.pem`（ECDSA）

- SAN：`DNS:dsh.twinasset.art, DNS:s3.twinasset.art, DNS:twinasset.art, DNS:www.twinasset.art`
- 有效期至 **2027-02-05**（剩余约 66 天）
- **不含裸 IP** `118.24.79.47` → 浏览器访问 IP 必然提示证书不匹配

---

## 3. 已完成（2026-11-30 ~ 12-01）

### 3.1 W1：收回 IP 根路径上的 MinIO 控制台

**背景**：`/etc/nginx/sites-available/ip-minio` 曾把 `https://118.24.79.47/` 整段反代到 MinIO Console（`127.0.0.1:9001`）。但 MinIO 只绑本机，本就无意外露；实测该控制台**只有扫描器访问**。

**改动**：

```diff
- location / { proxy_pass http://127.0.0.1:9001; ... }   # MinIO Console
+ location / { return 302 /portal; }                      # DSH 门户
```

**保持不变**（已 diff 验证逐字节一致）：`/asset/`、`/usd-asset/`、`/usd-asset-api/`、`dsh-paths.inc` 的 `/dshN/` 全部入口、80→443 跳转。

**MinIO 控制台的新访问方式**：仅 SSH 隧道

```bash
ssh -L 9001:127.0.0.1:9001 ubuntu@118.24.79.47
# 浏览器打开 http://127.0.0.1:9001
```

**回滚**：`sudo cp /etc/nginx/sites-available/ip-minio.bak-20261130-230202-preportal /etc/nginx/sites-available/ip-minio && sudo systemctl reload nginx`

### 3.2 W0：清理 `trustedHosts` 中的过期主机

`~/.dsh/profiles/desktop/cordis.patch.yml` 原为：

```yaml
trustedHosts:
  - dsh.twinasset.art
  - 118.24.79.47
  - 43.131.233.31     # ← 首尔，早已不承载 dsh
```

已移除 `43.131.233.31` 并加注说明。YAML 语法已校验通过。

> **副作用**：该配置需重启 DSH 生效（已确认无文件监视器热加载）。

---

## 4. 提案：以 `device_id` 为主键的登记表

### 4.1 核心设计

**给每台机器一个不随网络变化的身份**，其余所有东西都挂在它上面。

```jsonc
// /etc/dsh-portal/backends.json（演进后）
[
  {
    "device_id": "win-lrc-7f3a2c",        // 稳定主键（MachineGuid 派生，不可变）
    "title": "本机 dsh",
    "group": "home",
    "host": "win-lrc-7f3a2c.dsh.twinasset.art",  // 固定子域（替代 /dsh1 路径）
    "upstream": "127.0.0.1:39080",        // 由端口池自动分配，不再是身份
    "owner": "sss",                        // 授权主体
    "allowed_users": ["sss"],              // 谁能看到这张卡片
    "cookie": "file:/etc/dsh-portal/cookies/win-lrc-7f3a2c.cookie",
    "path": "/dsh1",                       // 保留路径入口做兼容
    "last_seen": 1796000000                // 心跳写入，用于"离线"判定
  }
]
```

### 4.2 注册流程（目标态）

```
设备侧                                    VPS 侧
  │                                          │
  │  1. 本机生成/读取 MachineGuid → device_id │
  │  2. 用「每设备一把 SSH key」连入          │
  │ ────── POST /register ──────────────────▶│
  │      {device_id, name, group, port}      │  3. 端口池分配 39NNN
  │                                          │  4. 写 backends.json
  │                                          │  5. 自动 dsh-portal-refresh + reload
  │ ◀───── {url, port} ──────────────────────│
  │                                          │
  │  6. 心跳 POST /heartbeat（TTL 90 s）      │
  │ ─────────────────────────────────────────▶│  7. last_seen 更新；超时即"离线"
```

### 4.3 与 ToDesk 的对应关系

| ToDesk | 本方案 | 现状 |
|---|---|---|
| 账号 | `dsh_sso` 登录用户 | ⚠️ 只有一个共享 cookie，无用户表 |
| 设备列表 | `backends.json` | ✅ 已有（7 台） |
| 9 位设备号 | `device_id` | ❌ **缺**（当前用端口号代替） |
| 每设备密码 | 每设备 SSH key + 每设备 cookie 文件 | ⚠️ 部分（cookie 有，key 是共用的一把） |
| 临时密码分享 | — | ❌ 无 |
| 在线/离线状态 | `last_seen` + TTL | ❌ 无（掉线即 502） |
| 连接提示 | — | ❌ 无 |
| NAT 穿透 | SSH 反向隧道 | ✅ 已有（更优：无需公网入站） |
| 传输加密 | TLS（nginx 段）+ SSH | ✅ 已有（双层） |

---

## 5. 工作项

### W0 — 清理过期信任主机 ✅ 已完成

- [x] 移除 `43.131.233.31`
- [ ] 重启 DSH 使其生效

### W1 — 收回 IP 根路径公网暴露 ✅ 已完成

- [x] 根路径改为 302 → `/portal`
- [x] 资产路径回归验证（`/asset/` 段与备份逐字节一致）
- [x] 8443 与域名入口回归（未受影响）
- [ ] 在监控/文档中记录 MinIO 新的访问方式

### W2 — 域名指回成都（**最高优先级，未做**）

**问题**：`dsh.twinasset.art` → `43.131.233.31`（首尔），该机无 dsh 配置。证书**已包含**该域名，nginx 也**已就绪**（`Host: dsh.twinasset.art` 返回 302 正常），**只差 DNS 一条记录**。

**方案 A（推荐）**：DNSPod 里把 `dsh` 的 A 记录从 `43.131.233.31` 改为 `118.24.79.47`。

- 工作量：约 1 分钟
- TTL 600 s，10 分钟内全球生效
- 证书无需重签，nginx 无需改配置
- 不影响 `www` / `s3`（改的是子记录）

**方案 B（不推荐）**：首尔 Caddy 加 `dsh.twinasset.art` 反代到成都。

- 多一跳（86 ms + 11 ms），首尔成为新的单点
- 两套配置体系（Caddy + nginx），排障成本上升

**验收**：

```bash
curl -sSI https://dsh.twinasset.art/login | head -1    # 期望 200，无证书错误
curl -sS -o /dev/null -w '%{http_code}\n' https://dsh.twinasset.art/  # 期望 302
```

**若决定长期只用 IP**：跳过 W2，但需接受"每次新设备首次访问要点一次证书例外"，并执行 W2-alt。

### W2-alt —（可选）为 IP 申请证书

Let's Encrypt 自 **2026-01-15** 起 GA 支持 IP 证书，但**必须是短期证书**（160 小时 ≈ 6.7 天）。

- 前置：certbot 需 ≥ 4.x（当前 VPS 为 **2.9.0**，不支持 `--profile shortlived`）
- 风险：6 天续期一旦中断，入口会**无预警**证书过期
- 结论：**除非确实需要，否则不做**；保持"首次点击例外"更省事

### W3 — 每设备独立 SSH key（待做，当前为共用单钥）

**现状**：所有隧道共用 `~/.ssh/dsh_chengdu_tunnel` 一把钥。一把泄露 = 全部门可进。

**目标**：VPS `authorized_keys` 里每设备一条，用 `permitlisten` 锁死该设备只能占用自己的端口：

```
command="/bin/false",permitlisten="127.0.0.1:39080",no-pty,no-agent-forwarding,no-x11-forwarding ssh-ed25519 AAAA... win-lrc
command="/bin/false",permitlisten="127.0.0.1:39081",no-pty,... ssh-ed25519 AAAA... yanfa2
```

**验收**：用 A 设备的 key 尝试 `-R 127.0.0.1:39081`（B 的端口）应被拒绝。

### W4 — 端口池 + 心跳（**解决 P2/P3/P5**）

**现状问题**：本机端口随机（6 天 6 个值）、远端端口人工排号、掉线无状态。

**目标**：

1. 本机注册时上报实际端口，VPS 自动分配远端端口（从 39080 起，跳过已占用）
2. 心跳 TTL 90 s；超时在门户卡片上标 **离线**，而不是让用户点进去吃 502
3. 心跳恢复后自动重新分配（复用原端口）

**表单字段**：`last_seen`、`status`（online/offline/stale）

**验收**：

- 杀掉本机 DSH → 90 s 内门户卡片变灰
- 重启 DSH → 自动恢复，**入口 URL 不变**
- 连续重启 5 次，`backends.json` 里 `upstream` 端口不变

### W5 — 门户用户表（**解决 P4**）

**现状**：`dsh_sso` 只签一个域名级 cookie，不认人。

**目标**：

1. `dsh-sso` 增加用户表（用户名 + 密码哈希 + 可选 TOTP）
2. `backends.json` 增加 `allowed_users`
3. `dsh-portal-refresh` 生成选择页时按当前用户过滤卡片
4. `/dshN/` 的 `location` 增加"该用户是否有权访问该后端"的检查

**验收**：两个账号登录，看到**不同**的设备卡片；直接访问无权限的 `/dshN/` 返回 403。

### W6 — 开启 fail2ban（**解决 P6**，低成本高收益）

**现状**：VPS 未安装 fail2ban。8443 每日被扫，只有 `limit_req` 限速。

**目标**：

```bash
apt install fail2ban
# jail: nginx-http-auth（匹配 /auth/login 401）+ nginx-badbots
```

**验收**：连续 5 次错误密码 → 该 IP 被封 10 分钟。

---

## 6. 非目标

| 不做 | 理由 |
|---|---|
| 把 DSH Web 塞进 ToDesk / 向日葵 | 等于把"能操作这台机器、能花 token"的界面交给第三方中转；且它们对 WebSocket 长连接支持差（当前 nginx `proxy_read_timeout 3600s`） |
| 自研 NAT 穿透 / 媒体中继 | 商业远控的 WebRTC 栈是多年工程；反观 SSH 反向隧道**天然穿透 NAT + 天然加密**，在本场景反而是优势 |
| 替换 `lrc` 的 P2P/relay | `lrc-relay`（VPS UDP 7801，systemd `lrc-relay.service`）已覆盖桌面场景，与本文的 Web 控制台入口是两回事 |
| 删除 ToDesk | 它是唯一不依赖自有基础设施的兜底通道（VPS 欠费 / 证书过期 / DNS 抖动时可用）。建议**保留但定位为应急**，并开启 2FA（当前 `TfaForConn=0`） |

---

## 7. 风险与回滚

| 风险 | 影响 | 缓解 |
|---|---|---|
| 改 DNS 后解析到错误 IP | 入口全断 | 先 `dig +short` 确认，TTL 600 s 可快速回滚 |
| 改 nginx 配置语法错误 | nginx 起不来 | 每次改前 `cp -a` 备份，改后 `nginx -t` 再 `reload` |
| 端口池分配冲突 | 新设备连不上 | 分配前 `ss -ltn` 探测；冲突则顺延 |
| 心跳误判离线 | 卡片灰掉但实际可用 | TTL 90 s 留足余量；提供"强制刷新"按钮 |
| `trustedHosts` 改动后 DSH 拒绝请求 | 页面 400 | 保留 `dsh.twinasset.art` 与 `118.24.79.47` 两条，实测后再生效 |

**通用回滚点**：

- nginx：`/etc/nginx/sites-available/ip-minio.bak-20261130-230202-preportal`
- DSH 配置：`~/.dsh/profiles/desktop/cordis.patch.yml.bak-20261201-0010-trustedhosts`

---

## 8. 待决问题

1. **W2 是否执行？** 若长期只用 IP，可跳过；但证书警告会在每台新设备上出现一次。
2. **`device_id` 用什么派生？** 候选：Windows `MachineGuid`（`HKLM\SOFTWARE\Microsoft\Cryptography`）、主板 UUID、或首次注册时随机生成并持久化到本地文件。**推荐 `MachineGuid`**（重装系统才变，符合"设备"语义）。
3. **W5 的用户从哪来？** 复用系统账号？还是独立 `users.json`？影响 `dsh-sso` 改造量。
4. **P7 的两个守护脚本如何收敛？** 建议保留 `dsh_rev_loop_chengdu.ps1`（功能更全，含 `Clear-RemoteStaleHolder`），把计划任务 `DSHReverseTunnel` 改指向它，删掉旧的 `dsh_rev_loop.ps1`。

---

## 9. 建议排期

| 顺序 | 项 | 工作量 | 收益 |
|---|---|---|---|
| 1 | **W2**（DNS） | 1 分钟 | 消除"域名打不开"，让证书生效 |
| 2 | **W6**（fail2ban） | 1 小时 | 消除爆破无封禁 |
| 3 | W3（每设备 key） | 1 天 | 单点泄露不再全开 |
| 4 | W4（端口池 + 心跳） | 2–3 天 | 解决 P2/P3/P5，加设备不再手工排号 |
| 5 | W5（用户表） | 2–3 天 | 解决 P4，能回答"谁连了哪台" |
| 6 | W2-alt（IP 证书） | 视情况 | **默认不做** |

**W2 是唯一"改一行、收益最大"的项**，建议先做这一件。

---

## 10. 变更记录

| 日期 | 项 | 内容 | 验证 |
|---|---|---|---|
| 2026-11-30 | W1 | `ip-minio` 根路径从 MinIO Console 改为 302 → `/portal`；`/asset/`、`/usd-asset*`、`/dshN/` 保持不变 | `curl -kL https://118.24.79.47/` → 最终落在 `/portal-login`，200；`/asset/` 段与备份 diff 一致 |
| 2026-12-01 | W0 | `trustedHosts` 移除 `43.131.233.31` | YAML 解析通过（`yaml.safe_load`）；待重启生效 |

**备份清单**（VPS）：`/etc/nginx/sites-available/ip-minio.bak-20261130-230202-preportal`

---

## 附录 A：本文用到的实测命令

```bash
# 1) 端口漂移（Windows 侧）
Get-Content ~/.ssh/dsh_rev_chengdu_loop.log | Select-String 'port probe' | Select-Object -Last 6

# 2) 隧道掉线计数
(Get-Content ~/.ssh/dsh_rev_chengdu_loop.log | Where-Object { $_ -match '2026-11-20' -and $_ -match 'ssh exited' }).Count

# 3) VPS：按正确 Host 测 IP 入口（关键：必须带 -H 'Host: 118.24.79.47'，否则落到 MinIO vhost）
curl -s -D - -o /dev/null -k -H 'Host: 118.24.79.47' https://127.0.0.1/
curl -s -D - -o /dev/null -k -H 'Host: 118.24.79.47' https://127.0.0.1/dsh1/

# 4) VPS：MinIO 控制台是否已收回
grep -c '"POST /api/v1/login' /var/log/nginx/ip-minio.access.log   # 期望 1（历史扫描）

# 5) DNS 现状
Resolve-DnsName dsh.twinasset.art -Type A -DnsOnly

# 6) 证书 SAN
sudo openssl x509 -in /etc/letsencrypt/live/twinasset.art/fullchain.pem -noout -ext subjectAltName
```

## 附录 B：关键路径速查

| 用途 | 路径 |
|---|---|
| 设备登记表 | VPS `/etc/dsh-portal/backends.json` |
| 门户生成器 | VPS `/usr/local/bin/dsh-portal-refresh` |
| 登录门 snippet | VPS `/etc/nginx/snippets/portal-auth.inc` |
| 路径入口 | VPS `/etc/nginx/conf.d/dsh-paths.inc` |
| SSO 服务 | VPS `/opt/dsh-sso/server.py`（systemd `dsh-sso.service`，端口 4011） |
| 隧道守护（当前生效） | `C:\Users\sss\.ssh\dsh_rev_loop_chengdu.ps1` |
| 隧道守护（旧，计划任务指向） | `C:\Users\sss\.ssh\dsh_rev_loop.ps1` |
| DSH 配置补丁 | `C:\Users\sss\.dsh\profiles\desktop\cordis.patch.yml` |

