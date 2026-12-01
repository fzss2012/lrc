# 部署个人账号与设备目录

目录服务与现有 UDP 中继可运行在同一台 Ubuntu 主机。客户端和服务端共用 [发行配置](../scripts/deploy/personal-remote.env)。Windows 使用 WinHTTP，通过系统信任链和证书名称验证 HTTPS 服务端。

## 证书和网络入口

在发行配置指定的主机开放 TCP 443 和信令配置指定的 UDP 端口。为 HTTPS 地址申请可信证书，默认 IP 地址需要证书的 `subjectAltName` 包含对应的 IP。使用自有域名时将 DNS 指向部署主机，更新发行配置的 `DIRECTORY_ENDPOINT` 后重新构建客户端，部署包含该 DNS 名称的证书。使用私有 CA 时，先让每台 Windows 客户端信任该 CA。

在服务器的 `/etc/lrc-directory/fullchain.pem` 安装证书和中间证书链，私钥存放在 `/etc/lrc-directory/privkey.pem`，只允许管理员读取。证书续期后重新加载 nginx。目录 Python 服务仅监听回环 TCP 8788。

### 用 Let's Encrypt 为公网 IP 签发证书

Ubuntu 24.04 可使用 Certbot 5.4 及以上版本，为默认发行配置的公网 IP 申请包含 IP SAN 的证书。有效期为 160 小时。HTTP-01 验证要求云安全组和主机防火墙持续开放公网 TCP 80，供签发和续期使用。账户 API 仍只通过 HTTPS 提供。[Let's Encrypt IP 证书说明](https://letsencrypt.org/2026/03/11/shorter-certs-certbot) · [证书有效期](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability) · [HTTP-01 验证](https://letsencrypt.org/docs/challenge-types/)

以下步骤假设 nginx 已运行，服务器首次为此 IP 配置证书。从仓库根目录读取发行 IP，安装官方 Certbot snap，并建立只提供验证文件的 HTTP 站点。如果现有站点已处理此 IP 的 TCP 80 请求，将示例中的验证 `location` 加入该站点，保留现有路由。[Certbot 安装说明](https://certbot.eff.org/instructions?os=snap&ws=nginx)

```sh
. scripts/deploy/personal-remote.env
lrc_ip=${DIRECTORY_ENDPOINT#https://}
sudo snap install --classic certbot
/snap/bin/certbot --version
sudo install -d -m 0755 /var/www/lrc-acme/.well-known/acme-challenge
sudo tee /etc/nginx/conf.d/lrc-acme-http.conf >/dev/null <<EOF
server {
    listen 80;
    server_name $lrc_ip;
    location ^~ /.well-known/acme-challenge/ {
        root /var/www/lrc-acme;
        try_files \$uri =404;
    }
    location / { return 404; }
}
EOF
sudo nginx -t && sudo systemctl reload nginx
```

先向测试环境做一次完整验证，再签发正式证书。首次注册时 Certbot 会提示确认 ACME 订户协议。正式签发命令将 nginx 的重载命令保存为本证书的续期钩子。以下符号链接供仓库的 HTTPS 模板读取，续期会自动指向新文件。[Certbot 签发与续期选项](https://eff-certbot.readthedocs.io/en/stable/using.html)

```sh
sudo /snap/bin/certbot certonly --dry-run --webroot -w /var/www/lrc-acme \
    --preferred-profile shortlived --ip-address "$lrc_ip" --cert-name lrc-personal
sudo /snap/bin/certbot certonly --webroot -w /var/www/lrc-acme \
    --preferred-profile shortlived --ip-address "$lrc_ip" --cert-name lrc-personal \
    --deploy-hook '/usr/sbin/nginx -t && /usr/bin/systemctl reload nginx'
sudo install -d -m 0700 /etc/lrc-directory
sudo ln -s /etc/letsencrypt/live/lrc-personal/fullchain.pem /etc/lrc-directory/fullchain.pem
sudo ln -s /etc/letsencrypt/live/lrc-personal/privkey.pem /etc/lrc-directory/privkey.pem
sudo openssl x509 -in /etc/lrc-directory/fullchain.pem -noout -dates -ext subjectAltName
```

安装下节的 HTTPS 配置后，检查 snap 的续期任务有下一次运行时间，执行模拟续期和重载，再从外部网络验证裸 IP 的实际 TLS 握手。若此 IP 的 443 端口承载多个站点，确保无 SNI 的默认 TLS 站点提供该 IP 的证书。

```sh
systemctl list-timers --all 'snap.certbot.renew*'
sudo /snap/bin/certbot renew --cert-name lrc-personal --dry-run --run-deploy-hooks
openssl s_client -connect "$lrc_ip:443" -noservername -verify_ip "$lrc_ip" -verify_return_error </dev/null
```

### 现有 VPS 的部署与维护

2026 年 12 月 1 日已上线账号目录。`lrc-directory.service` 以专用系统用户运行并监听回环 TCP 8788，数据库位于 `/var/lib/lrc-directory/accounts.sqlite`。现有 IP 站点 `/etc/nginx/sites-available/ip-minio` 在 IPv4 的 443 端口提供默认 TLS 证书，通过 `/etc/nginx/snippets/lrc-directory-locations.conf` 将账号 API 转发给后台。该站点的其他路径继续使用原有配置。公网验证覆盖 Windows 证书校验、实际登录、按设备分配与撤销，以及 UDP 中继双向转发。

2026 年 12 月 1 日，现有 VPS 通过独立的 Certbot 5.10 环境为发行 IP 签发了 Let's Encrypt IP 证书。该机已有的系统 Certbot 负责其他域名。IP 证书的稳定目录为 `/etc/letsencrypt-lrc/live/lrc-personal/`，nginx 可直接引用其中的 `fullchain.pem` 和 `privkey.pem`。专属 `lrc-ip-certbot.timer` 每六小时检查续期。IP 的 HTTP 站点用 `/var/www/lrc-acme` 提供验证文件，根路径继续跳转 HTTPS。

以下命令适用于该机的独立配置，可查看当前证书和续期记录。

```sh
sudo /opt/certbot-lrc/bin/certbot certificates --cert-name lrc-personal \
    --config-dir /etc/letsencrypt-lrc --work-dir /var/lib/letsencrypt-lrc \
    --logs-dir /var/log/letsencrypt-lrc
systemctl list-timers --all lrc-ip-certbot.timer
sudo journalctl -u lrc-ip-certbot.service -n 30 --no-pager
```

## 安装

以下命令在已安装 Python 3 和 nginx 的服务器上，从仓库根目录运行。

```sh
sudo useradd --system --user-group --home-dir /var/lib/lrc-directory --shell /usr/sbin/nologin lrc-directory
sudo install -d /opt/lrc-directory
sudo install -m 0644 scripts/deploy/directory.py scripts/deploy/personal-remote.env /opt/lrc-directory/
sudo install -d -m 0700 -o lrc-directory -g lrc-directory /var/lib/lrc-directory
sudo install -m 0644 scripts/deploy/lrc-directory.service /etc/systemd/system/
. scripts/deploy/personal-remote.env
directory_host=${DIRECTORY_ENDPOINT#https://}
sed "s/__DIRECTORY_HOST__/$directory_host/" scripts/deploy/lrc-directory.nginx.conf | sudo tee /etc/nginx/conf.d/lrc-directory.conf >/dev/null
sudo nginx -t
sudo systemctl reload nginx
sudo -u lrc-directory python3 /opt/lrc-directory/directory.py --db /var/lib/lrc-directory/accounts.sqlite account myaccount
sudo systemctl daemon-reload
sudo systemctl enable --now lrc-directory
```

`account` 通过终端隐藏输入读取密码，生成随机盐并使用 scrypt 保存密码校验值。对已有账号重设密码会撤销该账号所有设备的登录。设备令牌只以 SHA-256 摘要保存。备份数据库时使用 SQLite 的在线备份功能，或先停止服务再备份数据库和 WAL 文件。

## 验证和撤销

从客户端所在网络执行以下命令（PowerShell 使用 `curl.exe`）。HTTPS 验证成功且接口返回 HTTP 401，表示证书、反向代理和账号服务均已就绪。

```sh
. scripts/deploy/personal-remote.env
curl -sS -o /dev/null -w '%{http_code}\n' --data 'token=invalid' "$DIRECTORY_ENDPOINT/v1/heartbeat"
```

在两台电脑的面板登录同一账号后，检查设备状态并发起连接。命令行撤销单台已丢失设备的令牌时，使用该设备的完整 ID。该设备再次加入需要重新输入账号密码。

```sh
sudo -u lrc-directory python3 /opt/lrc-directory/directory.py --db /var/lib/lrc-directory/accounts.sqlite revoke myaccount DEVICE_ID
```

本地运行后端状态和 HTTP 回归测试可执行 `python3 -B scripts/deploy/test_directory.py`。测试使用临时数据库和本机回环端口。

在有桌面的 Windows 测试机运行以下命令，可用临时账号、本机中继和两个同名设备进程验证目标选择、画面帧与主动结束。测试会中断第一个目标的画面进程，检查第三台设备看到的占用状态，以及原视口能否在 30 秒内恢复。被控端主动结束后，视口继续运行 31 秒以检查重连是否停止，第二个同名目标则强制走 UDP 中继。

```powershell
cargo build -p lrc-host -p lrc-client -p lrc-relay --bins
python -B scripts/verify-personal-session.py
```
