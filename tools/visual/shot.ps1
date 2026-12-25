param([string]$Exe,[string]$Css,[string]$Js,[string]$Title,[string]$Out,[string]$Log,[int]$Seconds = 15,[int]$SettleSeconds = 60)
# Runs the app with its window moved off-screen (the user keeps using the desktop), screenshots its client area
# (no window frame: the size is the page's) with PrintWindow when -Out is given, writes stderr to -Log when given,
# and kills only its own process. Prints 'saved <width> x <height>'. It throws, saving nothing, when no two captures
# in a row are the same painted picture (after -SettleSeconds and 8 tries): a bad capture is never compared.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class W { [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
public struct RECT { public int L, T, R, B; } }
"@
# Without DPI awareness the window sizes come back virtualised (at 125% they are 1600x1000 device px for the page).
[W]::SetProcessDPIAware() | Out-Null
# The runner opens the window off the desktop, unactivated and out of the taskbar; the move below is a fallback.
$env:RACT_OFFSCREEN = '1'
# The runner is a console program. Start-Process would give it a console of its own, which opens a terminal window that
# stays open when the process is killed.
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = $Exe
$start.Arguments = (@($Css, $Js, $Title) | ForEach-Object { "`"$_`"" }) -join ' '
$start.WorkingDirectory = (Get-Location).ProviderPath
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardError = [bool]$Log
$start.RedirectStandardOutput = $true
$p = [System.Diagnostics.Process]::Start($start)
# What the app prints is read and dropped: a full pipe would stop it.
$printed = $p.StandardOutput.BaseStream.CopyToAsync([System.IO.Stream]::Null)
if ($Log) {
  $logFile = [System.IO.File]::Create($Log)
  $logCopy = $p.StandardError.BaseStream.CopyToAsync($logFile)
}
# SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE: move it off-screen as soon as it exists.
$h = [IntPtr]::Zero
for ($i = 0; $i -lt 400 -and $h -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 25; $p.Refresh(); $h = $p.MainWindowHandle }
if ($h -ne [IntPtr]::Zero) { [W]::SetWindowPos($h, [IntPtr]::Zero, -6000, -6000, 0, 0, 0x0015) | Out-Null }
# One capture of the client area, or $null when there is no window or PrintWindow fails.
function Get-ClientShot {
  $p.Refresh(); $h = $p.MainWindowHandle
  if ($h -eq [IntPtr]::Zero) { return $null }
  $r = New-Object W+RECT; [W]::GetClientRect($h, [ref]$r) | Out-Null
  $w = $r.R - $r.L; $hh = $r.B - $r.T
  if ($w -le 0 -or $hh -le 0) { return $null }
  $bmp = New-Object System.Drawing.Bitmap $w, $hh
  $g = [System.Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc()
  # PW_CLIENTONLY (1), GetClientRect gives its size from 0,0. Not PW_RENDERFULLCONTENT (2): that reads the desktop
  # compositor's copy of the window, which for an off-screen window can hold only the top of the frame, the rest white.
  $ok = [W]::PrintWindow($h, $hdc, 1)
  $g.ReleaseHdc($hdc); $g.Dispose()
  if (-not $ok) { $bmp.Dispose(); return $null }
  # The uncompressed file of the bitmap, to compare one capture with the next: cheap next to a PNG.
  $raw = New-Object System.IO.MemoryStream
  $bmp.Save($raw, [System.Drawing.Imaging.ImageFormat]::Bmp)
  [pscustomobject]@{ Bitmap = $bmp; Bytes = $raw.ToArray(); Size = "$w x $hh" }
}
# A window that has not painted is one colour all over. Sampled every 16 px, enough to tell it from a page.
function Test-Painted($bmp) {
  $first = $bmp.GetPixel(0, 0).ToArgb()
  for ($y = 0; $y -lt $bmp.Height; $y += 16) {
    for ($x = 0; $x -lt $bmp.Width; $x += 16) { if ($bmp.GetPixel($x, $y).ToArgb() -ne $first) { return $true } }
  }
  $false
}
try {
  Start-Sleep $Seconds
  if ($Out) {
    # The app may be painting while it is captured, so a capture counts only when the next one is the same.
    $last = $null; $settled = $null; $why = 'no window to capture'; $taken = 0; $differed = 0
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    # A loaded machine makes each capture slow, so time alone does not end the loop: 8 tries are made at least.
    for ($try = 0; -not $settled -and -not $p.HasExited -and ($try -lt 8 -or $clock.Elapsed.TotalSeconds -lt $SettleSeconds); $try++) {
      $now = Get-ClientShot
      if ($now) {
        $taken++
        if ($last) {
          if (-not [System.Linq.Enumerable]::SequenceEqual([byte[]]$now.Bytes, [byte[]]$last.Bytes)) {
            $differed++; $why = 'no two captures in a row were the same'
          } elseif (Test-Painted $now.Bitmap) { $settled = $now }
          else { $why = 'the window is one colour all over (nothing painted)' }
          $last.Bitmap.Dispose()
        }
        $last = $now
      }
      if (-not $settled) { Start-Sleep -Milliseconds 250 }
    }
    $file = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
    if (-not $settled) {
      if ($p.HasExited) { $why = "the app exited with code $($p.ExitCode)" }
      # The last capture is kept beside the output, to be looked at. It is not compared.
      if ($last) { $last.Bitmap.Save("$file.unsettled.png") }
      $tried = "$taken captures in $([int]$clock.Elapsed.TotalSeconds) s, $differed unlike the one before"
      throw "capture did not settle for $($Title): $why ($tried). This is the capture failing, not a difference from the reference."
    }
    $settled.Bitmap.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
    "saved $($settled.Size)"
  }
} finally {
  Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
  if ($Log) { $logCopy.Wait(5000) | Out-Null; $logFile.Dispose() }
}
