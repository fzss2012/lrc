<#
.SYNOPSIS
  lrc 0.2.0 发布打包：版本号 / 协议版本 / 提交号 / 校验和，三端各一个产物。

.DESCRIPTION
  Phase 0 §6 要求：desktop/pico/harmony 各一个 0.2.0-rc，带协议版本/校验和。

  产物（dist/ 已被 .gitignore 忽略，走 GitHub Releases 分发）：
    dist/lrc-<ver>-win64/            Windows 桌面端（host/client/panel/supervisor/relay）
    dist/lrc-<ver>-win64.zip
    dist/pico-<ver>-debug.apk        PICO（需要 JDK17 + Android SDK；缺失则 SKIP）
    dist/harmony-<ver>-debug.hap     HarmonyOS（需要 DevEco/hvigor；缺失则 SKIP）
    dist/RELEASE-<ver>.md            发布说明（含协议版本/提交号/每个文件 sha256）
    dist/SHA256SUMS                 校验和清单

.EXAMPLE
  pwsh -NoProfile -File scripts/release.ps1 -Version 0.2.0-rc.1
  pwsh -NoProfile -File scripts/release.ps1 -Version 0.2.0-rc.1 -SkipBuild -SkipApps
#>
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$SkipBuild,
    [switch]$SkipApps
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
$winDir = Join-Path $dist "lrc-$Version-win64"
$notes = [System.Collections.ArrayList]::new()
$artifacts = [System.Collections.ArrayList]::new()
$skipped = [System.Collections.ArrayList]::new()

function Say([string]$message, [string]$color = 'Gray') {
    Write-Host $message -ForegroundColor $color
}

# PICO 需要 JDK 17（JDK 21/25 会挂 AGP）。优先用能验证到 17 的 JAVA_HOME，
# 否则用本机已知的 Microsoft OpenJDK 17 路径；都没有就不构建（SKIP，不伪造产物）。
function Resolve-Jdk17([string[]]$candidates) {
    # 读 JDK 自带的 release 文件判断主版本，避免执行 java -version（PowerShell 5.1 下
    # 它的 stderr 警告会被当成错误记录，配合 ErrorActionPreference=Stop 很吵）。
    foreach ($candidate in $candidates) {
        if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
        if (-not (Test-Path (Join-Path $candidate 'bin\java.exe'))) { continue }
        $releaseFile = Join-Path $candidate 'release'
        if (-not (Test-Path $releaseFile)) { continue }
        $text = Get-Content $releaseFile -Raw
        if ($text -match 'JAVA_VERSION="17\.') { return $candidate }
    }
    return $null
}

function RunGit([string[]]$gitArgs) {
    $out = & git.exe -C $root @gitArgs 2>&1
    if ($LASTEXITCODE -ne 0) { throw "git $($gitArgs -join ' ') 失败：$out" }
    return ($out | Out-String).Trim()
}

# ---- 元信息 ----
$commit = RunGit @('rev-parse', '--short', 'HEAD')
$dirty = (RunGit @('status', '--porcelain')) -ne ''
$protoVersion = 'unknown'
$protoSrc = Get-Content (Join-Path $root 'crates\lrc-proto\src\lib.rs') -Raw
if ($protoSrc -match 'PROTO_VERSION:\s*u16\s*=\s*(\d+)') { $protoVersion = $Matches[1] }
$builtAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
$commitLine = if ($dirty) { "$commit（工作区有未提交改动）" } else { $commit }
if ($dirty) { Say '警告：工作区有未提交改动，发布产物不可复现。' 'Yellow' }

Say "== 发布 $Version（协议 v$protoVersion，commit $commit）==" 'Cyan'
New-Item -ItemType Directory -Force -Path $dist | Out-Null

# ---- Windows 桌面端 ----
if (-not $SkipBuild) {
    Say '-- cargo build --release --workspace' 'Cyan'
    Push-Location $root
    try {
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（exit=$LASTEXITCODE）" }
    } finally { Pop-Location }
}

if (Test-Path $winDir) { Remove-Item $winDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $winDir | Out-Null
$desktopBins = @('lrc-host.exe', 'lrc-client.exe', 'lrc-panel.exe', 'lrc-supervisord.exe', 'lrc-ctl.exe', 'lrc-relay.exe', 'lrc-hdc.exe', 'lrc-hdc-viewer.exe')
$missing = @()
foreach ($bin in $desktopBins) {
    $src = Join-Path $root "target\release\$bin"
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $winDir $bin)
    } else {
        $missing += $bin
    }
}
if ($missing.Count -gt 0) { Say ("  跳过不存在的产物：" + ($missing -join ', ')) 'Yellow' }

# HDC 真远控组件：hosScrcpy jar + hdc（个人自用/研究，见 THIRD-PARTY-NOTICES.md）
foreach ($assetDir in @(@('tools\hos-scrcpy', 'hos-scrcpy'), @('tools\hdc', 'hdc'))) {
    $src = Join-Path $root $assetDir[0]
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $winDir $assetDir[1]) -Recurse -Force
    } else {
        Say ("  缺少 HDC 组件目录：" + $assetDir[0]) 'Yellow'
    }
}
foreach ($extra in @('THIRD-PARTY-NOTICES.md', 'docs\HDC-REMOTE-IMPLEMENTATION.md')) {
    $src = Join-Path $root $extra
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $winDir (Split-Path $extra -Leaf)) -Force
    }
}

# 文档/说明随包分发（自用部署要看的）
foreach ($doc in @('README.md', 'RELEASES.md', 'docs\USAGE.md', 'docs\SPEC-PERSONAL-REMOTE.md', 'spec\PROTOCOL.md', 'spec\CAPABILITIES.md')) {
    $src = Join-Path $root $doc
    if (Test-Path $src) {
        $dst = Join-Path $winDir (Split-Path $doc -Leaf)
        Copy-Item $src $dst
    }
}
@(
    "lrc desktop $Version",
    "protocol: v$protoVersion",
    "commit: $commit",
    "built_at: $builtAt"
) | Set-Content (Join-Path $winDir 'VERSION.txt') -Encoding UTF8

$zip = Join-Path $dist "lrc-$Version-win64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $winDir -DestinationPath $zip
[void]$artifacts.Add($zip)
Say "  桌面端：$zip" 'Green'

# ---- PICO ----
if (-not $SkipApps) {
    $picoDir = Join-Path $root 'apps\pico'
    if (-not (Test-Path (Join-Path $picoDir 'gradlew.bat'))) {
        Say '  跳过 PICO：缺 apps/pico/gradlew.bat' 'Yellow'
        [void]$skipped.Add('pico（缺 gradlew.bat）')
    } else {
        $javaHome = Resolve-Jdk17 @(
            $env:JAVA_HOME,
            'C:\Program Files\Microsoft\jdk-17.0.18.8-hotspot'
        )
        if ($null -eq $javaHome) {
            Say '  跳过 PICO：找不到 JDK17（设置 JAVA_HOME 指向 JDK17）' 'Yellow'
            [void]$skipped.Add('pico（缺 JDK17）')
        } else {
            Say "-- PICO assembleDebug（JAVA_HOME=$javaHome）" 'Cyan'
            Push-Location $picoDir
            $prev = $env:JAVA_HOME
            $env:JAVA_HOME = $javaHome
            $picoOk = $false
            try {
                & .\gradlew.bat --offline assembleDebug
                $picoOk = ($LASTEXITCODE -eq 0)
            } catch {
                Say "  PICO 构建异常：$($_.Exception.Message)" 'Yellow'
            } finally {
                $env:JAVA_HOME = $prev
                Pop-Location
            }
            if (-not $picoOk) {
                Say '  跳过 PICO：assembleDebug 失败（看上面的 Gradle 输出）' 'Yellow'
                [void]$skipped.Add('pico（assembleDebug 失败）')
            } else {
                $apk = Get-ChildItem (Join-Path $picoDir 'app\build\outputs\apk\debug') -Filter *.apk -ErrorAction SilentlyContinue |
                    Sort-Object LastWriteTime -Descending | Select-Object -First 1
                if ($null -eq $apk) {
                    Say '  跳过 PICO：找不到 apk 产物' 'Yellow'
                    [void]$skipped.Add('pico（无 apk 产物）')
                } else {
                    $dst = Join-Path $dist "pico-$Version-debug.apk"
                    Copy-Item $apk.FullName $dst -Force
                    [void]$artifacts.Add($dst)
                    Say "  PICO：$dst" 'Green'
                }
            }
        }
    }

    # ---- HarmonyOS ----
    $harmonyDir = Join-Path $root 'apps\harmony'
    $hvigor = Get-Command hvigorw -ErrorAction SilentlyContinue
    if ($null -eq $hvigor) {
        Say '  跳过 HarmonyOS：没有 hvigorw（需要 DevEco Studio command-line tools）' 'Yellow'
        [void]$skipped.Add('harmony（缺 hvigorw）')
    } else {
        Say '-- HarmonyOS assembleHap（hvigorw）' 'Cyan'
        Push-Location $harmonyDir
        try {
            & hvigorw --mode module -p module=entry@default -p product=default assembleHap --no-daemon
            if ($LASTEXITCODE -ne 0) { throw "hvigorw assembleHap 失败（exit=$LASTEXITCODE）" }
        } finally { Pop-Location }
        $hap = Get-ChildItem $harmonyDir -Recurse -Filter *.hap -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($null -eq $hap) { throw '找不到 HarmonyOS hap 产物' }
        $dst = Join-Path $dist "harmony-$Version-debug.hap"
        Copy-Item $hap.FullName $dst -Force
        [void]$artifacts.Add($dst)
        Say "  HarmonyOS：$dst" 'Green'
    }
}

# ---- 校验和 + 发布说明 ----
$sumLines = [System.Collections.ArrayList]::new()
foreach ($file in $artifacts) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLowerInvariant()
    [void]$sumLines.Add("$hash  $(Split-Path $file -Leaf)")
}
$sumFile = Join-Path $dist 'SHA256SUMS'
($sumLines -join [Environment]::NewLine) | Set-Content $sumFile -Encoding ASCII
Say "  校验和：$sumFile" 'Green'

$skippedLine = if ($skipped.Count -eq 0) { '无' } else { $skipped -join '；' }
$releaseNotes = @"
# lrc $Version

- 应用版本：$Version
- 协议版本：v$protoVersion（PROTO_VERSION；能力追加不升大版本）
- 代码提交：$commitLine
- 构建时间（UTC）：$builtAt

## 产物（SHA256 见 SHA256SUMS）

$($sumLines -join [Environment]::NewLine)

## 说明

- 桌面端为 Windows x64 release 构建；解压后先看 VERSION.txt 与 docs。
- PICO/Harmony 产物由本地工具链构建；缺失工具链时脚本会 SKIP（不会伪造产物）。
- 本次 SKIP：$skippedLine
- 构建可复现性依赖干净的 git 工作区与相同的 Rust/JDK/SDK 版本。
"@
$notesFile = Join-Path $dist "RELEASE-$Version.md"
$releaseNotes | Set-Content $notesFile -Encoding UTF8
Say "  发布说明：$notesFile" 'Green'
Say "== 完成 ==" 'Cyan'