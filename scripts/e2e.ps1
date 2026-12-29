# Runs the built app against stand-in games: windows whose exe names and paths match CS2 and VALORANT.
# Checks detection, capture, auto clips, the hotkey and the window. Real games cannot run on a build server.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
$root = "$env:RUNNER_TEMP\e2e"; $out = "$root\out"; $lib = "$root\library"
New-Item -ItemType Directory -Force $out, $lib | Out-Null
$ffmpeg = Join-Path (Split-Path (Resolve-Path $Exe)) 'ffmpeg.exe'

$source = @'
using System; using System.Drawing; using System.Windows.Forms; using System.Runtime.InteropServices;
class Game : Form {
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
  readonly DateTime start = DateTime.Now; readonly bool feed;
  Game(bool feed) {
    this.feed = feed; FormBorderStyle = FormBorderStyle.None; WindowState = FormWindowState.Maximized;
    TopMost = true; DoubleBuffered = true; BackColor = Color.FromArgb(70, 110, 100);
    var t = new Timer { Interval = 33 }; t.Tick += delegate { Invalidate(); }; t.Start();
    Shown += delegate { SetForegroundWindow(Handle); Activate(); };
  }
  // Colors and sizes measured on real matches at 720p: your own portrait has a yellow frame, your own row a yellow line around it.
  // The last row is played with an agent like Sova, whose portrait covers the left edge of the frame.
  void Line(Graphics g, int row, string killer, string victim, bool mine) {
    float u = Height / 720f, h = 22 * u, y = (64 + row * 26) * u, end = Width - 11 * u, x = end - 290 * u, split = end - 90 * u;
    using (var f = new Font("Segoe UI", 11 * u, FontStyle.Bold, GraphicsUnit.Pixel))
    using (var teal = new SolidBrush(Color.FromArgb(98, 216, 166))) using (var red = new SolidBrush(Color.FromArgb(236, 72, 80)))
    using (var yellow = new SolidBrush(Color.FromArgb(230, 244, 118))) using (var skin = new SolidBrush(Color.FromArgb(120, 85, 70))) {
      g.FillRectangle(teal, x, y, split - x, h); g.FillRectangle(red, split, y, end - split, h);
      if (mine) { g.FillRectangle(yellow, x, y, 40 * u, h); g.FillRectangle(yellow, x, y, split - x, u); g.FillRectangle(yellow, x, y + h - u, split - x, u); }
      if (row == 2) g.FillRectangle(skin, x, y + 8 * u, 40 * u, h - 8 * u); else g.FillRectangle(skin, x + 12 * u, y + 4 * u, 24 * u, h - 4 * u); g.FillRectangle(skin, end - 28 * u, y + 4 * u, 24 * u, h - 4 * u);
      g.DrawString(killer, f, Brushes.White, x + 46 * u, y + 4 * u); g.DrawString(victim, f, Brushes.White, split + 6 * u, y + 4 * u);
    }
  }
  protected override void OnPaint(PaintEventArgs e) {
    double s = (DateTime.Now - start).TotalSeconds; var g = e.Graphics;
    g.FillRectangle(Brushes.Red, 0, Height / 2, Width / 3, Height / 6);
    g.FillRectangle(Brushes.Lime, Width / 3, Height / 2, Width / 3, Height / 6);
    g.FillRectangle(Brushes.Blue, Width * 2 / 3, Height / 2, Width / 3, Height / 6);
    g.FillEllipse(Brushes.Orange, (float)(s * 200 % Width), Height * .75f, 60, 60);
    if (!feed) return;
    if (s > 14 && s < 20) Line(g, 0, "Team Mate", "Sage", false);
    if (s > 16 && s < 22) Line(g, 1, "Me", "Jett", true);
    if (s > 19 && s < 25) Line(g, 2, "Me", "Sova", true);
  }
  [STAThread] static void Main(string[] a) { Application.Run(new Game(a.Length > 0)); }
}
'@
$cs2 = "$root\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe"
$val = "$root\Riot\VALORANT-Win64-Shipping.exe"
New-Item -ItemType Directory -Force (Split-Path $cs2), (Split-Path $val) | Out-Null
Add-Type -TypeDefinition $source -OutputAssembly $cs2 -OutputType WindowsApplication -ReferencedAssemblies System.Windows.Forms, System.Drawing
Copy-Item $cs2 $val

# Stands in for an editor: takes dropped files and writes down which.
$target = "$root\droptarget.exe"
Add-Type -OutputAssembly $target -OutputType WindowsApplication -ReferencedAssemblies System.Windows.Forms, System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.IO; using System.Windows.Forms;
class Target : Form {
  [STAThread] static void Main(string[] a) {
    var f = new Target { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual, Location = new Point(0, 0), Size = new Size(160, 160), TopMost = true, AllowDrop = true, BackColor = Color.Purple };
    f.DragEnter += (s, e) => e.Effect = DragDropEffects.Copy;
    f.DragDrop += (s, e) => File.WriteAllLines(a[0], (string[])e.Data.GetData(DataFormats.FileDrop));
    Application.Run(f);
  }
}
'@
$config = "$env:APPDATA\com.v3rkku1.clips"
New-Item -ItemType Directory -Force $config | Out-Null
$json = @{ folder = $lib; seconds = 5; fps = 30; height = 720; before = 5; after = 3; sound = $false; recordAll = $true; autoCopy = $true; lengths = @{ 'Counter-Strike 2' = 8 } } | ConvertTo-Json
[IO.File]::WriteAllText("$config\config.json", $json) # Set-Content would add a BOM

function Wait-File($pattern, $seconds) {
  for ($i = 0; $i -lt $seconds * 10; $i++) {
    $f = Get-ChildItem $lib -Recurse -Filter $pattern | Where-Object Length -gt 1000 | Select-Object -First 1
    if ($f) { return $f }
    Start-Sleep -Milliseconds 100
  }
  Get-ChildItem $lib -Recurse | ForEach-Object FullName | Out-Host
  throw "No file like $pattern after $seconds s"
}
function Save-Screen($name) {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
  $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
  [Drawing.Graphics]::FromImage($bmp).CopyFromScreen(0, 0, 0, 0, $bmp.Size)
  $bmp.Save("$out\$name.png")
}
# Memory and processor use of the app, the recorder and the window. The build server has no graphics card, so ffmpeg encodes on the processor there.
function Show-Load($state, $seconds = 10) {
  $names = 'clips', 'ffmpeg', 'msedgewebview2'
  $before = @{}; Get-Process $names -ErrorAction SilentlyContinue | ForEach-Object { $before[$_.Id] = $_.TotalProcessorTime.TotalSeconds }
  Start-Sleep $seconds
  foreach ($p in Get-Process $names -ErrorAction SilentlyContinue | Group-Object Name) {
    $mb = ($p.Group | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB
    $cpu = ($p.Group | ForEach-Object { $_.TotalProcessorTime.TotalSeconds - $before[$_.Id] } | Measure-Object -Sum).Sum / $seconds
    "LOAD {0}: {1} {2:n0} MB, {3:p1} of one core" -f $state, $p.Name, $mb, $cpu | Out-Host
    if ($p.Name -eq 'clips' -and ($mb -gt 40 -or $cpu -gt .1)) { throw 'Clips is not light any more' }
  }
}
function Send-Kills($n, $mode = 'competitive', $phase = 'live') {
  $body = @{ provider = @{ steamid = '1' }; map = @{ phase = $phase; mode = $mode; name = 'de_mirage'; team_ct = @{ score = 13 }; team_t = @{ score = 9 } }; player = @{ steamid = '1'; team = 'CT'; state = @{ round_kills = $n; round_killhs = 0 }; match_stats = @{ kills = 21; deaths = 0; assists = 5; mvps = 0 }; weapons = @{ weapon_0 = @{ name = 'weapon_ak47'; type = 'Rifle'; state = 'active' } } } } | ConvertTo-Json -Depth 5
  Invoke-WebRequest http://127.0.0.1:38476 -Method Post -Body $body -UseBasicParsing | Out-Null
}
Add-Type -Name Keys -Namespace Win -MemberDefinition '[DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, int f, int e);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(IntPtr c, string title);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int how);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, int m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern void mouse_event(int f, int x, int y, int d, IntPtr e);
public struct Box { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Box r);'

$app = Start-Process $Exe -ArgumentList '--hidden' -PassThru -RedirectStandardError "$out\app.log"
$games = @()
try {
  Start-Sleep 5
  Show-Load 'no game'
  "--- CS2"
  $games += $g = Start-Process $cs2 -PassThru
  Start-Sleep 14
  Save-Screen cs2
  Show-Load 'CS2'

  $watch = [Diagnostics.Stopwatch]::StartNew()
  [Win.Keys]::keybd_event(0x77, 0, 0, 0); [Win.Keys]::keybd_event(0x77, 0, 2, 0)
  $clip = Wait-File '* Clip *.mp4' 10
  "F8 to file: $($watch.ElapsedMilliseconds) ms" | Out-Host
  Start-Sleep 3
  $copied = Get-Clipboard -Format FileDropList
  if ($copied.Name -ne $clip.Name) { throw "On the clipboard: $copied" }

  0, 1, 2, 3 | ForEach-Object { Send-Kills $_ deathmatch; Start-Sleep -Milliseconds 300 }
  Start-Sleep 6
  if (Get-ChildItem $lib -Recurse -Filter '*Kill*') { throw 'Deathmatch was clipped' }

  0, 1, 2, 3 | ForEach-Object { Send-Kills $_; Start-Sleep -Milliseconds 700 }
  $triple = Wait-File 'Triple Kill with AK-47 on Mirage *.mp4' 15
  if (Get-ChildItem $lib -Recurse -Filter 'Double Kill*') { throw 'One play gave two clips' }
  1..2 | ForEach-Object { Send-Kills 3 competitive gameover }
  Start-Sleep 1
  $match = @(Get-Content "$config\matches.jsonl")
  if ($match.Count -ne 1 -or $match[0] -notlike '*"map":"Mirage","score":`[13,9`],"won":true,"kda":`[21,0,5`]*') { throw "Wrong result of the match: $match" }
  [Win.Keys]::keybd_event(0x78, 0, 0, 0); [Win.Keys]::keybd_event(0x78, 0, 2, 0)
  Wait-File 'Screenshot on Mirage *.png' 10 | Out-Null
  $g.Kill()
  $session = Wait-File 'Counter-Strike 2 Recording *.mp4' 20

  "--- VALORANT"
  $games += $g = Start-Process $val -ArgumentList feed -PassThru
  Start-Sleep 5
  Show-Load 'VALORANT'
  Start-Sleep 5
  Save-Screen valorant
  $double = Wait-File 'Double Kill 20*.mp4' 25 # date right after: no map left over from CS2
  $g.Kill()

  "--- Window"
  (New-Object -ComObject Shell.Application).MinimizeAll() # the build server's console is in front
  Start-Sleep 1
  $screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
  $bmp = New-Object Drawing.Bitmap $screen.Width, $screen.Height
  $gfx = [Drawing.Graphics]::FromImage($bmp)
  foreach ($round in 1..5) { # slow or stuck starts do not happen every time
    Start-Process $Exe # a second start only opens the window
    $white = 0; $looks = 0; $shown = $null; $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.Elapsed.TotalSeconds -lt 40 -and (-not $shown -or $watch.ElapsedMilliseconds -lt $shown + 3000)) {
      $gfx.CopyFromScreen(0, 0, 0, 0, $bmp.Size); $looks++
      $points = foreach ($x in .3, .5, .7) { foreach ($y in .4, .6) { $bmp.GetPixel([int]($screen.Width * $x), [int]($screen.Height * $y)) } }
      if (-not ($points | Where-Object { $_.R -lt 240 -or $_.G -lt 240 -or $_.B -lt 240 })) { $white++ }
      # By title: MainWindowHandle finds a helper window that is always "visible".
      $w = [Win.Keys]::FindWindow([IntPtr]::Zero, 'Clips')
      if (-not $shown -and [Win.Keys]::IsWindowVisible($w)) { $shown = $watch.ElapsedMilliseconds }
    }
    if (-not $shown) { Save-Screen window; throw 'The window never appeared' }
    "Window $round after $shown ms, $looks looks, $white white" | Out-Host
    if ($white) { throw 'The window flashed white' }
    if ($round -lt 5) {
      [Win.Keys]::PostMessage($w, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null # WM_CLOSE
      Start-Sleep 2
      if ([Win.Keys]::IsWindowVisible([Win.Keys]::FindWindow([IntPtr]::Zero, 'Clips'))) { throw 'The window did not close' }
      if ($round -eq 4) { Show-Load 'window closed again' }
    }
  }
  Save-Screen window
  Show-Load 'window open'
  [Win.Keys]::ShowWindow($w, 6) | Out-Null
  Start-Sleep 1
  Show-Load 'window minimized'
  [Win.Keys]::ShowWindow($w, 9) | Out-Null
  Start-Sleep 1

  "--- Drag a clip into another program"
  $r = New-Object Win.Keys+Box
  [Win.Keys]::GetWindowRect($w, [ref]$r) | Out-Null
  $moveTo = { param($x, $y) [Windows.Forms.Cursor]::Position = New-Object Drawing.Point $x, $y; [Win.Keys]::mouse_event(1, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 60 }
  $press = { [Win.Keys]::mouse_event(2, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 200 }
  $release = { [Win.Keys]::mouse_event(4, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 300 }
  $x = $r.Left + 100; $y = $r.Top + 118 # "Clips" in the sidebar, below "Home"
  & $moveTo $x $y; & $press; & $release; Start-Sleep 1
  $dropped = "$out\dropped.txt"
  $games += Start-Process $target -ArgumentList "`"$dropped`"" -PassThru
  Start-Sleep 2
  $x = $r.Left + 224 + 24 + 560; $y = $r.Top + 340 # the second of two cards in a row, after the recording of the session
  function Drag-Clips($count) {
    Remove-Item $dropped -ErrorAction SilentlyContinue
    & $moveTo $x $y; & $press
    1..20 | ForEach-Object { & $moveTo ([int]($x + (80 - $x) * $_ / 20)) ([int]($y + (80 - $y) * $_ / 20)) }
    Start-Sleep -Milliseconds 800; & $moveTo 82 82
    & $release; Start-Sleep 2
    Save-Screen "drag$count"
    if (-not (Test-Path $dropped)) { throw 'Nothing arrived in the other program' }
    $files = @(Get-Content $dropped)
    "Dropped: $files" | Out-Host
    if ($files.Count -ne $count -or ($files | Where-Object { -not (Test-Path $_) }) -or $files[0] -notlike '*Double Kill*.mp4') { throw 'The wrong files were dropped' }
  }
  Drag-Clips 1
  [Win.Keys]::keybd_event(0x11, 0, 0, 0) # Ctrl and a click selects
  & $moveTo $x $y; & $press; & $release
  & $moveTo $x ($y + 275); & $press; & $release
  [Win.Keys]::keybd_event(0x11, 0, 2, 0)
  Start-Sleep 1
  Drag-Clips 2
  if ($app.HasExited) { throw 'The app closed' }

  Start-Sleep 1
  foreach ($f in $clip, $triple, $double, $session) {
    $ErrorActionPreference = 'Continue'
    $info = & $ffmpeg -hide_banner -i $f.FullName 2>&1 | Out-String
    $f.FullName.Substring($lib.Length) + "`n" + (($info -split "`n" | Select-String 'Duration|Stream') -join "`n") | Out-Host
    & $ffmpeg -v error -y -ss 2 -i $f.FullName -frames:v 1 "$out\$($f.BaseName).png" 2>&1 | Out-Null
    $ErrorActionPreference = 'Stop'
    if ($info -notmatch '1280x720' -or $info -notmatch 'Audio: aac') { throw "Bad clip: $($f.Name)" }
    if ($f -eq $clip -and $info -notmatch 'Duration: 00:00:0(7\.[5-9]|[89])') { throw 'Not the length for this game' } # 5 s is the standard
    if ($f -eq $session -and $info -notmatch 'Duration: 00:(00:[2-5]|01:)') { throw 'Not the whole session' }
  }
  if ($double.FullName -notlike '*\VALORANT\Clips\*' -or $triple.FullName -notlike '*\Counter-Strike 2\Clips\*') { throw 'Wrong folder' }
  if (Get-ChildItem $lib -Recurse -Filter *.ts) { throw 'A recording was not finished' }
  "ALL GOOD"
} finally {
  $games + $app | Where-Object { -not $_.HasExited } | ForEach-Object { $_.Kill() }
  Start-Sleep 1
  # Pictures go into the log as base64, small enough to read back from there.
  $ErrorActionPreference = 'Continue'
  foreach ($p in Get-ChildItem $out -Filter *.png) {
    & $ffmpeg -v error -y -i $p.FullName -vf 'scale=min(1024\,iw):-2' -q:v 9 "$out\p.jpg" 2>&1 | Out-Null
    "PICTURE $($p.BaseName) " + [Convert]::ToBase64String([IO.File]::ReadAllBytes("$out\p.jpg")) | Out-Host
  }
  Get-Content "$out\app.log" -ErrorAction SilentlyContinue | Select-Object -Last 30 | Out-Host
}
