<#
.SYNOPSIS
    编译 xw 的 Windows 安装包（Inno Setup）。

.DESCRIPTION
    需要先执行 `cargo build --release` 生成 target\release\xw.exe。
    需要本机安装 Inno Setup 7（ISCC.exe）；可用 -Iscc 指定路径或设置环境变量 ISCC。

.PARAMETER Iscc
    ISCC.exe 的完整路径（可选）。

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build_installer.ps1
#>
param(
    [string]$Iscc = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\release\xw.exe"
$iss = Join-Path $root "installer\xw.iss"

if (-not (Test-Path $exe)) {
    throw "未找到 $exe，请先执行 cargo build --release"
}

if (-not $Iscc) {
    $Iscc = $env:ISCC
}
if (-not $Iscc) {
    $cmd = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($cmd) { $Iscc = $cmd.Source }
}
if (-not $Iscc) {
    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 7\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe",
        "D:\InnoSetup\ISCC.exe"
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { $Iscc = $c; break }
    }
}
if (-not $Iscc -or -not (Test-Path $Iscc)) {
    throw "未找到 ISCC.exe，请安装 Inno Setup 7 或用 -Iscc 指定路径"
}

& $Iscc "--quiet-progress" $iss
if ($LASTEXITCODE -ne 0) {
    throw "ISCC 编译失败，退出码 $LASTEXITCODE"
}
$out = Get-ChildItem (Join-Path $root "dist") -Filter "xw-v*-windows-x64-setup.exe" |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
Write-Host "安装包已生成：$($out.FullName) ($([math]::Round($out.Length / 1MB, 2)) MB)"
