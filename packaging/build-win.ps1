# 构建 Windows 单文件 FocusSnapS.exe
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
Push-Location $Root
try {
    cargo build --release
    $Exe = Join-Path $Root "target\release\FocusSnapS.exe"
    if (Test-Path $Exe) {
        $Info = Get-Item $Exe
        Write-Host ("已生成: {0} ({1:N2} MB)" -f $Exe, ($Info.Length / 1MB))
    }
} finally {
    Pop-Location
}
