@echo off
setlocal
pushd "%~dp0" || exit /b 1
if not exist ".\lrc-panel.exe" (
    echo Place this launcher beside lrc-panel.exe in the extracted LRC directory.
    pause
    popd
    exit /b 1
)
rem Only this panel and its children inherit the preference. No system routes are changed.
rem A caller can select a different adapter by setting LRC_UDP_INTERFACE first.
powershell.exe -NoLogo -NoProfile -NonInteractive -Command ^
  "$ErrorActionPreference='Stop';" ^
  "if (Get-Process -Name 'lrc-panel' -ErrorAction SilentlyContinue) { Write-Host 'Exit the previous LRC panel from its tray menu first.'; exit 1 };" ^
  "if (-not $env:LRC_UDP_INTERFACE) {" ^
  "  $env:LRC_UDP_INTERFACE='signal';" ^
  "  try {" ^
  "    $cards=@(Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' } | Select-Object -ExpandProperty ifIndex);" ^
  "    $route=Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore | Where-Object { $cards -contains $_.InterfaceIndex } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | Select-Object -First 1;" ^
  "    if ($route) { $env:LRC_UDP_INTERFACE='index:' + $route.InterfaceIndex }" ^
  "  } catch { Write-Host 'Using the signaling interface.' }" ^
  "};" ^
  "Write-Host 'LRC UDP interface' $env:LRC_UDP_INTERFACE;" ^
  "Start-Process -FilePath (Join-Path $PWD.Path 'lrc-panel.exe') -WorkingDirectory $PWD.Path"
set "exitcode=%errorlevel%"
if not "%exitcode%"=="0" pause
popd
exit /b %exitcode%
