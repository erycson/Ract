param([string]$Exe,[string]$Css,[string]$Js,[string]$Title,[string]$Out,[string]$Log,[int]$Seconds = 15)
# Runs the app with its window moved off-screen (the user keeps using the desktop), screenshots it with
# PrintWindow when -Out is given, writes stderr to -Log when given, and kills only its own process.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class W { [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
public struct RECT { public int L, T, R, B; } }
"@
# The display is at 125% scaling. Without DPI awareness GetWindowRect returns virtualised sizes.
[W]::SetProcessDPIAware() | Out-Null
# The runner opens the window off the desktop, unactivated and out of the taskbar; the move below is a fallback.
$env:RACT_OFFSCREEN = '1'
$args2 = @{ FilePath = $Exe; ArgumentList = @($Css, $Js, $Title); PassThru = $true }
if ($Log) { $args2.RedirectStandardError = $Log }
$p = Start-Process @args2
# SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE: move it off-screen as soon as it exists.
$h = [IntPtr]::Zero
for ($i = 0; $i -lt 400 -and $h -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 25; $p.Refresh(); $h = $p.MainWindowHandle }
if ($h -ne [IntPtr]::Zero) { [W]::SetWindowPos($h, [IntPtr]::Zero, -6000, -6000, 0, 0, 0x0015) | Out-Null }
Start-Sleep $Seconds
if ($Out) {
  $p.Refresh(); $h = $p.MainWindowHandle
  $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
  $w = $r.R - $r.L; $hh = $r.B - $r.T
  $bmp = New-Object System.Drawing.Bitmap $w, $hh
  $g = [System.Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc(); [W]::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc)
  $bmp.Save($Out); "saved $w x $hh"
}
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
