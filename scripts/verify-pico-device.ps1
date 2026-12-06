<#
.SYNOPSIS
  PICO 真机窗口模式验收（可重复执行）：安装 APK → 账号主控 → 选择窗口 → 回桌面 + 摘要。

.DESCRIPTION
  依赖 pico-cli（semantic UI 自动化）与 adb。每一步都用「现场 query + 立即点击」的方式，
  避开 Spatial UI 每秒刷新导致的 stale node。截图失败（头显未佩戴/黑屏）只告警不中断。

.PARAMETER Serial
  adb 序列号，默认 PB3210MGL9130107B。
.PARAMETER Target
  目标被控设备名（账号列表里的名字），默认 DESKTOP-KB56TG8。
.PARAMETER Apk
  APK 路径；传了就 adb install -r，不传就复用已安装版本。
.PARAMETER WindowTitle
  优先选择的窗口标题关键字（可选，默认选第一个未最小化的窗口）。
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
    throw ("adb 里没有 $Serial 的在线设备（当前: " + ($devices -join ' | ') + "）。请插好 USB 并在头显里允许调试。")
  }
}

function Query-Ui([string]$file) {
  & $pico interact query -d $Serial --package $package --format json 2>&1 | Out-File $file -Encoding utf8
  $raw = Get-Content $file -Raw -ErrorAction SilentlyContinue
  if (-not $raw) { throw 'pico-cli interact query 没有输出' }
  try { return $raw | ConvertFrom-Json } catch { throw ('interact query 返回的不是 JSON（头显可能休眠/窗口不可见）：' + $raw.Substring(0, [Math]::Min(300, $raw.Length))) }
}

# 现场 query + 立即点击，最多重试 6 次（Spatial UI 每秒刷新，旧 node 会 stale）
function Click-Name([string]$exact = '', [string]$pattern = '', [int]$index = 0) {
  for ($try = 0; $try -lt 6; $try++) {
    $ui = Query-Ui (Join-Path $outDir ('ui-click-' + $try + '.json'))
    $cands = @($ui.controls)
    if ($exact.Length -gt 0) { $cands = @($cands | Where-Object { $_.name -eq $exact }) }
    elseif ($pattern.Length -gt 0) { $cands = @($cands | Where-Object { $_.name -match $pattern }) }
    if ($cands.Count -gt $index) {
      $node = $cands[$index]
      $r = & $pico interact perform -d $Serial --package $package --node $node.node --action-id 16 --format json 2>&1 | Out-String
      if ($r -match '"performed"\s*:\s*true') { Write-Host ('  点击: ' + $node.name); return $node }
    }
    Start-Sleep -Milliseconds 500
  }
  throw ('点击失败，找不到可点控件: exact=[' + $exact + '] pattern=[' + $pattern + '] index=' + $index)
}

function Shot([string]$name) {
  $path = Join-Path $outDir $name
  try { & $pico capture screenshot -d $Serial --out $path --replace 2>&1 | Out-Null } catch { }
  if (Test-Path $path) { return $path }
  Write-Warning ('截图失败（头显休眠/未佩戴）: ' + $name)
  return ''
}

Step '检查 adb 设备'
Ensure-Adb
& adb -s $Serial shell svc power stayon true 2>&1 | Out-Null

if ($Apk -and (Test-Path $Apk)) {
  Step ('安装 ' + (Split-Path -Leaf $Apk))
  & adb -s $Serial install -r $Apk 2>&1 | Select-Object -Last 1 | Write-Host
}

Step '唤醒头显 + 启动应用（强制重启到设备列表）'
& adb -s $Serial shell input keyevent KEYCODE_WAKEUP 2>&1 | Out-Null
& adb -s $Serial shell am force-stop $package 2>&1 | Out-Null
Start-Sleep -Seconds 1
& adb -s $Serial logcat -c 2>&1 | Out-Null
& adb -s $Serial shell am start -n $activity 2>&1 | Select-Object -Last 1 | Write-Host
Start-Sleep -Seconds 6
$shotDevices = Shot '1-devices.png'
# 应用冷启动/系统繁忙时设备列表可能晚几秒才出来：最多等 30s
$ui = $null
for ($boot = 0; $boot -lt 12; $boot++) {
  try {
    $ui = Query-Ui (Join-Path $outDir 'ui-devices.json')
    if (@($ui.controls).Count -gt 0 -or @($ui.content).Count -gt 0) { break }
  } catch { }
  Start-Sleep -Seconds 2
}
if (-not $ui) { throw '应用启动 30s 后仍拿不到 UI（头显可能休眠/应用崩溃）' }
$ui = Query-Ui (Join-Path $outDir 'ui-devices.json')

# 上一轮异常退出可能留下占用：等目标从「使用中」回到「可连接」（最多 60s）
$waitDeadline = (Get-Date).AddSeconds(60)
while ($true) {
  $probe = $ui.content | Where-Object { $_.name -like ($Target + '*') } | Select-Object -First 1
  if ($probe -and $probe.name -match '可连接|正在准备') { break }
  if ((Get-Date) -gt $waitDeadline) { break }
  Start-Sleep -Seconds 5
  $ui = Query-Ui (Join-Path $outDir 'ui-devices.json')
}
$rows = @($ui.content | ForEach-Object { $_.name })
Write-Host ('设备列表: ' + (($rows | Where-Object { $_ -match '可连接|使用中|离线' }) -join ' / '))

# 连接按钮顺序 = 可连接设备顺序（设备列表只给可连接/正在准备的行出按钮）
$connectable = @($ui.content | Where-Object { $_.name -match '可连接|正在准备' })
$targetIndex = -1
for ($i = 0; $i -lt $connectable.Count; $i++) { if ($connectable[$i].name -like ($Target + '*')) { $targetIndex = $i; break } }
if ($targetIndex -lt 0) { throw ("目标 $Target 当前不可连接。可连接: " + ($connectable.name -join ', ')) }

Step ('连接 ' + $Target)
Click-Name -exact '连接' -index $targetIndex | Out-Null
$fpsLine = ''
$connected = $false
$ui2 = $null
for ($t = 0; $t -lt 15; $t++) {
  Start-Sleep -Seconds 1
  $ui2 = Query-Ui (Join-Path $outDir 'ui-stream.json')
  $streamText = @($ui2.content | ForEach-Object { $_.name })
  $fpsLine = $streamText | Where-Object { $_ -match 'fps' } | Select-Object -First 1
  $hasDisconnect = @($ui2.controls | Where-Object { $_.name -eq '断开' }).Count -gt 0
  if ($fpsLine -and $hasDisconnect) { $connected = $true; break }
}
Write-Host ('连接状态: ' + (($ui2.content | ForEach-Object { $_.name }) -join ' | '))
$shotStream = Shot '2-stream.png'
if (-not $connected) { throw ('连接未建立：controls=' + (($ui2.controls | ForEach-Object { $_.name }) -join ',')) }
Write-Host ('推流: ' + $fpsLine) -ForegroundColor Green

Step '打开窗口列表'
Click-Name -pattern '^窗口 \d+$' | Out-Null
Start-Sleep -Seconds 1
$ui3 = Query-Ui (Join-Path $outDir 'ui-windows.json')
$rows3 = @($ui3.content | ForEach-Object { $_.name })
Write-Host ('窗口列表: ' + (($rows3 | Select-Object -First 12) -join ' | '))
$shotWinList = Shot '3-window-list.png'

Step '选择窗口'
# PICO 的窗口行本身就是按钮（名称形如「标题  1920x1080」「…（最小化）」），没有单独的「选择」按钮
$rowBtns = @($ui3.controls | Where-Object {
  $_.role -eq 'Button' -and $_.name -match '\d+x\d+' -and
  $_.name -notmatch '^(断开|窗口 \d+|上一页|下一页|刷新|关闭|整桌面|返回桌面)'
})
if (-not $rowBtns -or $rowBtns.Count -eq 0) { throw ('窗口列表里没有可点的窗口行：' + (($ui3.controls | ForEach-Object { $_.name }) -join ' | ')) }
$pick = $null
if ($WindowTitle -and $WindowTitle.Length -gt 0) { $pick = $rowBtns | Where-Object { $_.name -like ('*' + $WindowTitle + '*') } | Select-Object -First 1 }
if (-not $pick) { $pick = $rowBtns | Where-Object { $_.name -notmatch '（最小化）' } | Select-Object -First 1 }
if (-not $pick) { $pick = $rowBtns[0] }
Write-Host ('选中行: ' + $pick.name)
$sw = [System.Diagnostics.Stopwatch]::StartNew()
Click-Name -exact $pick.name | Out-Null
$selectedTitle = ''
$viewportMs = -1
for ($t = 0; $t -lt 20; $t++) {
  Start-Sleep -Milliseconds 250
  $ui4 = Query-Ui (Join-Path $outDir 'ui-window-selected.json')
  $rows4 = @($ui4.content | ForEach-Object { $_.name })
  $selectedTitle = $rows4 | Where-Object { $_ -match '^窗口：' } | Select-Object -First 1
  if ($selectedTitle) { $viewportMs = [int]$sw.ElapsedMilliseconds; break }
}
$rows4 = @($ui4.content | ForEach-Object { $_.name })
Write-Host ('选择后: ' + (($rows4 | Select-Object -First 8) -join ' | '))
$shotSel = Shot '4-window-selected.png'
if (-not $selectedTitle) { throw '选择窗口后没看到「窗口：」状态（视口切换失败/窗口不可选）' }
Write-Host ('视口切换: ' + $selectedTitle + '（约 ' + $viewportMs + ' ms）') -ForegroundColor Green

Step '返回桌面'
$backOk = $false
try { Click-Name -exact '返回桌面' | Out-Null; Start-Sleep -Seconds 1; $ui5 = Query-Ui (Join-Path $outDir 'ui-desktop.json'); $backOk = (@($ui5.content | ForEach-Object { $_.name }) -join ' ') -match '桌面' } catch { }
$shotBack = Shot '5-back-to-desktop.png'

$logLines = & adb -s $Serial logcat -d -v time 2>&1 | Select-String -Pattern 'I/lrc' | ForEach-Object { $_.Line }
$logPath = Join-Path $outDir 'logcat-lrc.txt'
$logLines | Out-File $logPath -Encoding utf8

Write-Host ''
Write-Host '==== PICO 窗口模式验收摘要 ====' -ForegroundColor Yellow
Write-Host ('设备:      ' + $Serial)
Write-Host ('目标:      ' + $Target)
Write-Host ('连接:      OK  ' + $fpsLine)
Write-Host ('窗口数量:  ' + $rowBtns.Count + '（列表内容: ' + (($rows3 | Select-Object -First 6) -join ' / ') + '）')
Write-Host ('选择:      ' + $selectedTitle + '  切换约 ' + $viewportMs + ' ms')
Write-Host ('返回桌面:  ' + $(if ($backOk) { 'OK' } else { '未见桌面状态（可能窗口列表未关闭）' }))
Write-Host ('截图:      ' + $shotDevices)
Write-Host ('           ' + $shotStream)
Write-Host ('           ' + $shotWinList)
Write-Host ('           ' + $shotSel)
Write-Host ('           ' + $shotBack)
Write-Host ('日志:      ' + $logPath)
