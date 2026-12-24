<#
.SYNOPSIS
  Visual check: runs each app in apps.json off-screen, compares its client area pixel by pixel with its reference in
  refs/, and prints how much each one differs, how many pixels changed at all, and how that moved since the recorded
  score. See README.md.
.EXAMPLE
  ./tools/visual/check.ps1                      # every app, with core/target/release/ract-runner.exe
  ./tools/visual/check.ps1 -Apps ElementWeb,Cinny
  ./tools/visual/check.ps1 -Accept              # record the new scores; a baseline is made from its capture
#>
param(
  [string]$Exe,
  [string[]]$Apps,
  [string]$Out,
  [switch]$Accept,
  # Percentage points a score may grow before the check fails.
  [double]$Tolerance = 0.10
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$here = $PSScriptRoot
$core = Resolve-Path "$here\..\.."
if (-not $Exe) { $Exe = "$core\target\release\ract-runner.exe" }
if (-not $Out) { $Out = "$core\target\visual" }
if (-not (Test-Path $Exe)) { throw "runner not found: $Exe (build it, see README.md)" }
New-Item -ItemType Directory -Force $Out | Out-Null
$config = Get-Content "$here\apps.json" -Raw | ConvertFrom-Json
$scoresPath = "$here\refs\scores.json"
# One percentage per app, and under '_changed' the exact changed-pixel count of each baseline (see README.md).
$scores = @{}
$changedScores = @{}
if (Test-Path $scoresPath) {
  foreach ($prop in (Get-Content $scoresPath -Raw | ConvertFrom-Json).PSObject.Properties) {
    if ($prop.Name -eq '_changed') { $prop.Value.PSObject.Properties | ForEach-Object { $changedScores[$_.Name] = [long]$_.Value } }
    else { $scores[$prop.Name] = [double]$prop.Value }
  }
}

$rows = @()
$failed = $false
foreach ($app in $config.apps) {
  if ($Apps -and $Apps -notcontains $app.name) { continue }
  $dir = (Resolve-Path (Join-Path $core $app.dir)).Path
  $env:RACT_PUBLIC_DIR = $dir
  Remove-Item Env:RACT_PRELOAD, Env:RACT_ELECTRON_COMPAT -ErrorAction SilentlyContinue
  if ($app.preload) { $env:RACT_PRELOAD = Join-Path $here $app.preload; $env:RACT_ELECTRON_COMPAT = '1' }
  $shot = "$Out\$($app.name).png"
  $saved = & "$here\shot.ps1" -Exe $Exe -Css "$dir\bundle.css" -Js "$dir\bundle.js" -Title $app.name -Out $shot -Log "$Out\$($app.name).log"
  if (-not $saved) { throw "no capture for $($app.name)" }
  $capSize = $saved -replace '^saved ', ''
  $ref = Join-Path "$here\refs" $app.ref
  $refSize = $null
  if (Test-Path $ref) { $img = [System.Drawing.Image]::FromFile($ref); $refSize = "$($img.Width) x $($img.Height)"; $img.Dispose() }
  if ($refSize -ne $capSize) {
    # Nothing to compare with: no reference yet, or one of another size. A baseline is made from its capture when
    # accepting. A browser reference is made with ref-shot.py, so a size it does not match fails the check.
    if ($app.kind -eq 'baseline' -and $Accept) {
      Copy-Item $shot $ref -Force
      $scores[$app.name] = 0.0
      $changedScores[$app.name] = 0
      $rows += [pscustomobject]@{ App = $app.name; Kind = $app.kind; Mismatch = "made $capSize"; Recorded = ''; Delta = ''; Changed = ''; Status = 'ACCEPTED' }
      continue
    }
    $status = if ($null -eq $refSize) { 'NEW' } else { 'SIZE' }
    if ($status -eq 'SIZE') { $failed = $true }
    $rows += [pscustomobject]@{ App = $app.name; Kind = $app.kind; Mismatch = "capture $capSize, ref $refSize"; Recorded = ''; Delta = ''; Changed = ''; Status = $status }
    continue
  }
  $line = python "$here\pixdiff.py" $shot $ref "$Out\$($app.name)"
  if ($LASTEXITCODE -ne 0) { throw "pixdiff failed for $($app.name): $line" }
  $now = [double]([regex]::Match($line, 'mismatch=([\d.]+)%').Groups[1].Value)
  $changedMatch = [regex]::Match($line, 'changed=(\d+)')
  if (-not $changedMatch.Success) { throw "pixdiff printed no changed= for $($app.name): $line" }
  $nowChanged = [long]$changedMatch.Groups[1].Value
  $was = $scores[$app.name]
  $wasChanged = $changedScores[$app.name]
  $delta = if ($null -ne $was) { $now - $was } else { $null }
  $status = if ($null -eq $was) { 'NEW' } elseif ($delta -gt $Tolerance) { 'WORSE' } elseif ($delta -lt -$Tolerance) { 'BETTER' } else { 'OK' }
  # A baseline's recorded count is exact: one pixel that moved fails here even while its mismatch still reads 0.00%.
  if ($app.kind -eq 'baseline' -and $null -ne $wasChanged -and $nowChanged -ne $wasChanged -and $status -ne 'WORSE') { $status = 'MOVED' }
  if ($status -eq 'WORSE' -or $status -eq 'MOVED') { $failed = $true }
  $rows += [pscustomobject]@{
    App = $app.name; Kind = $app.kind; Mismatch = '{0:N2}%' -f $now
    Recorded = if ($null -ne $was) { '{0:N2}%' -f $was } else { '' }
    Delta = if ($null -ne $delta) { '{0:+0.00;-0.00;0.00}' -f $delta } else { '' }
    Changed = $nowChanged
    Status = $status
  }
  if ($Accept) {
    # A baseline is the Ract capture itself, so accepting makes this capture the reference: nothing differs from it.
    if ($app.kind -eq 'baseline') { Copy-Item $shot $ref -Force; $now = 0.0; $changedScores[$app.name] = 0 }
    $scores[$app.name] = $now
  }
}
Remove-Item Env:RACT_PUBLIC_DIR, Env:RACT_PRELOAD, Env:RACT_ELECTRON_COMPAT -ErrorAction SilentlyContinue
$rows | Format-Table -AutoSize | Out-String | Write-Host
Write-Host "Diffs (red = differs): $Out\<App>-diff.png"
if ($Accept) {
  $scores['_changed'] = $changedScores
  $scores | ConvertTo-Json | Set-Content $scoresPath
  Write-Host "Scores recorded in $scoresPath"
} elseif ($failed) {
  Write-Host "WORSE: a page moved away from its reference by more than $Tolerance points. MOVED: a baseline's changed pixels are not the count recorded in refs/scores.json (any pixel counts). Look at the diff, fix it, or run with -Accept if the change is intended. SIZE: the capture is not the reference's size (browser references: ref-shot.py; baselines: -Accept)."
  exit 1
}
