<#
.SYNOPSIS
  窗口模式端到端验收：真实 lrc-host + window-probe（对端契约 C1–C7 + 老客户端兼容）。

.DESCRIPTION
  1. 构建 lrc-host 与 window-probe（debug，够快）；
  2. 起一个只监听 127.0.0.1 的 lrc-host（--video off 不是必须：能力协商会按客户端声明关闭）；
  3. 跑 window-probe（新客户端 caps 模式）：17 项断言；
  4. 跑 window-probe --legacy（老客户端兼容）：5 项断言；
  5. 任一步失败 → 退出码 1。

  需要交互式桌面（窗口枚举/裁剪/输入注入都依赖它）。CI 上只有 self-hosted 桌面
  runner 有这个条件；GitHub 托管 runner 请只跑 cargo test。

.EXAMPLE
  pwsh -NoProfile -File scripts/verify-window-host.ps1
#>
param(
    [int]$Port = 7820,
    [string]$Password = "1234",
    [int]$Display = 0,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$hostExe = Join-Path $root 'target\debug\lrc-host.exe'
$probeExe = Join-Path $root 'target\debug\examples\window-probe.exe'
$hostOut = Join-Path $root 'target\window-e2e-host.out'
$hostErr = Join-Path $root 'target\window-e2e-host.err'

function Fail([string]$message) {
    Write-Host "[FAIL] $message" -ForegroundColor Red
    exit 1
}

if (-not $SkipBuild) {
    Write-Host '== 构建 lrc-host + window-probe ==' -ForegroundColor Cyan
    Push-Location $root
    try {
        & cargo build -p lrc-host --bins --examples
        if ($LASTEXITCODE -ne 0) { Fail "cargo build 失败（exit=$LASTEXITCODE）" }
    } finally {
        Pop-Location
    }
}
if (-not (Test-Path $hostExe)) { Fail "找不到 $hostExe" }
if (-not (Test-Path $probeExe)) { Fail "找不到 $probeExe" }

# 端口占用会让会话连不上，先探测并报错（不改用随机端口：host 只认命令行参数）
$listener = $null
try {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
    $listener.Start()
} catch {
    Fail "端口 $Port 已被占用：$($_.Exception.Message)"
} finally {
    if ($null -ne $listener) { $listener.Stop() }
}

foreach ($f in @($hostOut, $hostErr)) { Remove-Item $f -Force -ErrorAction SilentlyContinue }
$hostProc = Start-Process -FilePath $hostExe -PassThru -WindowStyle Hidden -ArgumentList @(
    '--listen', "127.0.0.1:$Port",
    '--password', $Password,
    '--display', "$Display"
) -RedirectStandardOutput $hostOut -RedirectStandardError $hostErr
Start-Sleep -Milliseconds 1200
if ($hostProc.HasExited) {
    Get-Content $hostErr -ErrorAction SilentlyContinue | ForEach-Object { Write-Host $_ }
    Fail "lrc-host 启动即退出（exit=$($hostProc.ExitCode)）"
}

$exit = 0
try {
    Write-Host '== 新客户端：caps + 窗口 C1-C7 ==' -ForegroundColor Cyan
    & $probeExe --addr "127.0.0.1:$Port" --password $Password
    if ($LASTEXITCODE -ne 0) { $exit = 1 }

    Write-Host '== 老客户端：无 caps 兼容 ==' -ForegroundColor Cyan
    & $probeExe --addr "127.0.0.1:$Port" --password $Password --legacy
    if ($LASTEXITCODE -ne 0) { $exit = 1 }
} finally {
    if (-not $hostProc.HasExited) {
        Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue
    }
}

if ($exit -ne 0) {
    Write-Host '== host 日志（尾 40 行）==' -ForegroundColor Yellow
    Get-Content $hostErr -Tail 40 -ErrorAction SilentlyContinue | ForEach-Object { Write-Host $_ }
    Fail '窗口模式端到端验收失败'
}
Write-Host '[PASS] 窗口模式端到端验收通过（新客户端 17 项 + 老客户端 5 项）' -ForegroundColor Green
exit 0
