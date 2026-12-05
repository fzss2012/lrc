<#
.SYNOPSIS
  PICO 真机窗口模式验收（可重复执行）：安装 APK → 账号主控 → 选择窗口 → 截图 + 摘要。

.DESCRIPTION
  依赖 pico-cli（semantic UI 自动化）与 adb。步骤：
  1) 检查 adb 设备；2) 安装 APK（可选）；3) 启动应用并等设备列表；
  4) 点击目标设备的「连接」；5) 打开「窗口 N」列表；6) 选一个窗口；
  7) 输出摘要（路径/帧率/窗口标题）+ 截图到 captures\pico-verify。

.PARAMETER Serial
  adb 序列号，默认 PB3210MGL9130107B。

.PARAMETER Target
  目标被控设备名（账号列表里的名字），默认 DESKTOP-KB56TG8。

.PARAMETER Apk
  APK 路径；传了就 adb install -r，不传就复用已安装版本。

.PARAMETER WindowTitle
  优先选择的窗口标题关键字（可选，默认选第一个可选的）。
#>
param(
  [string]$Serial = 'PB3210MGL9130107B',
  [string]$Target = 'DESKTOP-KB56TG8',
  [string]$Apk = '',
  [string]$WindowTitle = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$pico = Join-Path $env:APPDATA 'npm\pico-cli.ps1'
$package = 'com.example.lrcdesktop.p3c9f2a17'
$activity = 'com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity'
$outDir = Join-Path $root 'captures\pico-verify'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

function Step($text) { Write-Host ('== ' + $text) -ForegroundColor Cyan }
function Ensure-Adb {
  $devices = & adb devices 2>&1
  if (-not ($devices | Select-String -SimpleMatch ($Serial + "`tdevice"))) {
    $stable = ($devices -join ' | ')
    throw "adb 里没有 $Serial 的在线设备（当前: $stable）。请插好 USB 并在头显里允许调试。"
  }
}
function Query-Ui([string]$file) {
  & $pico interact query --package $package --format json 2>&1 | Out-File $file -Encoding utf8
  if (-not (Test-Path $file)) { throw 'pico-cli interact query 没有输出' }
  return Get-Content $file -Raw | ConvertFrom-Json
}
function Click-Node([string]$node) {
  $r = & $pico interact perform --package $package --node $node --action-id 16 --format json 2>&1 | Out-String
  if ($r -notmatch '"performed"\s*:\s*true') { throw ('点击失败: ' + $r) }
}
function Shot([string]$name) {
  $path = Join-Path $outDir $name
  & $pico capture screenshot --out $path --replace 2>&1 | Out-Null
  return $path
}

Step '检查 adb 设备'
Ensure-Adb
& adb -s $Serial shell svc power stayon true 2>&1 | Out-Null

if ($Apk -and (Test-Path $Apk)) {
  Step ('安装 ' + (Split-Path -Leaf $Apk))
  & adb -s $Serial install -r $Apk 2>&1 | Select-Object -Last 1 | Write-Host
}

Step '启动应用（强制重启到设备列表）'
& adb -s $Serial shell am force-stop $package 2>&1 | Out-Null
Start-Sleep -Seconds 1
& adb -s $Serial logcat -c 2>&1 | Out-Null
& adb -s $Serial shell am start -n $activity 2>&1 | Select-Object -Last 1 | Write-Host
Start-Sleep -Seconds 6
$home = Shot '1-devices.png'
$ui = Query-Ui (Join-Path $outDir 'ui-devices.json')
$rows = @($ui.content | ForEach-Object { $_.name })
Write-Host ('设备列表: ' + (($rows | Where-Object { $_ -match '可连接|使用中|离线' }) -join ' / '))

# 找目标行对应的「连接」按钮：连接按钮顺序 = 可连接设备顺序
$connectable = @($ui.content | Where-Object { $_.name -match '可连接|正在准备' })
$targetRow = $ui.content | Where-Object { $_.name -like ($Target + '*') } | Select-Object -First 1
if (-not $targetRow) { throw "设备列表里没找到目标 $Target（先确认 Windows 端已登录且在线）。" }
$targetIndex = -1
for ($i = 0; $i -lt $connectable.Count; $i++) { if ($connectable[$i].name -like ($Target + '*')) { $targetIndex = $i; break } }
$connectBtns = @($ui.controls | Where-Object { $_.name -eq '连接' })
if ($targetIndex -lt 0 -or $targetIndex -ge $connectBtns.Count) {
  throw "目标 $Target 当前不可连接（状态不是可连接）。可连接: $($connectable.name -join ', ')"
}

Step ('连接 ' + $Target)
Click-Node $connectBtns[$targetIndex].node
Start-Sleep -Seconds 8
$ui2 = Query-Ui (Join-Path $outDir 'ui-stream.json')
$streamText = @($ui2.content | ForEach-Object { $_.name })
$fpsLine = $streamText | Where-Object { $_ -match 'fps' } | Select-Object -First 1
$connected = @($ui2.controls | Where-Object { $_.name -eq '断开' }).Count -gt 0
Write-Host ('连接状态: ' + (($ui2.content | ForEach-Object { $_.name }) -join ' | '))
$shotStream = Shot '2-stream.png'
if (-not $connected -or -not $fpsLine) { throw "连接未建立：controls=$(@($ui2.controls | ForEach-Object { $_.name }) -join ',')" }
Write-Host ('推流: ' + $fpsLine) -ForegroundColor Green

Step '打开窗口列表'
$winBtn = @($ui2.controls | Where-Object { $_.name -match '^窗口' }) | Select-Object -First 1
if (-not $winBtn) { throw '流界面没有「窗口 N」按钮（对端可能不支持窗口模式）' }
Click-Node $winBtn.node
Start-Sleep -Seconds 2
$ui3 = Query-Ui (Join-Path $outDir 'ui-windows.json')
$rows3 = @($ui3.content | ForEach-Object { $_.name })
Write-Host ('窗口列表: ' + (($rows3 | Select-Object -First 12) -join ' | '))
$shotWinList = Shot '3-window-list.png'

Step '选择窗口'
$selectBtns = @($ui3.controls | Where-Object { $_.name -eq '选择' })
$candidate = $null
if ($WindowTitle -and $WindowTitle.Length -gt 0) {
  $hit = $rows3 | Where-Object { $_ -like ('*' + $WindowTitle + '*') } | Select-Object -First 1
  if ($hit) { $candidate = $hit }
}
if (-not $selectBtns -or $selectBtns.Count -eq 0) { throw '窗口列表里没有可点的「选择」按钮' }
# 按内容行顺序取第一个带「选择」的窗口（内容行与选择按钮顺序一致）
Click-Node $selectBtns[0].node
Start-Sleep -Seconds 2
$ui4 = Query-Ui (Join-Path $outDir 'ui-window-selected.json')
$rows4 = @($ui4.content | ForEach-Object { $_.name })
Write-Host ('选择后: ' + (($rows4 | Select-Object -First 8) -join ' | '))
$shotSel = Shot '4-window-selected.png'
$selectedTitle = $rows4 | Where-Object { $_ -match '^窗口' } | Select-Object -First 1

$logLines = & adb -s $Serial logcat -d -v time 2>&1 | Select-String -Pattern 'I/lrc' | ForEach-Object { $_.Line }
$logPath = Join-Path $outDir 'logcat-lrc.txt'
$logLines | Out-File $logPath -Encoding utf8

Write-Host ''
Write-Host '==== PICO 窗口模式验收摘要 ====' -ForegroundColor Yellow
Write-Host ('设备:      ' + $Serial)
Write-Host ('目标:      ' + $Target)
Write-Host ('连接:      ' + ($(if ($connected) { 'OK' } else { 'FAIL' })) + '  ' + $fpsLine)
Write-Host ('窗口列表:  ' + $shotWinList)
Write-Host ('选择结果:  ' + $selectedTitle)
Write-Host ('截图:      ' + $shotStream)
Write-Host ('           ' + $shotSel)
Write-Host ('日志:      ' + $logPath)
Write-Host ('设备页:    ' + $home)
