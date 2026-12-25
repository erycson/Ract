param([string]$Exe,[string]$Css,[string]$Js,[string]$Title,[string]$Out,[string]$Log,[int]$Seconds = 15)
# Runs the app with its window moved off-screen (the user keeps using the desktop), screenshots its client area
# (no window frame: the size is the page's) with PrintWindow when -Out is given, writes stderr to -Log when given,
# and kills only its own process. Prints 'saved <width> x <height>'.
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
Start-Sleep $Seconds
if ($Out) {
  $p.Refresh(); $h = $p.MainWindowHandle
  # The client area only: PW_CLIENTONLY (1) | PW_RENDERFULLCONTENT (2). GetClientRect gives its size from 0,0.
  $r = New-Object W+RECT; [W]::GetClientRect($h, [ref]$r) | Out-Null
  $w = $r.R - $r.L; $hh = $r.B - $r.T
  $bmp = New-Object System.Drawing.Bitmap $w, $hh
  $g = [System.Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc(); [W]::PrintWindow($h, $hdc, 3) | Out-Null; $g.ReleaseHdc($hdc)
  $bmp.Save($Out); "saved $w x $hh"
}
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
if ($Log) { $logCopy.Wait(5000) | Out-Null; $logFile.Dispose() }
