<#
.SYNOPSIS
  在 yanfa2 上安装 lrc 的被控端/控制端/控制面板（构建 + 安装 + 桌面入口 + systemd 用户服务）。
.DESCRIPTION
  1) 同步源码并在 yanfa2 上构建 lrc-host-linux / lrc-client-linux / lrc-panel-linux
  2) 二进制装到 ~/lrc/bin/
  3) 写桌面入口 ~/.local/share/applications/lrc-panel.desktop（应用菜单里可搜到）
  4) 写 systemd 用户服务（host 常驻，x11vnc 可选；面板默认接管这个 host 服务）
.EXAMPLE
  powershell -NoProfile -File scripts\remote\install-linux-clients.ps1
  powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Password 1234 -Signal 118.24.79.47:7801 -Room 1
  powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -SkipBuild
#>
param(
    [string]$Password = '1234',
    [string]$Signal   = '118.24.79.47:7801',
    [int]$Room        = 1,
    [string]$Display  = ':1',
    [string]$Auth     = '/run/user/1000/gdm/Xauthority',
    # 只推一台显示器：给 RandR 输出名（例如 DP-1）；留空 = 推整个 X root（双屏会合并）
    [string]$Monitor  = '',
    # 视频通道：auto = 有 NVENC 就用（全屏视频/滚动这类高运动内容自动切）；off = 只用块模式
    [string]$Video    = 'auto',
    [int]$VideoBitrate = 4000000,
    [int]$VideoMaxFps  = 30,
    # P2P（UDP 直连/中继）：两端要填同一个信令服务器和房间号。留空 = 只走 TCP。
    [string]$P2p      = 'auto',
    [int]$PeerWait    = 3,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$vpsKey = 'C:\Users\sss\.ssh\key117.pem'
$remKey = 'C:\Users\sss\.ssh\yanfa2_tunnel'
$vpsProxy = 'ssh -i ' + $vpsKey + ' -o StrictHostKeyChecking=no -o UserKnownHostsFile=NUL -o BatchMode=yes -W %h:%p ubuntu@118.24.79.47'
$base = @('-o', ('ProxyCommand=' + $vpsProxy), '-i', $remKey, '-o', 'StrictHostKeyChecking=no', '-o', 'UserKnownHostsFile=NUL', '-o', 'BatchMode=yes')
$sshOpts = $base + @('-p', '2222')
$scpOpts = $base + @('-P', '2222')
$target = 'yanfa2@127.0.0.1'
$prev = $ErrorActionPreference
$ErrorActionPreference = 'Continue'

function Run-Remote([string]$cmd) {
    & ssh @sshOpts $target $cmd
    if ($LASTEXITCODE -ne 0) { Write-Host ('远程命令失败: ' + $cmd) -ForegroundColor Red; return $false }
    return $true
}

if (-not $SkipBuild) {
    Write-Host '=== [1/5] 构建（host/client/panel）===' -ForegroundColor Cyan
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'scripts\remote\linux-build.ps1') -CargoArgs 'build --release -p lrc-linux --bin lrc-host-linux --bin lrc-client-linux -p lrc-panel-linux --bin lrc-panel-linux'
    if ($LASTEXITCODE -ne 0) { $ErrorActionPreference = $prev; throw '构建失败' }
}

Write-Host '=== [2/6] 安装二进制到 ~/lrc/bin ===' -ForegroundColor Cyan
Run-Remote 'mkdir -p ~/lrc/bin && cp ~/lrc-build/target/release/lrc-host-linux ~/lrc-build/target/release/lrc-client-linux ~/lrc-build/target/release/lrc-panel-linux ~/lrc/bin/ && ls -la ~/lrc/bin/' | Out-Null

Write-Host '=== [3/6] 面板配置（P2P 参数写进 config.txt）===' -ForegroundColor Cyan
# 面板的默认配置模板由二进制自己提供（--print-default-config），首次安装落盘；
# 之后按参数把 P2P 段的 signal/room/p2p/peer_wait 改成这次安装要用的值。
$cfgCmd = 'mkdir -p ~/.config/lrc && chmod 700 ~/.config/lrc && if [ ! -f ~/.config/lrc/config.txt ]; then ~/lrc/bin/lrc-panel-linux --print-default-config > ~/.config/lrc/config.txt; fi'
if ($Signal) {
    $cfgCmd = $cfgCmd + ' && sed -i "s|^signal=.*|signal=' + $Signal + '|; s|^room=.*|room=' + $Room + '|; s|^p2p=.*|p2p=' + $P2p + '|; s|^peer_wait=.*|peer_wait=' + $PeerWait + '|" ~/.config/lrc/config.txt'
}
$cfgCmd = $cfgCmd + ' && chmod 600 ~/.config/lrc/config.txt && grep -E "^(password|signal|room|p2p|peer_wait|systemd_unit)=" ~/.config/lrc/config.txt'
Run-Remote $cfgCmd | Out-Null

Write-Host '=== [4/6] 写桌面入口 ===' -ForegroundColor Cyan
# .desktop 必须是 UTF-8 无 BOM（Windows PowerShell 的 -Encoding utf8 会带 BOM，桌面环境会把整个文件当坏的）
$desktop = @"
[Desktop Entry]
Type=Application
Name=远程控制服务
Comment=lrc 控制面板（Linux X11）
Exec=__PANEL__
Terminal=false
Icon=utilities-terminal
Categories=Utility;
"@
$desktopFile = Join-Path $env:TEMP 'lrc-panel.desktop'
[System.IO.File]::WriteAllText($desktopFile, ($desktop -replace "`r`n", "`n"), [System.Text.UTF8Encoding]::new($false))
& scp @scpOpts $desktopFile ($target + ':/tmp/lrc-panel.desktop')
Run-Remote 'mkdir -p ~/.local/share/applications && sed "s|__PANEL__|$HOME/lrc/bin/lrc-panel-linux|" /tmp/lrc-panel.desktop > ~/.local/share/applications/lrc-panel.desktop && chmod 644 ~/.local/share/applications/lrc-panel.desktop && (update-desktop-database ~/.local/share/applications 2>/dev/null || true) && head -5 ~/.local/share/applications/lrc-panel.desktop' | Out-Null

Write-Host '=== [5/6] 写 systemd 用户服务 ===' -ForegroundColor Cyan
$monitorArg = if ($Monitor) { ' --monitor ' + $Monitor } else { '' }
# P2P：配置了信令服务器才传给 host；--peer-wait 调小以便 P2P 等不到对端时快速回退 TCP
$p2pArg = if ($Signal) { ' --signal ' + $Signal + ' --room ' + $Room + ' --p2p ' + $P2p + ' --peer-wait ' + $PeerWait } else { '' }
$unitHost = @"
[Unit]
Description=lrc 被控端 (X11 $Display)
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=simple
Environment=DISPLAY=$Display
Environment=XAUTHORITY=$Auth
ExecStart=%h/lrc/bin/lrc-host-linux --password $Password --display $Display$monitorArg --video $Video --video-bitrate $VideoBitrate --video-max-fps $VideoMaxFps --stats --listen 127.0.0.1:7800$p2pArg
Restart=always
RestartSec=3
StandardOutput=append:%h/lrc/host.log
StandardError=append:%h/lrc/host.log

[Install]
WantedBy=default.target
"@
$unitHostFile = Join-Path $env:TEMP 'lrc-host-linux.service'
Set-Content -Path $unitHostFile -Value ($unitHost -replace "`r`n", "`n") -NoNewline -Encoding utf8
& scp @scpOpts $unitHostFile ($target + ':/tmp/lrc-host-linux.service')

$unitVnc = @"
[Unit]
Description=x11vnc (lrc 图形通道)
After=graphical-session.target

[Service]
Type=simple
Environment=DISPLAY=$Display
ExecStart=/usr/bin/x11vnc -display $Display -auth $Auth -localhost -forever -shared -rfbport 5900 -noxdamage -nopw -o %h/lrc/x11vnc.log
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
"@
$unitVncFile = Join-Path $env:TEMP 'lrc-x11vnc.service'
Set-Content -Path $unitVncFile -Value ($unitVnc -replace "`r`n", "`n") -NoNewline -Encoding utf8
& scp @scpOpts $unitVncFile ($target + ':/tmp/lrc-x11vnc.service')

Run-Remote 'mkdir -p ~/.config/systemd/user ~/lrc && cp /tmp/lrc-host-linux.service /tmp/lrc-x11vnc.service ~/.config/systemd/user/ && systemctl --user daemon-reload && systemctl --user enable lrc-host-linux lrc-x11vnc && systemctl --user restart lrc-host-linux lrc-x11vnc && sleep 2 && systemctl --user --no-pager status lrc-host-linux | head -8' | Out-Null

Write-Host '=== [5/5] 结果 ===' -ForegroundColor Cyan
Write-Host '=== [6/6] 结果 ===' -ForegroundColor Cyan
Run-Remote 'systemctl --user is-active lrc-host-linux; echo ---; ss -lun | grep 7801 || echo "（7801 是 VPS 的，本机不监听）"; echo ---; tail -6 ~/lrc/host.log 2>/dev/null; echo ---; systemctl --user is-active lrc-x11vnc; ss -tln | grep 5900; echo ---; ls -l ~/lrc/bin/lrc-panel-linux ~/.local/share/applications/lrc-panel.desktop' | Out-Null

$ErrorActionPreference = $prev
Write-Host '完成。桌面应用菜单里搜「远程控制服务」启动面板；也可以命令行跑 ~/lrc/bin/lrc-panel-linux' -ForegroundColor Green
Write-Host '面板默认接管 lrc-host-linux 这个 systemd 用户服务（配置 systemd_unit=lrc-host-linux），不需要卸载服务。' -ForegroundColor Green
Write-Host '配置在 ~/.config/lrc/config.txt，改完重启面板生效（--config 打开目录、--reset-config 恢复默认）。' -ForegroundColor Green
Write-Host '本机连接：powershell -File scripts\remote\connect-yanfa2.ps1' -ForegroundColor Green
