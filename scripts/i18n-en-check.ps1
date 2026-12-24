param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$Scratch = (Join-Path ([System.IO.Path]::GetTempPath()) ("marklore-i18n-en-check-" + [guid]::NewGuid().ToString('N').Substring(0, 8)))
)

$ErrorActionPreference = 'Stop'

$exeFull = (Resolve-Path $Exe).Path
$exeDir = Split-Path -Parent $exeFull
New-Item -ItemType Directory -Force -Path $Scratch, "$Scratch\_data", "$Scratch\shots" | Out-Null
$scratchFull = (Resolve-Path $Scratch).Path

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-Lf($path, $text) {
    [System.IO.File]::WriteAllText($path, ($text -replace "`r`n", "`n"), $utf8)
}

Write-Lf "$scratchFull\sample.md" @'
---
title: English Chrome Sample
tags:
  - i18n
---

# English Chrome Sample

A short paragraph with **bold** text.

## Code Section

```rust
fn hello() {
    println!("hello");
}
```
'@

Write-Lf "$scratchFull\steps.txt" @"
library-idle
open-tree sample.md
mode edit
wait 150
shot $scratchFull\shots\en-edit.png
settings-open
wait 150
shot $scratchFull\shots\en-settings.png
i18n-chrome-state
"@

$logPath = Join-Path $exeDir 'marklore-gate.log'
foreach ($sidecar in @('marklore-gate.log', 'marklore-gate.settings', 'marklore-gate.session', 'marklore-gate.recent')) {
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $exeDir $sidecar)
}

$prevDataDir = $env:FOLIO_DATA_DIR
$prevLang = $env:MARKLORE_LANG
$env:FOLIO_DATA_DIR = "$scratchFull\_data"
$env:MARKLORE_LANG = 'en'
try {
    $p = Start-Process -FilePath $exeFull -ArgumentList @('--size', '1100x800', '--script', "$scratchFull\steps.txt", $scratchFull) -Wait -PassThru -NoNewWindow
    if ($p.ExitCode -ne 0) {
        Write-Error "marklore-gate exited with code $($p.ExitCode)"
    }
} finally {
    if ($null -eq $prevDataDir) { Remove-Item Env:FOLIO_DATA_DIR -ErrorAction SilentlyContinue } else { $env:FOLIO_DATA_DIR = $prevDataDir }
    if ($null -eq $prevLang) { Remove-Item Env:MARKLORE_LANG -ErrorAction SilentlyContinue } else { $env:MARKLORE_LANG = $prevLang }
}

if (-not (Test-Path $logPath)) {
    Write-Host "FAIL: missing log $logPath"
    exit 1
}

$log = [System.IO.File]::ReadAllText($logPath, $utf8)
$m = [regex]::Match($log, 'i18n-chrome-state [^\r\n]+')
if (-not $m.Success) {
    Write-Host 'FAIL: missing i18n-chrome-state output in log'
    exit 1
}
$line = $m.Value

$fail = 0
$expected = @(
    'lang=en',
    'mode:read="Read"',
    'mode:edit="Edit"',
    'toolbar:bold="Bold"',
    'outline:header="Outline"',
    'settings-nav:settings-appearance="Appearance & layout"',
    'settings-nav:settings-reading="Reading & typography"',
    'settings-nav:settings-editing="Edit"',
    'settings-nav:settings-navigation="Navigation & files"',
    'settings-nav:settings-ai="AI assistant"',
    'settings-nav:settings-system="System & updates"',
    'settings-nav:settings-shortcuts="Keyboard shortcuts"',
    'code:wrap="Wrap"',
    'code:copy="Copy"'
)

foreach ($tok in $expected) {
    if (-not $line.Contains($tok)) {
        Write-Host "FAIL: missing expected English chrome token: $tok (got: $line)"
        $fail++
    }
}

if ($line -match '[\u3400-\u9FFF\uF900-\uFAFF]') {
    Write-Host "FAIL: CJK character leaked into English chrome state: $line"
    $fail++
}

foreach ($shot in @('en-edit.png', 'en-settings.png')) {
    $p = Join-Path "$scratchFull\shots" $shot
    if (-not (Test-Path $p) -or (Get-Item $p).Length -lt 10000) {
        Write-Host "FAIL: missing or empty screenshot $p"
        $fail++
    }
}

if ($fail -gt 0) { exit 1 }
Write-Host "i18n-en-check: OK ($line)"
