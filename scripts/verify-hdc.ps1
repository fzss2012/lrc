# HDC 远控通道验收脚本（规范 spec/HDC-REMOTE.md §9 H1/H2/H4/H9 的可自动化部分）
#
# 前置：
#   1. 设备已开开发者模式 + USB/无线调试，hdc list targets 可见；
#   2. 组件（个人研究用，不提交）：设置 LRC_HOS_SCRCPY_JAR 或 LRC_HOS_SCRCPY_DIR；
#   3. 已构建：cargo build -p lrc-hdc（脚本优先用 target/release，其次 target/debug）。
#
# 用法：
#   powershell -NoProfile -File scripts/verify-hdc.ps1 -Sn 192.168.1.5:37123 -AcceptLicense
#   （-Sn 省略时自动选择唯一在线设备）

param(
    [string]$Sn = "",
    [switch]$AcceptLicense,
    [int]$ProbeSeconds = 4
)

$ErrorActionPreference = "Continue"
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$failures = New-Object System.Collections.Generic.List[string]
$results = New-Object System.Collections.Generic.List[string]

function Check([string]$name, [bool]$ok, [string]$detail) {
    if ($ok) {
        $script:results.Add("[PASS] $name  $detail")
    } else {
        $script:results.Add("[FAIL] $name  $detail")
        $script:failures.Add($name)
    }
}

# ---------- 找可执行文件 ----------
$exe = $null
foreach ($candidate in @("target\release\lrc-hdc.exe", "target\debug\lrc-hdc.exe")) {
    $p = Join-Path $Root $candidate
    if (Test-Path $p) { $exe = $p; break }
}
if (-not $exe) {
    Write-Host "找不到 lrc-hdc.exe：先运行 cargo build -p lrc-hdc" -ForegroundColor Red
    exit 2
}
Write-Host "使用 $exe" -ForegroundColor Cyan

if ($env:LRC_HOS_SCRCPY_JAR -or $env:LRC_HOS_SCRCPY_DIR) {
    Write-Host "组件来源：$($env:LRC_HOS_SCRCPY_JAR)$($env:LRC_HOS_SCRCPY_DIR)" -ForegroundColor Cyan
} else {
    Write-Host "未设置 LRC_HOS_SCRCPY_JAR/LRC_HOS_SCRCPY_DIR，尝试自动发现 DevEco Testing 插件组件…" -ForegroundColor Yellow
}

$licenseArg = @()
if ($AcceptLicense) { $licenseArg = @("--accept-license") }

# ---------- 1) 设备列表（规范 §2.2/§3.2 第 1 步） ----------
$listOut = & $exe list 2>&1 | Out-String
Write-Host $listOut
$hasDevice = if ($Sn) { $listOut -match [regex]::Escape($Sn) } else { $listOut -match "\t" }
Check "H1/H2 设备发现（hdc list targets）" $hasDevice "输出包含目标设备"
if (-not $hasDevice) {
    $results | ForEach-Object { Write-Host $_ }
    Write-Host "未发现设备，剩余用例跳过。" -ForegroundColor Red
    exit 1
}

$snArgs = @()
if ($Sn) { $snArgs = @("--sn", $Sn) }

# ---------- 2) 控制通道（H1 输入） ----------
$controlOut = & $exe control @snArgs --tap 658,1500 --key home @licenseArg 2>&1 | Out-String
Write-Host $controlOut
Check "H1 输入通道（touch RPC + uinput Home）" (($controlOut -match "touchDown") -and ($controlOut -match "OK")) "control 子命令返回 json result 与 OK"

# ---------- 3) 视频首帧 + 尺寸（H1/H2） ----------
$framePath = Join-Path $env:TEMP "lrc-hdc-verify-frame.bgra"
$probeOut = & $exe probe @snArgs --seconds $ProbeSeconds --save-frame $framePath @licenseArg 2>&1 | Out-String
Write-Host ($probeOut -split "`n" | Select-Object -Last 12 | Out-String)
$frameOk = $probeOut -match "首帧：\d+x\d+" -and (Test-Path $framePath)
$dimFile = [IO.Path]::ChangeExtension($framePath, "dim")
$dims = if (Test-Path $dimFile) { (Get-Content $dimFile -Raw).Trim() } else { "" }
$frameSize = if (Test-Path $framePath) { (Get-Item $framePath).Length } else { 0 }
$expected = 0
if ($dims -match "^(\d+)x(\d+)$") { $expected = [int64]$Matches[1] * [int64]$Matches[2] * 4 }
Check "H1/H2 视频首帧（H.264→BGRA）" ($frameOk -and $frameSize -eq $expected) "尺寸 $dims，字节 $frameSize（期望 $expected）"
Remove-Item $framePath -ErrorAction SilentlyContinue
Remove-Item $dimFile -ErrorAction SilentlyContinue

# ---------- 4) 错误注入（H9：组件缺失/版本过低路径已有单测，这里验证组件缺失提示） ----------
$oldJar = $env:LRC_HOS_SCRCPY_JAR
$oldDir = $env:LRC_HOS_SCRCPY_DIR
$env:LRC_HOS_SCRCPY_JAR = "Z:\does-not-exist\hosScrcpy.jar"
$env:LRC_HOS_SCRCPY_DIR = ""
$badOut = & $exe list 2>&1 | Out-String
$env:LRC_HOS_SCRCPY_JAR = $oldJar
$env:LRC_HOS_SCRCPY_DIR = $oldDir
# list 不需要组件；用 probe 验证组件缺失报错
$env:LRC_HOS_SCRCPY_JAR = "Z:\does-not-exist\hosScrcpy.jar"
$badProbe = & $exe probe @snArgs --seconds 1 @licenseArg 2>&1 | Out-String
$env:LRC_HOS_SCRCPY_JAR = $oldJar
$env:LRC_HOS_SCRCPY_DIR = $oldDir
Check "H9 组件缺失错误码（E_COMPONENT）" ($badProbe -match "E_COMPONENT") "输出包含 E_COMPONENT"

# ---------- 5) 手工项提示 ----------
$results | ForEach-Object { Write-Host $_ }
Write-Host ""
Write-Host "手工补充项（脚本不覆盖）：" -ForegroundColor Yellow
Write-Host "  H3 旋转：把手机横过来，probe 的尺寸应从竖屏变横屏（SPS 驱动）"
Write-Host "  H4 静止：静置 30s 应显示「画面静止」而非断流；操作手机 1s 内恢复"
Write-Host "  H5 锁屏：锁屏后提示「请先解锁手机」；解锁后自动恢复"
Write-Host "  H6 断线：拔插 USB / 切网络，30s 内自动恢复"
Write-Host "  H7 多设备：两台设备轮换 probe，端口/进程不串扰"
Write-Host "  H8 长稳：连续 30 分钟操作，fport 数不增长"
Write-Host ""
if ($failures.Count -gt 0) {
    Write-Host ("验收失败：" + ($failures -join ", ")) -ForegroundColor Red
    exit 1
}
Write-Host "自动化验收通过（H1/H2/H9 自动化部分 + 控制通道）" -ForegroundColor Green
exit 0
