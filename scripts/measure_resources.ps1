# Measures release build RAM, idle CPU, and startup latency on Windows.
# ASCII-only script so Windows PowerShell 5.1 parses it identically regardless of BOM/codepage.
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/measure_resources.ps1
param(
    [string]$ExePath = (Join-Path $PSScriptRoot "..\target\release\xw.exe"),
    [int]$SettleSeconds = 25,
    [int]$SampleSeconds = 30
)
$ErrorActionPreference = "Stop"

Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class WinMeasure {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern int GetClassName(IntPtr hWnd, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
    [DllImport("user32.dll")] public static extern IntPtr SetProcessDpiAwarenessContext(IntPtr ctx);
    [DllImport("user32.dll")] public static extern bool SystemParametersInfoW(uint uiAction, uint uiParam, out RECT pvParam, uint fWinIni);
    public struct RECT { public int Left, Top, Right, Bottom; }
}
"@
[WinMeasure]::SetProcessDpiAwarenessContext([IntPtr]::new(-4)) | Out-Null
$workArea = New-Object WinMeasure+RECT
[WinMeasure]::SystemParametersInfoW(0x0030, 0, [ref]$workArea, 0) | Out-Null

function Get-AppWindows([int]$TargetPid) {
    $all = New-Object System.Collections.Generic.List[object]
    $cb = [WinMeasure+EnumProc]{
        param($hWnd, $lParam)
        [uint32]$pidOut = 0
        [WinMeasure]::GetWindowThreadProcessId($hWnd, [ref]$pidOut) | Out-Null
        if ($pidOut -ne 0) {
            $r = New-Object WinMeasure+RECT
            [WinMeasure]::GetWindowRect($hWnd, [ref]$r) | Out-Null
            $vis = [WinMeasure]::IsWindowVisible($hWnd)
            $sb = New-Object System.Text.StringBuilder 256
            [WinMeasure]::GetWindowText($hWnd, $sb, 256) | Out-Null
            $all.Add([PSCustomObject]@{
                Pid = $pidOut; Vis = $vis; Title = $sb.ToString()
                Left = $r.Left; Top = $r.Top; Width = ($r.Right - $r.Left); Height = ($r.Bottom - $r.Top)
            })
        }
        return $true
    }
    [WinMeasure]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
    $wins = New-Object System.Collections.Generic.List[object]
    foreach ($w in $all) {
        if ($w.Pid -eq $TargetPid -and $w.Vis -and $w.Width -gt 200 -and $w.Height -gt 20) {
            $kind = "Ticker"
            if ($w.Height -gt 550 -and $w.Width -gt 700) { $kind = "Main" }
            $wins.Add([PSCustomObject]@{
                Kind = $kind; Title = $w.Title
                Left = $w.Left; Top = $w.Top; Width = $w.Width; Height = $w.Height
            })
        }
    }
    return $wins
}

function Stop-AppProcess($proc) {
    if ($proc -and -not $proc.HasExited) {
        Stop-Process -Id $proc.Id -Force
        $proc.WaitForExit(5000) | Out-Null
    }
}

Get-Process -Name "xw" -ErrorAction SilentlyContinue | Stop-Process -Force

$baseDir = Join-Path $env:TEMP ("xw-measure-" + (Get-Date -Format "yyyyMMdd-HHmmss"))
New-Item -ItemType Directory -Path $baseDir | Out-Null

# Phase 0: cold-cache startup measurement (no DB yet) then warm cache via real RSS refresh for 40s
Write-Host "Phase 0: cold start + 40s cache warm in $baseDir"
$env:XW_DATA_DIR = $baseDir
$sw0 = [System.Diagnostics.Stopwatch]::StartNew()
$p0 = Start-Process -FilePath $ExePath -PassThru -WorkingDirectory $baseDir
$coldMainMs = $null
while ($sw0.Elapsed.TotalSeconds -lt 15) {
    $wins0 = Get-AppWindows $p0.Id
    if ($wins0 | Where-Object { $_.Kind -eq "Main" }) {
        $coldMainMs = [math]::Round($sw0.Elapsed.TotalMilliseconds, 1)
        break
    }
    Start-Sleep -Milliseconds 10
}
Start-Sleep -Seconds 40
Stop-AppProcess $p0
$env:XW_DATA_DIR = $null
Write-Host "Cold start (first window visible, no cache): $coldMainMs ms"

function Measure-Phase {
    param([string]$Name, [hashtable]$Settings, [string]$DataDir)
    $tomlLines = @()
    foreach ($k in $Settings.Keys) {
        $v = $Settings[$k]
        if ($v -is [bool]) { $val = $v.ToString().ToLower() }
        elseif ($v -is [string]) { $val = '"' + $v + '"' }
        else { $val = "$v" }
        $tomlLines += "$k = $val"
    }
    [System.IO.File]::WriteAllText((Join-Path $DataDir "settings.toml"), ($tomlLines -join "`r`n"), (New-Object System.Text.UTF8Encoding($false)))

    $env:XW_DATA_DIR = $DataDir
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $ExePath -PassThru -WorkingDirectory $DataDir
    $tTicker = $null
    $tMain = $null
    $expectTicker = ($Settings["show_ticker"] -ne $false)
    $expectMain = ($Settings["start_minimized"] -ne $true)
    while ($sw.Elapsed.TotalSeconds -lt 20) {
        $wins = Get-AppWindows $p.Id
        if (-not $tTicker -and ($wins | Where-Object { $_.Kind -eq "Ticker" })) { $tTicker = [math]::Round($sw.Elapsed.TotalMilliseconds, 1) }
        if (-not $tMain -and ($wins | Where-Object { $_.Kind -eq "Main" })) { $tMain = [math]::Round($sw.Elapsed.TotalMilliseconds, 1) }
        if ((-not $expectTicker -or $tTicker) -and (-not $expectMain -or $tMain)) { break }
        Start-Sleep -Milliseconds 5
    }
    $env:XW_DATA_DIR = $null

    Start-Sleep -Seconds $SettleSeconds
    $p.Refresh()
    $wsStart = $p.WorkingSet64
    $privStart = $p.PrivateMemorySize64
    $cpuStart = (Get-Process -Id $p.Id).TotalProcessorTime.TotalMilliseconds
    $wall = [System.Diagnostics.Stopwatch]::StartNew()
    $samples = New-Object System.Collections.Generic.List[double]
    $steps = [int]($SampleSeconds * 2)
    for ($i = 0; $i -lt $steps; $i++) {
        Start-Sleep -Milliseconds 500
        $p.Refresh()
        $samples.Add($p.WorkingSet64)
    }
    $wall.Stop()
    $p.Refresh()
    $wsEnd = $p.WorkingSet64
    $privEnd = $p.PrivateMemorySize64
    $cpuEnd = (Get-Process -Id $p.Id).TotalProcessorTime.TotalMilliseconds

    $winsFinal = Get-AppWindows $p.Id
    $winDesc = ($winsFinal | ForEach-Object { "$($_.Kind)@($($_.Left),$($_.Top)) $($_.Width)x$($_.Height)" }) -join " | "

    $logicalCores = [int]$env:NUMBER_OF_PROCESSORS
    $cpuMsDelta = $cpuEnd - $cpuStart
    $cpuPctOneCore = ($cpuMsDelta / $wall.Elapsed.TotalMilliseconds) * 100.0
    $cpuPctMachine = $cpuPctOneCore / $logicalCores
    $wsArr = $samples.ToArray() | Sort-Object

    Stop-AppProcess $p

    $tomlAfter = Get-Content (Join-Path $DataDir "settings.toml") -Raw
    $posMatch = [regex]::Match($tomlAfter, "(?s)ticker_position\s*=\s*\[\s*(\d+)\s*,\s*(\d+)\s*,?\s*\]")

    return [PSCustomObject]@{
        Phase = $Name
        StartupTickerMs = $tTicker
        StartupMainWindowMs = if ($tMain) { $tMain } else { "N/A (main hidden)" }
        VisibleWindows = $winDesc
        SavedTickerPos = if ($posMatch.Success) { "($($posMatch.Groups[1].Value), $($posMatch.Groups[2].Value))" } else { "none" }
        WorkingSetMB_Min = [math]::Round(($wsArr | Select-Object -First 1) / 1MB, 2)
        WorkingSetMB_P50 = [math]::Round(($wsArr[[int]($wsArr.Count/2)]) / 1MB, 2)
        WorkingSetMB_Max = [math]::Round(($wsArr | Select-Object -Last 1) / 1MB, 2)
        PrivateMemMB = [math]::Round($privEnd / 1MB, 2)
        CpuMsDelta = [math]::Round($cpuMsDelta, 2)
        SampleWallSeconds = [math]::Round($wall.Elapsed.TotalSeconds, 1)
        IdleCpuPercent_OneCore = [math]::Round($cpuPctOneCore, 4)
        IdleCpuPercent_Machine = [math]::Round($cpuPctMachine, 5)
        DbSizeMB = [math]::Round(((Get-Item (Join-Path $DataDir "news.db")).Length) / 1MB, 2)
    }
}

$dirA = Join-Path $baseDir "ticker_standby"
New-Item -ItemType Directory -Path $dirA | Out-Null
Copy-Item (Join-Path $baseDir "news.db*") $dirA -Force -ErrorAction SilentlyContinue
$resA = Measure-Phase -Name "Ticker standby (main hidden, ticker visible)" -DataDir $dirA -Settings @{
    show_ticker = $true; start_minimized = $true; launch_on_startup = $false; ticker_interval_secs = 15
}

$dirB = Join-Path $baseDir "main_open"
New-Item -ItemType Directory -Path $dirB | Out-Null
Copy-Item (Join-Path $baseDir "news.db*") $dirB -Force -ErrorAction SilentlyContinue
$resB = Measure-Phase -Name "Main window open (ticker + main visible)" -DataDir $dirB -Settings @{
    show_ticker = $true; start_minimized = $false; launch_on_startup = $false; ticker_interval_secs = 15
}

# Standalone test: run release exe with minimal PATH (only System32), no MinGW/cargo on PATH
Write-Host "`n=== Standalone DLL check with minimal PATH (C:\Windows\System32;C:\Windows) ==="
$dirC = Join-Path $baseDir "minimal_path"
New-Item -ItemType Directory -Path $dirC | Out-Null
Copy-Item (Join-Path $baseDir "news.db*") $dirC -Force -ErrorAction SilentlyContinue
$env:XW_DATA_DIR = $dirC
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $ExePath
$psi.WorkingDirectory = $dirC
$psi.UseShellExecute = $false
$psi.EnvironmentVariables["PATH"] = "C:\Windows\System32;C:\Windows"
$psi.EnvironmentVariables["XW_DATA_DIR"] = $dirC
$pC = [System.Diagnostics.Process]::Start($psi)
Start-Sleep -Seconds 8
$pC.Refresh()
$minPathOk = -not $pC.HasExited
$minPathWins = Get-AppWindows $pC.Id
Write-Host ("Runs with minimal PATH: {0}, windows: {1}" -f $minPathOk, ($minPathWins.Count))
Stop-AppProcess $pC
$env:XW_DATA_DIR = $null

Write-Host "`n================ MEASUREMENT RESULTS ================"
Write-Host ("Work area (physical px, DPI-aware): {0},{1} - {2},{3}" -f $workArea.Left, $workArea.Top, $workArea.Right, $workArea.Bottom)
Write-Host "Logical cores: $env:NUMBER_OF_PROCESSORS"
Write-Host ("Cold start main window visible (no cache): {0} ms" -f $coldMainMs)
Write-Host ("Binary size: {0} MB" -f [math]::Round((Get-Item $ExePath).Length / 1MB, 2))
$resA, $resB | Format-List
Write-Host "Measurement data root: $baseDir"
