# 从 Windows 开发机调用 yanfa2 上的 scripts/deploy-yanfa2.sh（LRC-011）。
# 用法：
#   pwsh -File scripts/remote/deploy-yanfa2.ps1 -Ref origin/feat/linux-v2
#   pwsh -File scripts/remote/deploy-yanfa2.ps1 -Rollback
param(
    [string]$Ref = "origin/feat/linux-v2",
    [switch]$Rollback,
    [switch]$NoRestart,
    [switch]$Repro,
    [switch]$Yes,
    [string]$SshConfig = "D:\lrc\.deploy\ssh-yanfa2.config"
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$script = Join-Path $root "scripts\deploy-yanfa2.sh"
if (-not (Test-Path $script)) { throw "找不到 $script" }
$remote = "/tmp/lrc-deploy-yanfa2.sh"
& scp -F $SshConfig -q $script "yanfa2:$remote"
if ($LASTEXITCODE -ne 0) { throw "scp 部署脚本失败" }
$args = @("bash $remote")
if ($Rollback) { $args += "--rollback" } else { $args += @("--ref", $Ref) }
if ($NoRestart) { $args += "--no-restart" }
if ($Repro) { $args += "--repro" }
if ($Yes) { $args += "--yes" }
& ssh -F $SshConfig yanfa2 ($args -join " ")
exit $LASTEXITCODE
