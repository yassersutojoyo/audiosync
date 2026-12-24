# The app used by hand on a clean Windows runner, run by
# .github/workflows/by-hand-windows.yml: one Scream sound card (MS-PL, checked
# by hash, runner only) that reads as the PC's own speaker, the fake AirPlay
# receiver in a container as the second speaker, a quiet tone as the music, and
# then a real pointer and real keys. UI Automation only says where a control is
# and what it reads; it presses nothing, except in the one line that asks
# whether pressing through it differs. results.txt has a line per step, each
# picture is numbered in order, and each launch leaves its debug log and
# settings file.
#
#   pwsh scripts/stranger/windows_by_hand.ps1 -Exe <audiosync.exe> -Work <folder> [-Rx <stranger_rx.exe>] [-Legs presets,equalizer]
param(
  [Parameter(Mandatory)] [string] $Exe,
  [Parameter(Mandatory)] [string] $Work,
  [string] $Rx = '',
  [string] $Legs = 'presets,equalizer,calibrate,volume,keyboard,themes,restart,windows',
  # The card and the receiver's container are there from an earlier call.
  [switch] $Warm
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this script installs a driver and moves the pointer and the volume: CI runners only' }
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$Exe = (Resolve-Path $Exe).Path
if ($Rx) { $Rx = (Resolve-Path $Rx).Path }
function Note([string] $Line) { "step $(Get-Date -Format HH:mm:ss) $Line" | Tee-Object -FilePath "$Work/result.txt" -Append }

# The keyboard harness's own helpers and the volume calls of the default output's.
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$script:results = New-Object System.Collections.Generic.List[string]
$script:failed = 0
$log = Join-Path $env:TEMP 'audiosync-debug.log'
$data = Join-Path $env:LOCALAPPDATA 'AudioSync'
$settings = Join-Path $data 'settings.json'
$strings = { param($node) $node -is [System.Management.Automation.Language.StringConstantExpressionAst] }
$functions = { param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] }
function Read-Script([string] $Name) { [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot $Name), [ref] $null, [ref] $null) }
$keys = Read-Script 'windows_keys.ps1'
Add-Type -TypeDefinition ($keys.FindAll($strings, $true) | Where-Object Value -Match 'public static class Keys' | Select-Object -First 1).Value
$wanted = 'Record', 'Wait-Until', 'Get-AppWindows', 'Find-Window', 'Focus-Window', 'Save-Shot'
foreach ($f in $keys.FindAll($functions, $true) | Where-Object { $_.Name -in $wanted }) { . ([scriptblock]::Create($f.Extent.Text)) }
$device = Read-Script 'windows_default_device.ps1'
Add-Type -TypeDefinition ($device.FindAll($strings, $true) | Where-Object Value -Match 'public static class Endpoints' | Select-Object -First 1).Value
$silent = (Get-Content -Raw (Join-Path $PSScriptRoot 'windows_silent_output.ps1')) -replace "`r`n", "`n"
if ($silent -notmatch '(?s)public static class NamedDevnode \{.*?\n\}\n') { throw 'no NamedDevnode class in windows_silent_output.ps1' }
Add-Type -TypeDefinition "using System;`nusing System.Runtime.InteropServices;`n$($Matches[0])"

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;

// A pointer that travels and a keyboard, through the stream real ones feed.
public static class Hand {
  [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] static extern void mouse_event(uint flags, int dx, int dy, int data, UIntPtr extra);
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] static extern uint MapVirtualKey(uint code, uint mapType);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern short VkKeyScan(char c);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, int[] rect);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int w, int h, uint flags);
  [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint action, uint on, IntPtr value, uint flags);
  static int X, Y;

  // A dragged window moves along with the pointer, as on an ordinary PC; a server moves it at the end.
  public static void DragWholeWindows() { SystemParametersInfo(0x25, 1, IntPtr.Zero, 3); }

  // The window as Windows has it: x, y, width, height.
  public static int[] Place(IntPtr window) {
    var r = new int[4];
    GetWindowRect(window, r);
    return new[] { r[0], r[1], r[2] - r[0], r[3] - r[1] };
  }

  public static void PutBack(IntPtr window, int[] place) { SetWindowPos(window, IntPtr.Zero, place[0], place[1], place[2], place[3], 0x14); }

  public static void Move(int x, int y, int steps, int pause) {
    int fromX = X, fromY = Y;
    for (int i = 1; i <= steps; i++) {
      X = fromX + (x - fromX) * i / steps;
      Y = fromY + (y - fromY) * i / steps;
      SetCursorPos(X, Y);
      mouse_event(1, 0, 0, 0, UIntPtr.Zero);
      Thread.Sleep(pause);
    }
  }

  public static void Button(bool down, bool right) { mouse_event(right ? (down ? 8u : 16u) : (down ? 2u : 4u), 0, 0, 0, UIntPtr.Zero); }

  public static void Wheel(int notches) { mouse_event(0x800, 0, 0, notches * 120, UIntPtr.Zero); }

  // The arrows, Page and Home keys are extended keys on a keyboard.
  static void Key(byte vk, bool up) {
    uint flags = (vk >= 0x21 && vk <= 0x28 ? 1u : 0u) | (up ? 2u : 0u);
    keybd_event(vk, (byte)MapVirtualKey(vk, 0), flags, UIntPtr.Zero);
  }

  public static void Tap(byte vk, byte held) {
    if (held != 0) Key(held, false);
    Key(vk, false);
    Thread.Sleep(30);
    Key(vk, true);
    if (held != 0) Key(held, true);
  }

  public static void Type(string text) {
    foreach (char c in text) {
      short key = VkKeyScan(c);
      Tap((byte)(key & 0xff), (key & 0x100) != 0 ? (byte)0x10 : (byte)0);
      Thread.Sleep(40);
    }
  }

  // How many pixels of a cut of a picture have about the colour rgb.
  public static int Count(byte[] a, int stride, int left, int top, int w, int h, int rgb) {
    int count = 0, height = a.Length / stride;
    for (int y = Math.Max(0, top); y < Math.Min(height, top + h); y++)
      for (int x = Math.Max(0, left); x < Math.Min(stride / 4, left + w); x++) {
        int i = y * stride + x * 4;
        if (Math.Abs(a[i] - (rgb & 255)) + Math.Abs(a[i + 1] - (rgb >> 8 & 255)) + Math.Abs(a[i + 2] - (rgb >> 16 & 255)) <= 30) count++;
      }
    return count;
  }

  // The pixels two pictures of one window differ in: how many, and their box.
  public static int[] Changed(byte[] a, byte[] b, int stride, int height) {
    int count = 0, left = int.MaxValue, top = int.MaxValue, right = -1, bottom = -1;
    for (int y = 0; y < height; y++)
      for (int x = 0; x < stride / 4; x++) {
        int i = y * stride + x * 4;
        if (Math.Abs(a[i] - b[i]) + Math.Abs(a[i + 1] - b[i + 1]) + Math.Abs(a[i + 2] - b[i + 2]) < 24) continue;
        count++;
        left = Math.Min(left, x); right = Math.Max(right, x); top = Math.Min(top, y); bottom = Math.Max(bottom, y);
      }
    return count == 0 ? new[] { 0, 0, 0, 0, 0 } : new[] { count, left, top, right - left + 1, bottom - top + 1 };
  }
}
'@
$VK = @{ Tab = 0x09; Enter = 0x0D; Escape = 0x1B; Space = 0x20; PageUp = 0x21; PageDown = 0x22; End = 0x23; Home = 0x24
  Left = 0x25; Up = 0x26; Right = 0x27; Down = 0x28; VolumeDown = 0xAE; VolumeUp = 0xAF; Control = 0x11; Shift = 0x10; Windows = 0x5B; b = 0x42; c = 0x43; q = 0x51; a = 0x41 }

function Tap([string] $Key, [int] $Times = 1, [string] $Held = '') {
  for ($t = 0; $t -lt $Times; $t++) {
    [Hand]::Tap([byte] $VK[$Key], [byte] $(if ($Held) { $VK[$Held] } else { 0 }))
    Start-Sleep -Milliseconds 120
  }
  Start-Sleep -Milliseconds 200
}
function Click-At([double] $X, [double] $Y, [switch] $Right) {
  [Hand]::Move([int] $X, [int] $Y, 8, 12)
  Start-Sleep -Milliseconds 150
  [Hand]::Button($true, [bool] $Right)
  Start-Sleep -Milliseconds 60
  [Hand]::Button($false, [bool] $Right)
  Start-Sleep -Milliseconds 700
}
function Drag([double] $X, [double] $Y, [double] $ToX, [double] $ToY) {
  [Hand]::Move([int] $X, [int] $Y, 8, 12)
  Start-Sleep -Milliseconds 150
  [Hand]::Button($true, $false)
  Start-Sleep -Milliseconds 100
  [Hand]::Move([int] $ToX, [int] $ToY, 15, 25)
  Start-Sleep -Milliseconds 150
  [Hand]::Button($false, $false)
  Start-Sleep -Milliseconds 700
}

# The shown element named $Name, of the control type $Type when given.
function Find-El([string] $Name, [string] $Type = '', [double] $Seconds = 5, $In = $null) {
  $c = New-Object System.Windows.Automation.PropertyCondition($A::NameProperty, $Name)
  $deadline = (Get-Date).AddSeconds($Seconds)
  do {
    foreach ($w in $(if ($In) { @($In) } else { Get-AppWindows })) {
      try {
        foreach ($e in $w.FindAll($Scope::Descendants, $c)) {
          $i = $e.Current
          if ((-not $Type -or $i.ControlType.ProgrammaticName -eq "ControlType.$Type") -and $i.BoundingRectangle.Width -ge 1) { return $e }
        }
      } catch [System.Windows.Automation.ElementNotAvailableException] { }
    }
    Start-Sleep -Milliseconds 200
  } while ((Get-Date) -lt $deadline)
  $null
}
function Click-On([string] $Name, [string] $Type = '', $In = $null, [switch] $Right) {
  $e = Find-El $Name $Type 5 $In
  if (-not $e) { throw "nothing named '$Name' $Type to click" }
  $r = $e.Current.BoundingRectangle
  Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2) -Right:$Right
}
function Get-Value($Element) {
  foreach ($pattern in [System.Windows.Automation.RangeValuePattern]::Pattern, [System.Windows.Automation.ValuePattern]::Pattern) {
    $p = $null
    if ($Element -and $Element.TryGetCurrentPattern($pattern, [ref] $p)) { return $p.Current.Value }
  }
  $null
}
# '-5 dB' as -5; the equalizer writes its minus as U+2212.
function Get-Num($Element) {
  if ("$(Get-Value $Element)" -replace [char] 0x2212, '-' -match '[-+]?\d+(\.\d+)?') { return [double] $Matches[0] }
  throw "no number in '$(Get-Value $Element)' of '$($Element.Current.Name)'"
}
function Test-On($Element) { $Element.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'On' }
function Get-Toggles {
  $c = New-Object System.Windows.Automation.PropertyCondition($A::IsTogglePatternAvailableProperty, $true)
  @(foreach ($w in Get-AppWindows) { $w.FindAll($Scope::Descendants, $c) })
}
function Get-Saved {
  for ($i = 0; $i -lt 10; $i++) {
    try { return Get-Content -Raw $settings | ConvertFrom-Json } catch { Start-Sleep -Milliseconds 200 }
  }
  throw 'the settings file can not be read'
}
function Get-Front {
  $h = [Keys]::GetForegroundWindow()
  Get-AppWindows | Where-Object { [IntPtr] $_.Current.NativeWindowHandle -eq $h } | Select-Object -First 1
}
function Get-Focus {
  try { $A::FocusedElement.Current } catch { $null }
}
$script:shots = 0
function Shot([string] $Name, $Window = $null) {
  if (-not $Window) { $Window = Get-Front }
  if (-not $Window) { $Window = $script:main }
  $script:shots++
  $file = '{0:00}-{1}' -f $script:shots, $Name
  Save-Shot $Window $file
  Write-Host "picture $file"
}
# Every named element of the app: type, name, value and place.
function Save-Tree([string] $Name) {
  $lines = foreach ($w in Get-AppWindows) {
    "== $($w.Current.Name) $($w.Current.BoundingRectangle)"
    foreach ($e in $w.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
      try { if ($e.Current.Name) { "$($e.Current.ControlType.ProgrammaticName -replace '^ControlType\.', '') '$($e.Current.Name)' value '$(Get-Value $e)' $(if (-not $e.Current.IsEnabled) { 'off ' })$($e.Current.BoundingRectangle)" } } catch { }
    }
  }
  $lines | Set-Content -Encoding utf8 "$Work/tree-$Name.txt"
}
function Has-Text([string] $Pattern) {
  foreach ($w in Get-AppWindows) {
    foreach ($e in $w.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
      try { if ($e.Current.Name -match $Pattern) { return $e.Current.Name } } catch { }
    }
  }
  $null
}

function Open-App([switch] $Fresh) {
  if ($Fresh) {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $data
    New-Item -ItemType Directory -Force -Path $data | Out-Null
    '{"version":3,"appearance":"light"}' | Set-Content -Encoding ascii $settings
  }
  Remove-Item -Force -ErrorAction SilentlyContinue $log
  $env:AUDIOSYNC_DEBUG = '1'
  $script:app = Start-Process -FilePath $Exe -WorkingDirectory (Split-Path $Exe) -PassThru
  $null = $script:app.Handle
  Remove-Item Env:AUDIOSYNC_DEBUG
  $script:main = $null
  [void] (Wait-Until { ($script:main = Get-AppWindows | Where-Object { $_.Current.Name -eq 'AudioSync' } | Select-Object -First 1) -ne $null } 30)
  if (-not $script:main) { throw 'no main window within 30 s' }
  $script:mainHandle = $script:main.Current.NativeWindowHandle
  Start-Sleep -Seconds 4
  Focus-Window $script:main
}
$script:launches = 0
# Out the way a user goes: Ctrl+Q in the main window.
function Close-App([string] $Name) {
  $script:launches++
  $id = '{0:00}-{1}' -f $script:launches, $Name
  if ($script:app -and -not $script:app.HasExited) {
    Focus-Window $script:main
    Tap 'q' -Held 'Control'
    $gone = Wait-Until { $script:app.HasExited } 15
    if ($gone) { Record $Name 'Ctrl+Q' ($script:app.ExitCode -eq 0) "the app quits by itself (exit code $($script:app.ExitCode))" }
    else { Record $Name 'Ctrl+Q' $false 'the app is still running after 15 s'; Stop-Process -Id $script:app.Id -Force; Start-Sleep -Seconds 2 }
  } elseif ($script:app) {
    Record $Name 'still running' $false "the app ended on its own, exit code $('0x{0:X8}' -f $script:app.ExitCode)"
  }
  if (Test-Path $log) { Copy-Item -Force $log "$Work/debug-$id.log" }
  if (Test-Path $settings) { Copy-Item -Force $settings "$Work/settings-$id.json" }
}

# A speaker's switch, by the pointer.
function Set-Speaker([string] $Match, [bool] $On) {
  $row = $null
  [void] (Wait-Until { $null -ne ($script:row = Get-Toggles | Where-Object { $_.Current.Name -match $Match } | Select-Object -First 1) } 30)
  $row = $script:row
  if (-not $row) { throw "no speaker row matching '$Match'" }
  if ((Test-On $row) -ne $On) {
    $r = $row.Current.BoundingRectangle
    Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
    Start-Sleep -Seconds 2
  }
  $now = Get-Toggles | Where-Object { $_.Current.Name -match $Match } | Select-Object -First 1
  if ((Test-On $now) -ne $On) { throw "the switch of '$($now.Current.Name)' did not go $(if ($On) { 'on' } else { 'off' })" }
}
$own = 'Scream|^Speakers'
$net = 'Stranger Receiver'
# Speakers that were on at the quit are chosen again, with the streaming off.
# A notice about the double sound moves everything down seconds after a start.
function Both-On {
  foreach ($match in $net, $own, '^Streaming$') { Set-Speaker $match $true }
  Start-Sleep -Seconds 6
}
function Find-Like([string] $Pattern, [string] $Type) {
  foreach ($w in Get-AppWindows) {
    foreach ($e in $w.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
      try { if ($e.Current.Name -match $Pattern -and $e.Current.ControlType.ProgrammaticName -eq "ControlType.$Type" -and $e.Current.BoundingRectangle.Width -ge 1) { return $e } } catch { }
    }
  }
  $null
}
$ownVolume = '^(Speakers|.*Scream).* volume$'

# Where a level slider's knob is at $Value: the knob is $Knob wide, inside the track.
function Get-KnobX($Element, [double] $Value, [double] $Knob) {
  $r = $Element.Current.BoundingRectangle
  $r.X + $Knob / 2 + ($r.Width - $Knob) * $Value / 100
}
function Get-Windows { [math]::Round(100 * [Endpoints]::Level(), 1) }

$leg = @{}
$leg.presets = {
  Open-App -Fresh
  Save-Tree 'start'
  Shot 'start'
  Note "switches at the start: $((Get-Toggles | ForEach-Object { "'$($_.Current.Name)'=$(Test-On $_)" }) -join ', ')"
  foreach ($match in $own, $net) { Set-Speaker $match $false }
  $save = "Save as Preset$([char] 0x2026)"
  Click-On 'Presets' 'Button'
  Shot 'presets-open-no-speaker-on'
  Click-On $save 'Button'
  $why = Has-Text '^Turn on the speakers you want in the preset'
  Record 'presets' 'Save as Preset, no speaker on' ([bool] $why -and -not (Find-El 'Preset name' 'Edit' 1)) "no name field; the caption says '$why'"
  Shot 'save-with-no-speaker-on'

  foreach ($match in $net, $own) { Set-Speaker $match $true }
  Start-Sleep -Seconds 3
  Shot 'both-speakers-on'
  Click-On $save 'Button'
  $field = Find-El 'Preset name' 'Edit' 3
  Record 'presets' 'Save as Preset by a click' ([bool] $field) 'the name field comes up'
  Record 'presets' 'the field has the focus' ((Get-Focus).Name -eq 'Preset name') "the focus is on '$((Get-Focus).Name)'"
  Shot 'name-field'
  [Hand]::Type('Evening mix')
  Shot 'name-typed'
  Tap 'Enter'
  Record 'presets' 'Enter saves it' (Wait-Until { @((Get-Saved).speaker_presets).name -contains 'Evening mix' }) "saved: $(@((Get-Saved).speaker_presets).name -join ', ')"
  Start-Sleep -Milliseconds 600
  Shot 'first-preset-saved'
  Record 'presets' 'it is the one in use' ((Get-Value (Find-El 'Presets' 'Button')) -eq 'Evening mix') "Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))'"

  # The question from the maintainer's PC: does pressing through UI Automation differ?
  $invoked = Find-El $save 'Button'
  try { $invoked.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke() } catch { Note "invoke: $($_.Exception.Message)" }
  $field = Find-El 'Preset name' 'Edit' 3
  Record 'presets' 'Save as Preset through UI Automation' ([bool] $field) 'the name field comes up the same way'
  [Hand]::Type('Not kept')
  Tap 'Escape'
  Record 'presets' 'Escape in the name field' (-not (Find-El 'Preset name' 'Edit' 1) -and @((Get-Saved).speaker_presets).Count -eq 1) 'the field goes and nothing is saved'

  $slider = Find-El "$net volume" 'Slider'
  $before = Get-Num $slider
  $y = $slider.Current.BoundingRectangle.Y + $slider.Current.BoundingRectangle.Height / 2
  Drag (Get-KnobX $slider $before 18) $y (Get-KnobX $slider 30 18) $y
  $party = Get-Num (Find-El "$net volume" 'Slider')
  Note "the receiver's volume $before, then $party"
  Click-On $save 'Button'
  [Hand]::Type('Party')
  Tap 'Enter'
  Record 'presets' 'a second one' (Wait-Until { @((Get-Saved).speaker_presets).Count -eq 2 }) "saved: $(@((Get-Saved).speaker_presets).name -join ', ')"
  Start-Sleep -Milliseconds 600
  Shot 'two-presets'
  Click-On 'Evening mix' 'Button'
  Start-Sleep -Seconds 1
  $back = Get-Num (Find-El "$net volume" 'Slider')
  Record 'presets' 'pick the other one' (((Get-Value (Find-El 'Presets' 'Button')) -eq 'Evening mix') -and [math]::Abs($back - $before) -lt 1) "Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))' and the receiver's volume went $party to $back (saved at $before)"
  Shot 'picked-the-first'

  Click-On 'Options for Evening mix' 'Button'
  Shot 'preset-menu'
  Save-Tree 'preset-menu'
  Click-On "Rename$([char] 0x2026)"
  $field = Find-El 'Preset name' 'Edit' 3
  Record 'presets' 'Rename by the menu' ([bool] $field) "the name is a field with '$(Get-Value $field)' in it"
  Shot 'rename-field'
  [Hand]::Type('Late night')
  Tap 'Enter'
  Record 'presets' 'Enter renames it' (Wait-Until { @((Get-Saved).speaker_presets).name -contains 'Late night' }) "saved: $(@((Get-Saved).speaker_presets).name -join ', '); Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))'"
  Shot 'renamed'

  # The computer's own row: the test receiver answers -20 dB whatever it is told.
  $slider = Find-Like $ownVolume 'Slider'
  $y = $slider.Current.BoundingRectangle.Y + $slider.Current.BoundingRectangle.Height / 2
  Drag (Get-KnobX $slider (Get-Num $slider) 18) $y (Get-KnobX $slider 40 18) $y
  $member = { (@((Get-Saved).speaker_presets) | Where-Object name -EQ 'Late night').members | Where-Object key -Match '^lc:|^local' | ForEach-Object volume }
  $old = & $member
  Click-On 'Late night' 'Button' -Right
  Shot 'preset-menu-by-right-click'
  Click-On 'Update to Current Settings'
  Record 'presets' 'Update to Current Settings' (Wait-Until { "$(& $member)" -ne "$old" }) "the saved volume of the computer's own speaker went $old to $(& $member), its row reads $(Get-Value (Find-Like $ownVolume 'Slider'))"
  Shot 'updated'

  Click-On 'Options for Late night' 'Button'
  Click-On 'Delete'
  Record 'presets' 'Delete' (Wait-Until { @((Get-Saved).speaker_presets).name -notcontains 'Late night' }) "saved: $(@((Get-Saved).speaker_presets).name -join ', '); Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))'; the focus is on '$((Get-Focus).Name)'"
  Start-Sleep -Milliseconds 600
  Shot 'deleted'
  Close-App 'presets'

  Open-App
  Record 'presets' 'after a restart' ([bool] (Find-El 'Party' 'Button' 3)) "the list still has Party: $(@((Get-Saved).speaker_presets).name -join ', ')"
  Shot 'presets-after-restart'
  Close-App 'presets-again'
}

$leg.equalizer = {
  Open-App
  Both-On
  Click-On 'Equalizer' 'Button' $script:main
  $eq = $null
  [void] (Wait-Until { $null -ne ($script:eq = Find-Window 'Equalizer') } 8)
  if (-not $script:eq) { throw 'no Equalizer window' }
  Start-Sleep -Milliseconds 600
  Save-Tree 'equalizer'
  Shot 'equalizer-open' $script:eq
  $bands = { @(foreach ($name in 'Preamp', '32 Hz', '64 Hz', '125 Hz', '250 Hz', '500 Hz', '1 kHz', '2 kHz', '4 kHz', '8 kHz', '16 kHz') { (Get-Num (Find-El $name 'Slider' 3 $script:eq)) }) }
  $power = { Get-Toggles | Where-Object { $_.Current.Name -eq 'Equalizer' } | Select-Object -First 1 }
  Note "the bands at first: $((& $bands) -join ' '); on: $(Test-On (& $power))"
  if (-not (Test-On (& $power))) {
    $r = (& $power).Current.BoundingRectangle
    Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
  }
  Record 'equalizer' 'switched on' (Test-On (& $power)) 'by a click on its switch'
  $knobY = { param($e, $gain) $r = $e.Current.BoundingRectangle; $r.Y + 8 + ($r.Height - 16) * (12 - $gain) / 24 }
  foreach ($pull in @(@('64 Hz', 6), @('4 kHz', -5))) {
    $name, $to = $pull
    $e = Find-El $name 'Slider' 3 $script:eq
    $x = $e.Current.BoundingRectangle.X + $e.Current.BoundingRectangle.Width / 2
    Drag $x (& $knobY $e (Get-Num $e)) $x (& $knobY $e $to)
    $now = Get-Num (Find-El $name 'Slider' 3 $script:eq)
    Record 'equalizer' "drag $name to $to dB" ([math]::Abs($now - $to) -le 0.5) "it reads $now"
  }
  Shot 'equalizer-dragged' $script:eq
  # The focus is on the band dragged last.
  $at = Get-Num (Find-El '4 kHz' 'Slider' 3 $script:eq)
  foreach ($press in @(@('Up', 4, 2), @('Down', 1, -0.5), @('Right', 2, 1), @('Left', 1, -0.5), @('PageUp', 1, 0))) {
    $key, $times, $by = $press
    Tap $key $times
    $now = Get-Num (Find-El '4 kHz' 'Slider' 3 $script:eq)
    Record 'equalizer' "$key x$times on 4 kHz" ([math]::Abs($now - $at - $by) -lt 0.01) "$at to $now dB"
    $at = $now
  }
  Tap 'Tab'
  Tap 'Up' 3
  Record 'equalizer' 'Tab, then Up x3 on 8 kHz' ((Get-Num (Find-El '8 kHz' 'Slider' 3 $script:eq)) -eq 1.5) "it reads $(Get-Value (Find-El '8 kHz' 'Slider' 3 $script:eq)); the focus is on '$((Get-Focus).Name)'"
  Shot 'equalizer-keys' $script:eq
  $set = (& $bands) -join ' '
  $saved = { "$((Get-Saved).equalizer.gains_db -join ' ')" }
  [void] (Wait-Until { (& $saved) -ne '' -and "$((Get-Saved).equalizer.gains_db[8])" -eq '1.5' } 5)
  Note "bands: $set; settings file: on $((Get-Saved).equalizer.enabled), $(& $saved)"

  foreach ($want in $false, $true) {
    $r = (& $power).Current.BoundingRectangle
    Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
    $kept = (& $bands) -join ' '
    Record 'equalizer' "bypass $(if ($want) { 'ended' } else { 'on' })" ((Test-On (& $power)) -eq $want -and $kept -eq $set -and (Wait-Until { (Get-Saved).equalizer.enabled -eq $want })) "the bands stay ($kept); the main window reads '$(Get-Value (Find-El 'Equalizer' 'Button' 3 $script:main))'"
    Shot "equalizer-$(if ($want) { 'on-again' } else { 'bypassed' })" $script:eq
  }
  Tap 'Escape'
  Record 'equalizer' 'Escape' (Wait-Until { -not (Find-Window 'Equalizer') }) 'the window closes'
  $reopen = {
    Click-On 'Equalizer' 'Button' $script:main
    if (-not (Wait-Until { $null -ne ($script:eq = Find-Window 'Equalizer') } 8)) { throw 'no Equalizer window' }
    Start-Sleep -Milliseconds 600
  }
  & $reopen
  Record 'equalizer' 'closed and opened' (((& $bands) -join ' ') -eq $set) "the bands read $((& $bands) -join ' ')"
  Close-App 'equalizer'
  Open-App
  & $reopen
  Record 'equalizer' 'after a restart' (((& $bands) -join ' ') -eq $set -and (Test-On (& $power))) "the bands read $((& $bands) -join ' ')"
  Shot 'equalizer-after-restart' $script:eq
  Click-On 'Reset' 'Button' $script:eq
  $zero = (@(0) * 11) -join ' '
  Record 'equalizer' 'Reset' (((& $bands) -join ' ') -eq $zero) "the bands read $((& $bands) -join ' '); on: $(Test-On (& $power))"
  Shot 'equalizer-reset' $script:eq
  Click-On 'Close' 'Button' $script:eq
  if (-not (Wait-Until { -not (Find-Window 'Equalizer') } 3)) { Focus-Window $script:eq; Tap 'Escape' }
  & $reopen
  Record 'equalizer' 'Reset, closed and opened' (((& $bands) -join ' ') -eq $zero) "the bands read $((& $bands) -join ' '); settings file $(& $saved)"
  Focus-Window $script:eq
  Tap 'Escape'
  Close-App 'equalizer-again'
}

# The source menu by the pointer. While the whole system is the source and no
# silent output is there, the computer's own speaker gets no copy of its own.
function Pick-Source([string] $Pattern) {
  Click-On 'Audio Source' 'Button' $script:main
  Shot 'source-menu'
  $item = $null
  foreach ($type in 'MenuItem', 'ListItem', 'RadioButton', 'CheckBox', 'Button') { if (-not $item) { $item = Find-Like $Pattern $type } }
  if (-not $item) { Save-Tree 'source-menu'; Tap 'Escape'; throw "no source like '$Pattern'" }
  $said = $item.Current.Name
  $r = $item.Current.BoundingRectangle
  Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
  Start-Sleep -Seconds 2
  Note "source: picked '$said', the button reads '$(Get-Value (Find-El 'Audio Source' 'Button' 3 $script:main))'"
}

$leg.calibrate = {
  Open-App
  Both-On
  $state = {
    $s = Get-Saved
    $outputs = foreach ($set in $s.outputs, $s.airplay) { foreach ($p in $set.PSObject.Properties) { "$($p.Name): on $($p.Value.enabled) volume $($p.Value.volume) delay $($p.Value.delay_ms)" } }
    "Windows $(Get-Windows) muted $([Endpoints]::Muted()); Master $(Get-Value (Find-El 'Master volume' 'Slider' 3 $script:main)); $($outputs -join '; '); airplay $($s.airplay_adjustment_ms); switches $((Get-Toggles | ForEach-Object { "$($_.Current.Name)=$(Test-On $_)" }) -join ', ')"
  }
  $name = 'Calibrate All Speakers'
  Note "with All System Audio: Calibrate enabled $((Find-El $name 'Button').Current.IsEnabled), '$(Has-Text '^Turn on .* to calibrate')'"
  Shot 'calibrate-off'
  Pick-Source '^(Windows ?)?Terminal'
  Start-Sleep -Seconds 5
  $before = & $state
  $button = Find-El $name 'Button'
  Note "Calibrate button: enabled $($button.Current.IsEnabled), '$($button.Current.HelpText)'"
  Shot 'before-calibrate'
  Click-On $name 'Button' $script:main
  Start-Sleep -Milliseconds 800
  Save-Tree 'calibrate-sheet'
  Shot 'calibrate-sheet'
  $close = Find-El 'Close the calibration results' 'Button' 3
  Record 'calibrate' 'opened' ([bool] $close) 'the sheet is over the main window'
  $starts = { @(foreach ($e in $script:main.FindAll($Scope::Descendants, (New-Object System.Windows.Automation.PropertyCondition($A::NameProperty, 'Calibrate All Speakers')))) { if ($e.Current.ControlType.ProgrammaticName -eq 'ControlType.Button') { $e } }) }
  # The button in the sheet is the lower one.
  $go = & $starts | Sort-Object { $_.Current.BoundingRectangle.X } | Select-Object -Last 1
  Note "the sheet's button: enabled $($go.Current.IsEnabled) at $($go.Current.BoundingRectangle)"
  $r = $go.Current.BoundingRectangle
  Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
  Shot 'calibrate-started'
  Start-Sleep -Seconds 6
  Save-Tree 'calibrate-running'
  Shot 'calibrate-after-6-s'
  $cancel = Find-El 'Cancel' 'Button' 1
  if ($cancel) {
    Click-On 'Cancel' 'Button'
    Start-Sleep -Seconds 2
    Record 'calibrate' 'Cancel' (-not (Find-El 'Cancel' 'Button' 0.5)) 'the run stops'
    Shot 'calibrate-cancelled'
  }
  $says = Has-Text 'microphone|Calibration cancelled|input'
  Record 'calibrate' 'what it says without a microphone' ([bool] $says) "'$says'"
  if (Find-El 'Close the calibration results' 'Button' 1) { Click-On 'Close the calibration results' 'Button' }
  Record 'calibrate' 'closed' (-not (Find-El 'Close the calibration results' 'Button' 1) -and -not $script:app.HasExited) 'the sheet is gone and the app runs'
  Start-Sleep -Seconds 3
  $after = & $state
  Record 'calibrate' 'everything as before' ($after -eq $before) "before: $before | after: $after"
  Shot 'after-calibrate'
  # Once more, out by Escape.
  Click-On $name 'Button' $script:main
  Start-Sleep -Milliseconds 800
  Tap 'Escape'
  Record 'calibrate' 'Escape on the sheet' (-not (Find-El 'Close the calibration results' 'Button' 1)) 'the sheet is gone'
  Pick-Source '^All System Audio'
  Close-App 'calibrate'
}

$leg.volume = {
  [Endpoints]::SetLevel(0.5)
  Open-App
  Both-On
  Save-Tree 'volume'
  Shot 'volume-start'
  Note "the network speaker's row reads $(Get-Value (Find-El "$net volume" 'Slider' 3 $script:main))"
  foreach ($which in @(@('Master volume', 16), @((Find-Like $ownVolume 'Slider').Current.Name, 18))) {
    $name, $knob = $which
    $read = { (Get-Num (Find-El $name 'Slider' 3 $script:main)) }
    $short = $name -replace ' volume', ''
    $e = Find-El $name 'Slider' 5 $script:main
    if (-not $e) { Record $short 'slider' $false "no slider named '$name'"; continue }
    $follow = $name -eq 'Master volume'
    $y = $e.Current.BoundingRectangle.Y + $e.Current.BoundingRectangle.Height / 2
    Drag (Get-KnobX $e (& $read) $knob) $y (Get-KnobX $e 60 $knob) $y
    $at = & $read
    Record $short 'drag to 60' ([math]::Abs($at - 60) -le 1) "it reads $at, Windows $(Get-Windows)"
    foreach ($press in @(@('Right', 3, 3), @('Left', 1, -1), @('Up', 1, 1), @('Down', 2, -2), @('PageUp', 1, 10), @('PageDown', 2, -20))) {
      $key, $times, $by = $press
      $windows = Get-Windows
      Tap $key $times
      Start-Sleep -Milliseconds 400
      $now = & $read
      $ok = [math]::Abs($now - $at - $by) -le 0.6
      if ($follow) { $said = "Windows went $windows to $(Get-Windows)" } else { $ok = $ok -and (Get-Windows) -eq $windows; $said = "Windows stays at $(Get-Windows)" }
      Record $short "$key x$times" $ok "$at to $now; $said"
      if ($follow) { Record $short "Windows' volume follows $key" ([math]::Abs((Get-Windows) - $now) -le 1) "Master $now, Windows $(Get-Windows)" }
      $at = $now
    }
    Shot "$(if ($follow) { 'Master' } else { 'row' })-after-keys"
    foreach ($to in 25, 75, 45) {
      $windows = Get-Windows
      Drag (Get-KnobX $e (& $read) $knob) $y (Get-KnobX $e $to $knob) $y
      Start-Sleep -Milliseconds 500
      $now = & $read
      $ok = [math]::Abs($now - $to) -le 1
      if (-not $follow) { $ok = $ok -and (Get-Windows) -eq $windows }
      Record $short "drag to $to" $ok "it reads $now, Windows $(Get-Windows)"
      if ($follow) { Record $short "Windows' volume follows the drag" ([math]::Abs((Get-Windows) - $now) -le 1) "Master $now, Windows $(Get-Windows)" }
    }
    Shot "$(if ($follow) { 'Master' } else { 'row' })-after-drags"
  }
  # The other way around: the volume keys of a keyboard.
  $read = { (Get-Num (Find-El 'Master volume' 'Slider' 3 $script:main)) }
  $was = Get-Windows
  Tap 'VolumeUp' 2
  Start-Sleep -Milliseconds 800
  Record 'Master' 'volume key up x2' ((Get-Windows) -gt $was -and [math]::Abs((Get-Windows) - (& $read)) -le 1) "Windows went $was to $(Get-Windows), Master reads $(& $read)"
  Tap 'VolumeDown' 2
  Start-Sleep -Milliseconds 800
  Record 'Master' 'volume key down x2' ([math]::Abs((Get-Windows) - (& $read)) -le 1) "Windows $(Get-Windows), Master reads $(& $read)"
  Shot 'volume-end'
  Close-App 'volume'
}

# One window's picture as pixels, for comparing.
function Get-Pixels($Window) {
  $r = $Window.Current.BoundingRectangle
  $shot = New-Object System.Drawing.Bitmap ([int] $r.Width), ([int] $r.Height)
  [System.Drawing.Graphics]::FromImage($shot).CopyFromScreen([int] $r.X, [int] $r.Y, 0, 0, $shot.Size)
  $area = New-Object System.Drawing.Rectangle 0, 0, $shot.Width, $shot.Height
  $lock = $shot.LockBits($area, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  $bytes = [byte[]]::new($lock.Stride * $shot.Height)
  [System.Runtime.InteropServices.Marshal]::Copy($lock.Scan0, $bytes, 0, $bytes.Length)
  $shot.UnlockBits($lock)
  [pscustomobject] @{ Bitmap = $shot; Bytes = $bytes; Stride = $lock.Stride; X = $r.X; Y = $r.Y }
}

function Save-Cuts([string] $Name, $Cuts) {
  if (-not $Cuts.Count) { return }
  $sheet = New-Object System.Drawing.Bitmap 1020, ([int] [math]::Ceiling($Cuts.Count / 3) * 92)
  $g = [System.Drawing.Graphics]::FromImage($sheet)
  $g.Clear([System.Drawing.Color]::White)
  $font = New-Object System.Drawing.Font 'Segoe UI', 8
  for ($i = 0; $i -lt $Cuts.Count; $i++) {
    $c = $Cuts[$i]
    $x = ($i % 3) * 340 + 4; $y = [int] [math]::Floor($i / 3) * 92 + 2
    $g.DrawString($c.Text.Substring(0, [math]::Min(52, $c.Text.Length)), $font, [System.Drawing.Brushes]::Black, $x, $y)
    $g.DrawImage($c.Shot, (New-Object System.Drawing.Rectangle $x, ($y + 16), $c.W, $c.H), (New-Object System.Drawing.Rectangle $c.X, $c.Y, $c.W, $c.H), [System.Drawing.GraphicsUnit]::Pixel)
  }
  $sheet.Save("$Work/stops-$Name.png", [System.Drawing.Imaging.ImageFormat]::Png)
}

# Tab through a window until the focus is back where it began. Each stop has to
# change something on the screen; stops-<name>.png holds a cut of every stop.
function Step-Around([string] $Name, $Window, [int] $Most = 60) {
  $cuts = New-Object System.Collections.Generic.List[object]
  $seen = New-Object System.Collections.Generic.List[string]
  $dark = @()
  [Hand]::Move([int] ($Window.Current.BoundingRectangle.Right - 3), [int] ($Window.Current.BoundingRectangle.Y + 3), 4, 10)
  Start-Sleep -Milliseconds 700
  $was = Get-Pixels $Window
  $round = $false
  for ($i = 1; $i -le $Most; $i++) {
    Tap 'Tab'
    Start-Sleep -Milliseconds 150
    $f = Get-Focus
    $place = if ($f) { "$($f.ControlType.ProgrammaticName -replace '^ControlType\.', '') '$($f.Name)' $($f.BoundingRectangle)" } else { 'nothing' }
    $now = Get-Pixels $Window
    $same = $now.Bytes.Length -eq $was.Bytes.Length
    $box = if ($same) { [Hand]::Changed($was.Bytes, $now.Bytes, $now.Stride, $now.Bitmap.Height) } else { @(1, 0, 0, $now.Bitmap.Width, $now.Bitmap.Height) }
    if ($seen.Count -and $place -eq $seen[0]) { $round = $true; break }
    if ($box[0] -eq 0) { $dark += "$i $place" }
    $seen.Add($place)
    $r = if ($f -and $f.BoundingRectangle.Width -ge 1) { $f.BoundingRectangle } else { New-Object System.Windows.Rect ($now.X + $box[1]), ($now.Y + $box[2]), ([math]::Max(1, $box[3])), ([math]::Max(1, $box[4])) }
    $cuts.Add([pscustomobject] @{ Shot = $now.Bitmap; X = [int] ($r.X - $now.X - 12); Y = [int] ($r.Y - $now.Y - 12); W = [int] [math]::Min(330, $r.Width + 24); H = [int] [math]::Min(70, $r.Height + 24); Text = "$i $($f.Name)" })
    $was = $now
  }
  $seen | Set-Content -Encoding utf8 "$Work/stops-$Name.txt"
  Save-Cuts $Name $cuts
  Record "keys, $Name" 'Tab around' ($round -or $seen.Count -eq 1) "$($seen.Count) stops, $(if ($round) { 'back at the first' } else { "not back at the first after $Most" })"
  Record "keys, $Name" 'the focus shows' ($dark.Count -eq 0 -or $seen.Count -eq 1) $(if ($seen.Count -eq 1) { 'one stop, which had the focus from the start' } elseif ($dark) { "nothing changed on the screen at: $($dark -join '; ')" } else { 'every stop changed the picture' })
}
# Tab until the control named $Name has the focus.
function Tab-To([string] $Name, [int] $Most = 110) {
  for ($i = 0; $i -le $Most; $i++) {
    if ((Get-Focus).Name -eq $Name) { return }
    Tap 'Tab'
  }
  throw "Tab never reached '$Name' in $Most presses"
}

$leg.keyboard = {
  Open-App
  Both-On
  # Folded as a fresh window has them.
  Step-Around 'main' $script:main
  $gear = @(@(0, 'zone', 'AudioSync'), @(2, 'remote', 'Web Remote'), @(3, 'settings', 'Settings'), @(4, 'guide', 'AudioSync Guide'), @(5, 'about', 'About AudioSync'))
  foreach ($item in $gear) {
    $index, $short, $title = $item
    try {
      Focus-Window $script:main
      Tab-To 'Options'
      Tap 'Enter'
      Start-Sleep -Milliseconds 300
      Tap 'Down' ($index + 1)
      if ($index -eq 0) { Shot 'gear-menu-by-keys' }
      Tap 'Enter'
      if ($index -eq 0) {
        Start-Sleep -Seconds 1
        $f = Get-Focus
        Shot 'keys-new-zone'
        Record 'keys, zone' 'opened' ($f.ControlType.ProgrammaticName -eq 'ControlType.Edit') "the focus is on the field '$($f.Name)'"
        [Hand]::Type('Upstairs')
        Tap 'Enter'
        Start-Sleep -Seconds 1
        Record 'keys, zone' 'Enter names it' ([bool] (Find-Like 'Upstairs' 'Button') -or [bool] (Has-Text 'Upstairs')) "a zone named Upstairs is listed; the focus is on '$((Get-Focus).Name)'"
        Shot 'keys-zone-named'
        continue
      }
      $script:w = $null
      if (-not (Wait-Until { $null -ne ($script:w = Find-Window $title) } 8)) { Record "keys, $short" 'opened' $false "no '$title' window"; Shot "no-$short"; Tap 'Escape'; continue }
      Start-Sleep -Milliseconds 700
      $front = Get-Front
      Record "keys, $short" 'opened' ($front -and $front.Current.NativeWindowHandle -eq $script:w.Current.NativeWindowHandle) "its window is in front; the focus is on '$((Get-Focus).Name)'"
      Shot "keys-$short" $script:w
      Step-Around $short $script:w
      Tap 'Escape'
      $gone = Wait-Until { -not (Find-Window $title) } 4
      Start-Sleep -Milliseconds 500
      $front = Get-Front
      Record "keys, $short" 'Escape' ($gone -and $front -and $front.Current.NativeWindowHandle -eq $script:mainHandle) "the window is $(if ($gone) { 'gone' } else { 'still there' }), in front is '$($front.Current.Name)', the focus is on '$((Get-Focus).Name)'"
      if (-not $gone) { Shot "stuck-$short" $script:w; $script:w.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close() }
    } catch { Record "keys, $short" 'leg' $false "stopped: $($_.Exception.Message)"; Shot "stopped-$short"; Tap 'Escape' }
  }
  try {
    Focus-Window $script:main
    Tab-To 'Equalizer'
    Tap 'Enter'
    if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Equalizer') } 8)) { throw 'no Equalizer window' }
    Start-Sleep -Milliseconds 700
    Step-Around 'equalizer' $script:w
    Tap 'Escape'
    $gone = Wait-Until { -not (Find-Window 'Equalizer') } 4
    Start-Sleep -Milliseconds 500
    Record 'keys, equalizer' 'Escape' ($gone -and (Get-Front).Current.NativeWindowHandle -eq $script:mainHandle) "in front is '$((Get-Front).Current.Name)', the focus is on '$((Get-Focus).Name)'"
  } catch { Record 'keys, equalizer' 'leg' $false "stopped: $($_.Exception.Message)" }
  try {
    Focus-Window $script:main
    Pick-Source '^(Windows ?)?Terminal'
    Start-Sleep -Seconds 4
    Tab-To 'Calibrate All Speakers'
    Tap 'Enter'
    Start-Sleep -Milliseconds 800
    Shot 'keys-calibrate'
    Step-Around 'calibrate' $script:main 20
    Tap 'Escape'
    Record 'keys, calibrate' 'Escape' (-not (Find-El 'Close the calibration results' 'Button' 1)) "the sheet is gone, the focus is on '$((Get-Focus).Name)'"
  } catch { Record 'keys, calibrate' 'leg' $false "stopped: $($_.Exception.Message)" }
  try {
    Focus-Window $script:main
    Tab-To 'Presets'
    $open = [bool] (Find-El "Save as Preset$([char] 0x2026)" 'Button' 0.5)
    if (-not $open) { Tap 'Enter'; Start-Sleep -Milliseconds 500 }
    Tab-To "Save as Preset$([char] 0x2026)"
    Tap 'Enter'
    Record 'keys, presets' 'Save as Preset by Enter' ([bool] (Find-El 'Preset name' 'Edit' 3)) "the name field comes up; the focus is on '$((Get-Focus).Name)'"
    [Hand]::Type('By keys')
    Shot 'keys-preset-name'
    Tap 'Enter'
    Record 'keys, presets' 'Enter saves' (Wait-Until { @((Get-Saved).speaker_presets).name -contains 'By keys' }) "saved: $(@((Get-Saved).speaker_presets).name -join ', '); the focus is on '$((Get-Focus).Name)'"
    Tab-To 'Options for By keys'
    Tap 'Enter'
    Tap 'Down' 1
    Shot 'keys-preset-menu'
    Tap 'Escape'
    Record 'keys, presets' 'Escape in the menu' ((Get-Focus).Name -eq 'Options for By keys') "the focus is on '$((Get-Focus).Name)'"
  } catch { Record 'keys, presets' 'leg' $false "stopped: $($_.Exception.Message)"; Shot 'stopped-presets' }
  Close-App 'keyboard'
}

$leg.themes = {
  Open-App
  Both-On
  foreach ($theme in 'Dark', 'Light') {
    Focus-Window $script:main
    Click-On 'Options' 'Button' $script:main
    Click-On "Settings$([char] 0x2026)"
    if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Settings') } 8)) { throw 'no Settings window' }
    Start-Sleep -Milliseconds 700
    if ($theme -eq 'Dark') { Save-Tree 'settings' }
    Click-On $theme '' $script:w
    Record 'themes' $theme (Wait-Until { (Get-Saved).appearance -eq $theme.ToLower() }) "the settings file says $((Get-Saved).appearance)"
    [Hand]::Move([int] ($script:w.Current.BoundingRectangle.X + 200), [int] ($script:w.Current.BoundingRectangle.Y + 12), 4, 10)
    Start-Sleep -Seconds 1
    Shot "settings-$theme" $script:w
    Tap 'Escape'
    [void] (Wait-Until { -not (Find-Window 'Settings') } 4)
    Focus-Window $script:main
    Shot "main-$theme" $script:main
    Click-On 'Equalizer' 'Button' $script:main
    if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Equalizer') } 8)) { throw 'no Equalizer window' }
    Start-Sleep -Milliseconds 700
    Shot "equalizer-$theme" $script:w
    Tap 'Escape'
    [void] (Wait-Until { -not (Find-Window 'Equalizer') } 4)
  }
  Close-App 'themes'
}

# What is set before a quit is there after the next start: Master, the zone the
# keyboard leg made and both rows by the keys, a preset with a name, the theme.
# The streaming is off while they are set, because the test receiver answers
# -20 dB whatever it is told; then once more, quitting while it plays.
$leg.restart = {
  Open-App
  Both-On
  Set-Speaker '^Streaming$' $false
  $moves = @('Master volume', 'PageDown', -7), @('Upstairs volume', 'PageDown', -7), @((Find-Like $ownVolume 'Slider').Current.Name, 'PageDown', -7), @("$net volume", 'PageUp', 13)
  foreach ($move in $moves) {
    $name, $page, $by = $move
    $e = Find-El $name 'Slider' 3 $script:main
    if (-not $e) { Record 'restart' "$name by the keys" $false 'no such slider'; continue }
    $at = Get-Num $e
    Tab-To $name
    Tap $page
    Tap 'Right' 3
    Start-Sleep -Milliseconds 600
    $now = Get-Num (Find-El $name 'Slider' 3 $script:main)
    Record 'restart' "$name by the keys" ([math]::Abs($now - $at - $by) -le 0.6) "Tab to it, $page, Right x3: $at to $now; Windows $(Get-Windows)"
  }
  $save = "Save as Preset$([char] 0x2026)"
  if (-not (Find-El $save 'Button' 0.5)) { Tab-To 'Presets'; Tap 'Enter'; Start-Sleep -Milliseconds 500 }
  Tab-To $save
  Tap 'Enter'
  [void] (Find-El 'Preset name' 'Edit' 3)
  [Hand]::Type('Sunday')
  Tap 'Enter'
  Record 'restart' 'a preset with a name' (Wait-Until { @((Get-Saved).speaker_presets).name -contains 'Sunday' }) "saved: $(@((Get-Saved).speaker_presets).name -join ', '); Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))'"
  Click-On 'Options' 'Button' $script:main
  Click-On "Settings$([char] 0x2026)"
  if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Settings') } 8)) { throw 'no Settings window' }
  Start-Sleep -Milliseconds 700
  Click-On 'Dark' '' $script:w
  Record 'restart' 'the dark theme' (Wait-Until { (Get-Saved).appearance -eq 'dark' }) "the settings file says $((Get-Saved).appearance)"
  Tap 'Escape'
  [void] (Wait-Until { -not (Find-Window 'Settings') } 4)

  $shown = {
    $sliders = foreach ($e in $script:main.FindAll($Scope::Descendants, (New-Object System.Windows.Automation.PropertyCondition($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Slider)))) { "$($e.Current.Name) $(Get-Value $e)" }
    $switches = foreach ($e in Get-Toggles) { if ($e.Current.Name -ne 'Streaming') { "$($e.Current.Name) $(if (Test-On $e) { 'on' } else { 'off' })" } }
    $buttons = foreach ($name in 'Audio Source', 'Presets', 'Equalizer') { "$name '$(Get-Value (Find-El $name 'Button' 3 $script:main))'" }
    $picture = (Get-Pixels $script:main).Bitmap
    $light = 1..81 | ForEach-Object { $picture.GetPixel([int] ($picture.Width * (1 + $_ % 9) / 10), [int] ($picture.Height * [math]::Ceiling($_ / 9) / 10)).GetBrightness() } | Measure-Object -Average
    (@($sliders) + @($switches) + $buttons + "the window is $(if ($light.Average -lt 0.5) { 'dark' } else { 'light' })") -join '; '
  }
  $kept = {
    $s = Get-Saved
    $rows = foreach ($set in $s.outputs, $s.airplay) { foreach ($p in $set.PSObject.Properties) { "$($p.Name) on $($p.Value.enabled) volume $([math]::Round($p.Value.volume, 1)) delay $($p.Value.delay_ms)" } }
    $zones = foreach ($z in $s.speaker_zones) { "$($z.name) $([math]::Round($z.volume, 1)) with $(@($z.members).Count) speakers" }
    "Master $([math]::Round($s.master_volume, 1)); $($rows -join '; '); zones: $($zones -join ', '); presets: $(@($s.speaker_presets).name -join ', '); $($s.appearance); source $($s.source.name); equalizer $($s.equalizer.enabled) $($s.equalizer.gains_db -join ' ')"
  }
  foreach ($quit in 'quit', 'quit while it plays') {
    if ($quit -ne 'quit') { Set-Speaker '^Streaming$' $true; Start-Sleep -Seconds 6 }
    Start-Sleep -Seconds 2
    $was = & $shown
    $file = & $kept
    $level = Get-Windows
    Shot "before-$($quit -replace ' ', '-')"
    Close-App 'restart'
    $closed = Get-Windows
    Open-App
    [void] (Wait-Until { Get-Toggles | Where-Object { $_.Current.Name -match $net } } 30)
    Start-Sleep -Seconds 6
    $now = & $shown
    $read = & $kept
    Record 'restart' "$quit, start: the window" ($now -eq $was) "before: $was | after: $now"
    Record 'restart' "$quit, start: the settings file" ($read -eq $file) "before: $file | after: $read"
    Record 'restart' "$quit, start: Windows' volume" ([math]::Abs($closed - $level) -le 1 -and [math]::Abs((Get-Windows) - $level) -le 1) "$level before, $closed while it is closed, $(Get-Windows) after"
    Shot "after-$($quit -replace ' ', '-')"
    Save-Tree "after-$($quit -replace ' ', '-')"
  }
  Close-App 'restart-end'
}

# The windows behind another one, by the keys, and what Reset leaves behind.
$leg.windows = {
  Open-App -Fresh
  $dots = [char] 0x2026
  Tab-To 'Options'
  Tap 'Enter'
  Start-Sleep -Milliseconds 300
  Tap 'Down' 4
  Tap 'Enter'
  if (-not (Wait-Until { $null -ne (Find-Window 'Settings') } 8)) { throw 'no Settings window' }
  Start-Sleep -Milliseconds 700
  Tab-To "Check Setup$dots"
  Tap 'Enter'
  $script:w = $null
  if (Wait-Until { $null -ne ($script:w = Find-Window 'Setup') } 8) {
    Start-Sleep -Seconds 2
    Record 'keys, setup' 'opened' ((Get-Front).Current.Name -eq 'Setup') "in front is '$((Get-Front).Current.Name)', the focus is on '$((Get-Focus).Name)'"
    Shot 'keys-setup' $script:w
    Step-Around 'setup' $script:w
    Tap 'Escape'
    $gone = Wait-Until { -not (Find-Window 'Setup') } 4
    Start-Sleep -Milliseconds 500
    Record 'keys, setup' 'Escape' $gone "in front is '$((Get-Front).Current.Name)', the focus is on '$((Get-Focus).Name)'"
  } else { Record 'keys, setup' 'opened' $false "no 'Setup' window" }
  for ($i = 0; $i -lt 2 -and (Find-Window 'Settings'); $i++) { Focus-Window (Find-Window 'Settings'); Tap 'Escape' }
  Focus-Window $script:main

  Tab-To "Add by Address$dots"
  Tap 'Enter'
  Start-Sleep -Seconds 1
  Save-Tree 'add-by-address'
  Shot 'keys-add-by-address'
  Record 'keys, address' 'opened' ((Get-Focus).ControlType.ProgrammaticName -eq 'ControlType.Edit') "the focus is on '$((Get-Focus).Name)'"
  Step-Around 'address' (Get-Front) 20
  [Hand]::Type('not an address')
  Tap 'Enter'
  Start-Sleep -Seconds 1
  Shot 'keys-address-refused'
  Note "a wrong address: '$(Has-Text 'IP address or host name')'"
  Tap 'Escape'
  Start-Sleep -Milliseconds 600
  Record 'keys, address' 'Escape' ((Get-Front).Current.NativeWindowHandle -eq $script:mainHandle) "in front is '$((Get-Front).Current.Name)', the focus is on '$((Get-Focus).Name)'"
  Shot 'keys-address-closed'

  $bands = { @(foreach ($name in 'Preamp', '32 Hz', '64 Hz', '4 kHz', '16 kHz') { Get-Num (Find-El $name 'Slider' 3 $script:w) }) -join ' ' }
  $open = {
    Focus-Window $script:main
    Tab-To 'Equalizer'
    Tap 'Enter'
    if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Equalizer') } 8)) { throw 'no Equalizer window' }
    Start-Sleep -Milliseconds 700
  }
  & $open
  Tab-To '64 Hz'
  Tap 'Up' 6
  $moved = & $bands
  Tab-To 'Reset'
  Tap 'Enter'
  Start-Sleep -Milliseconds 400
  $reset = & $bands
  Tap 'Escape'
  [void] (Wait-Until { -not (Find-Window 'Equalizer') } 4)
  & $open
  Record 'keys, equalizer' 'Reset, closed and opened' ($moved -eq '0 0 3 0 0' -and $reset -eq '0 0 0 0 0' -and (& $bands) -eq '0 0 0 0 0') "moved $moved, reset $reset, opened again $(& $bands)"
  Shot 'keys-equalizer-reset' $script:w
  Tap 'Escape'
  Close-App 'windows'
}

# The fake receiver, turned on and off as a person does with a speaker's own switch.
function Start-Receiver {
  $script:receivers++
  $ip = (docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' stranger-rx).Trim()
  $script:receiver = Start-Process docker -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $fixture "rx-$script:receivers.pcm") -RedirectStandardError "$Work/receiver-$script:receivers.txt" `
    -ArgumentList 'exec', 'stranger-rx', "C:\rx\$(Split-Path -Leaf $Rx)", $ip, "`"$net`""
  Start-Sleep -Seconds 3
}
function Stop-Receiver {
  docker exec stranger-rx taskkill /F /IM (Split-Path -Leaf $Rx) 2>&1 | Out-Host
  $off = Wait-Until { $script:receiver.HasExited } 10
  if (-not $off) { docker restart -t 1 stranger-rx | Out-Host }
  Note "the receiver is off: $(Wait-Until { $script:receiver.HasExited } 10) (its own container $(if ($off) { 'kept' } else { 'restarted' }))"
}

# The icon beside the clock, clicked (or found with Win+B and the arrows, and
# Enter), and the panel it opens.
function Open-Panel([switch] $Keys) {
  Get-ChildItem 'HKCU:\Control Panel\NotifyIconSettings' -ErrorAction SilentlyContinue |
    Where-Object { (Get-ItemProperty $_.PSPath).ExecutablePath -like '*audiosync.exe' } |
    ForEach-Object { Set-ItemProperty $_.PSPath -Name IsPromoted -Value 1 -Type DWord }
  Start-Sleep -Seconds 1
  if ($Keys) {
    Tap 'b' -Held 'Windows'
    $way = for ($i = 0; $i -lt 15; $i++) { $at = (Get-Focus).Name; $at; if ($at -like '*AudioSync*') { break }; Tap 'Right' }
    Note "Win+B, then the arrows: $(@($way) -join ' > ')"
    Tap 'Enter'
  } else {
    $button = New-Object System.Windows.Automation.PropertyCondition($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
    $icon = $null
    foreach ($pass in 1, 2) {
      $chevron = $null
      foreach ($top in $A::RootElement.FindAll($Scope::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
        if ($top.Current.ClassName -notmatch 'Shell_TrayWnd|NotifyIconOverflowWindow|TopLevelWindowForOverflowXamlIsland') { continue }
        foreach ($b in $top.FindAll($Scope::Descendants, $button)) {
          if ($b.Current.Name -like '*AudioSync*' -and $b.Current.ClassName -notlike '*TaskListButton*' -and $b.Current.AutomationId -notlike 'Appid:*' -and $b.Current.BoundingRectangle.Width -ge 1) { $icon = $b }
          elseif ($b.Current.Name -match 'hidden icons|Notification Chevron') { $chevron = $b }
        }
      }
      if ($icon -or -not $chevron) { break }
      $r = $chevron.Current.BoundingRectangle
      Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
    }
    if (-not $icon) { throw 'no AudioSync icon beside the clock' }
    $r = $icon.Current.BoundingRectangle
    Note "the icon '$($icon.Current.Name)' at $r"
    Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
  }
  $script:panel = $null
  if (-not (Wait-Until { $null -ne ($script:panel = Find-Window 'AudioSync tray panel') } 8)) { Shot-Screen 'no-panel'; throw 'no tray panel' }
  Start-Sleep -Milliseconds 900
}
function Test-Panel { $null -ne (Find-Window 'AudioSync tray panel') }
function Shot-Screen([string] $Name) {
  $script:shots++
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $shot = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  [System.Drawing.Graphics]::FromImage($shot).CopyFromScreen(0, 0, 0, 0, $shot.Size)
  $shot.Save((Join-Path $Work ('{0:00}-{1}.png' -f $script:shots, $Name)), [System.Drawing.Imaging.ImageFormat]::Png)
}
function Set-Screen([int] $Width, [int] $Height) {
  try { Set-DisplayResolution -Width $Width -Height $Height -Force } catch { Note "screen: $($_.Exception.Message)" }
  Start-Sleep -Seconds 3
  Note "the screen is $([System.Windows.Forms.Screen]::PrimaryScreen.Bounds)"
}

# Tab (or Shift+Tab) through $Window until the focus is back at the first stop.
# A stop is right when its control lies inside the window and wears the focus
# ring's colour, which goes again with the focus.
function Walk([string] $Name, $Window, [switch] $Back, [int] $Most = 110) {
  $rgb = if ((Get-Saved).appearance -eq 'dark') { 0x63DAC2 } else { 0x147167 }
  $stops = New-Object System.Collections.Generic.List[object]
  $cuts = New-Object System.Collections.Generic.List[object]
  $round = $false
  $frame = $Window.Current.BoundingRectangle
  [Hand]::Move([int] ($frame.Right - 3), [int] ($frame.Y + 3), 4, 10)
  $ringAt = { param($picture, $r) [Hand]::Count($picture.Bytes, $picture.Stride, [int] ($r.X - $picture.X - 5), [int] ($r.Y - $picture.Y - 5), [int] ($r.Width + 10), [int] ($r.Height + 10), $rgb) }
  for ($i = 1; $i -le $Most; $i++) {
    Tap 'Tab' -Held $(if ($Back) { 'Shift' } else { '' })
    Start-Sleep -Milliseconds 150
    $e = $A::FocusedElement
    if (-not $e -or $e.Current.ProcessId -ne $script:app.Id) { $stops.Add([pscustomobject] @{ Id = "lost$i"; Name = "(the focus left the app, to '$($e.Current.Name)')"; Type = ''; Place = ''; In = $false; Ring = 0; Drop = $null; Element = $null }); break }
    $f = $e.Current
    $id = $e.GetRuntimeId() -join '.'
    $now = Get-Pixels $Window
    $r = $f.BoundingRectangle
    if ($stops.Count) {
      $last = $stops[$stops.Count - 1]
      try {
        $old = $last.Element.Current.BoundingRectangle
        if ($old.Y -ge $frame.Y -and $old.Bottom -le $frame.Bottom -and -not $old.IsEmpty) { $last.Drop = $last.Ring - (& $ringAt $now $old) }
      } catch { }
    }
    if ($stops.Count -and $id -eq $stops[0].Id) { $round = $true; break }
    $in = $r.Width -ge 1 -and $r.X -ge $frame.X - 1 -and $r.Y -ge $frame.Y - 1 -and $r.Right -le $frame.Right + 1 -and $r.Bottom -le $frame.Bottom + 1
    $stops.Add([pscustomobject] @{ Id = $id; Name = $f.Name; Type = ($f.ControlType.ProgrammaticName -replace '^ControlType\.'); Place = "$r"; In = $in; Ring = (& $ringAt $now $r); Drop = $null; Element = $e })
    $cuts.Add([pscustomobject] @{ Shot = $now.Bitmap; X = [int] ($r.X - $now.X - 12); Y = [int] ($r.Y - $now.Y - 12); W = [int] [math]::Min(330, $r.Width + 24); H = [int] [math]::Min(70, $r.Height + 24); Text = "$i $($f.Name)" })
  }
  $stops | ForEach-Object { "$($_.Type) '$($_.Name)' $($_.Place) in view $($_.In), ring $($_.Ring) px, $(if ($null -eq $_.Drop) { 'not compared' } else { "$($_.Drop) gone with the focus" })" } | Set-Content -Encoding utf8 "$Work/stops-$Name.txt"
  Save-Cuts $Name $cuts
  $far = @($stops | Where-Object { -not $_.In })
  $bare = @($stops | Where-Object { $_.Ring -lt 20 -or ($null -ne $_.Drop -and $_.Drop -ge 0 -and $_.Drop -lt 20) })
  Record "Tab, $Name" 'around' $round "$($stops.Count) stops, $(if ($round) { 'back at the first' } else { 'not back at the first' })"
  Record "Tab, $Name" 'each stop in view' ($far.Count -eq 0) $(if ($far) { "not in the window: $(($far | ForEach-Object { "'$($_.Name)' $($_.Place)" }) -join '; ')" } else { 'all of them' })
  Record "Tab, $Name" 'each stop has the ring' ($bare.Count -eq 0) $(if ($bare) { "no ring seen at: $(($bare | ForEach-Object { "'$($_.Name)' ($($_.Ring) px, drop $($_.Drop))" }) -join '; ')" } else { 'all of them' })
  , $stops
}
function Get-Notices { @(foreach ($w in Get-AppWindows) { foreach ($e in $w.FindAll($Scope::Descendants, (New-Object System.Windows.Automation.PropertyCondition($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)))) { if ($e.Current.Name -like 'Dismiss: *') { $e.Current.Name -replace '^Dismiss: ' } } }) | Select-Object -Unique }
function Get-PanelNotices { @(foreach ($e in $script:panel.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) { if ($e.Current.Name -like 'Dismiss: *') { $e.Current.Name -replace '^Dismiss: ' } }) }

# A notice comes while he writes in another app; he answers it in the tray
# panel with the keys. The screen is low, so the panel's middle scrolls.
$leg.notice = {
  Open-App -Fresh
  foreach ($match in $net, $own) { Set-Speaker $match $true }
  # A speaker switched on starts the streaming; the notice has to come later, over the other app.
  Set-Speaker '^Streaming$' $false
  if (-not (Wait-Until { -not @(Get-Notices).Count } 10)) { Note "still there with the streaming off: $((Get-Notices) -join ', ')" }
  $pad = Start-Process notepad -PassThru
  $script:padWindow = $null
  [void] (Wait-Until { $null -ne ($script:padWindow = $A::RootElement.FindAll($Scope::Children, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -match 'Notepad' } | Select-Object -First 1) } 15)
  if (-not $script:padWindow) { throw 'Notepad did not open' }
  $padHandle = [IntPtr] $script:padWindow.Current.NativeWindowHandle
  $frame = $script:padWindow.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern)
  $frame.Move(1100, 200)
  $frame.Resize(700, 500)
  Focus-Window $script:main
  Click-On 'Streaming' 'Button' $script:main
  Click-At 1400 450
  $front = @()
  $typed = ''
  $before = @(Get-Notices).Count
  $until = (Get-Date).AddSeconds(25)
  $came = $null
  while ((Get-Date) -lt $until) {
    [Hand]::Type('still here ')
    $typed += 'still here '
    if ([Keys]::GetForegroundWindow() -ne $padHandle) { $front += (Get-Focus).Name }
    if (-not $came -and @(Get-Notices).Count -gt $before) { $came = Get-Date; Shot-Screen 'notice-while-writing'; $until = $came.AddSeconds(4) }
  }
  Tap 'a' -Held 'Control'
  Tap 'c' -Held 'Control'
  $text = "$(Get-Clipboard -Raw)"
  Record 'notice' 'comes while he writes elsewhere' ([bool] $came -and -not $front -and $text -eq $typed) "notice: $((Get-Notices) -join ', '); Notepad stayed in front: $(-not $front); $($typed.Length) characters typed, $($text.Length) arrived, the same: $($text -eq $typed)"

  Set-Screen 800 600
  Open-Panel
  Record 'notice' 'the panel opens by a click' ([Keys]::GetForegroundWindow() -eq [IntPtr] $script:panel.Current.NativeWindowHandle) "at $($script:panel.Current.BoundingRectangle), the focus is on '$((Get-Focus).Name)', notices: $((Get-PanelNotices) -join ', ')"
  Shot 'panel-one-notice' $script:panel
  Save-Tree 'panel-one-notice'
  $stops = Walk 'panel-notice-light' $script:panel
  foreach ($name in 'Fix It', 'Dismiss: double audio') {
    $s = $stops | Where-Object Name -EQ $name | Select-Object -First 1
    Record 'notice' "Tab reaches '$name'" ($s -and $s.In -and $s.Ring -ge 20) $(if ($s) { "at $($s.Place), ring $($s.Ring) px" } else { 'never' })
  }
  Tab-To 'Dismiss: double audio'
  Shot 'panel-focus-on-dismiss' $script:panel
  Tap 'Space'
  Start-Sleep -Milliseconds 800
  Record 'notice' 'Space on its X' ((Test-Panel) -and -not @(Get-Notices).Count) "the panel is open: $(Test-Panel), notices left: $((Get-Notices) -join ', '); the focus is on '$((Get-Focus).Name)'"
  if (Test-Panel) { Shot 'panel-dismissed' $script:panel }
  Tap 'Escape'
  Record 'notice' 'Escape' (Wait-Until { -not (Test-Panel) } 4) "the panel is closed; in front is '$($A::FromHandle([Keys]::GetForegroundWindow()).Current.Name)'"

  # A speaker goes away while he has the panel open and the focus on Master.
  if ($Rx) {
    try { Open-Panel -Keys; Record 'notice' 'the panel opens by Win+B and the arrows' $true "the focus is on '$((Get-Focus).Name)'" }
    catch { Record 'notice' 'the panel opens by Win+B and the arrows' $false $_.Exception.Message; Tap 'Escape'; Open-Panel }
    Tab-To 'Master volume'
    Stop-Receiver
    $came = Wait-Until { @(Get-Notices).Count -gt 0 } 90
    Start-Sleep -Seconds 1
    Record 'notice' 'comes while the panel is open' ($came -and (Test-Panel) -and (Get-Focus).Name -eq 'Master volume') "notice: $((Get-Notices) -join ', '); the panel is open: $(Test-Panel), the focus is on '$((Get-Focus).Name)'"
    if (Test-Panel) { Shot 'panel-speaker-gone' $script:panel; Save-Tree 'panel-speaker-gone' }
    Tap 'Escape'
    [void] (Wait-Until { -not (Test-Panel) } 4)
    $kept = @(Get-Notices)
    Open-Panel
    Record 'notice' 'Escape keeps the notice' ($kept.Count -gt 0 -and @(Get-PanelNotices).Count -gt 0) "after Escape: $($kept -join ', '); in the panel opened again: $((Get-PanelNotices) -join ', ')"
    $name = "Dismiss: $(@(Get-PanelNotices)[0])"
    Tab-To $name
    Shot 'panel-focus-on-dismiss-again' $script:panel
    Tap 'Enter'
    Start-Sleep -Milliseconds 800
    Record 'notice' 'Enter on its X' ((Test-Panel) -and @(Get-Notices) -notcontains ($name -replace '^Dismiss: ')) "pressed '$name'; notices left: $((Get-Notices) -join ', '); the focus is on '$((Get-Focus).Name)'"
    Tap 'Escape'
    Start-Receiver
  }
  Close-App 'notice'

  # Two at once: a settings file that was cut off and the sound heard twice.
  '{"version":3,"appearance":"dark","outp' | Set-Content -Encoding ascii $settings
  Open-App
  Click-On 'Options' 'Button' $script:main
  Click-On "Settings$([char] 0x2026)"
  if (Wait-Until { $null -ne ($script:w = Find-Window 'Settings') } 8) { Start-Sleep -Milliseconds 700; Click-On 'Dark' '' $script:w; Tap 'Escape' }
  Both-On
  [void] (Wait-Until { @(Get-Notices).Count -ge 2 } 30)
  Open-Panel
  Note "notices: $((Get-Notices) -join ', '); in the panel: $((Get-PanelNotices) -join ', ')"
  Shot 'panel-several-dark' $script:panel
  Save-Tree 'panel-several-dark'
  [void] (Walk 'panel-several-dark' $script:panel)
  $more = Find-Like ' more notices?' 'Button'
  if ($more) {
    $name = $more.Current.Name
    Tab-To $name
    Tap 'Enter'
    Start-Sleep -Milliseconds 800
    $all = @(Get-PanelNotices)
    Record 'notice' "Enter on '$name'" ($all.Count -ge 2) "the panel lists $($all -join ', '); the focus is on '$((Get-Focus).Name)'"
    Shot 'panel-all-notices-dark' $script:panel
    $stops = Walk 'panel-all-notices-dark' $script:panel
    $missed = @(foreach ($n in $all) { if ($stops.Name -notcontains "Dismiss: $n") { $n } })
    Record 'notice' 'Tab reaches the X of each' ($missed.Count -eq 0) "missed: $($missed -join ', ')"
  } else { Record 'notice' 'more than one notice' (@(Get-PanelNotices).Count -ge 2) "no 'more notices' link; the panel lists $((Get-PanelNotices) -join ', ')" }
  Tab-To 'Dismiss All'
  Shot 'panel-focus-on-dismiss-all' $script:panel
  Tap 'Enter'
  Start-Sleep -Seconds 1
  Record 'notice' 'Enter on Dismiss All' ((Test-Panel) -and -not @(Get-Notices).Count) "notices left: $((Get-Notices) -join ', '); the panel is open: $(Test-Panel), the focus is on '$((Get-Focus).Name)'"
  if (Test-Panel) { Shot 'panel-all-dismissed-dark' $script:panel }
  Tap 'Escape'
  Set-Screen 1920 1080
  Close-App 'notices-several'
  Stop-Process -Id $pad.Id -Force -ErrorAction SilentlyContinue
  Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force
}

# The preset in use, by its name under Presets, the row's check and the menu of the tray panel.
function Get-Levels {
  $sliders = foreach ($e in $script:main.FindAll($Scope::Descendants, (New-Object System.Windows.Automation.PropertyCondition($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Slider)))) { "$($e.Current.Name) $(Get-Value $e)" }
  $switches = foreach ($e in Get-Toggles) { if ($e.Current.Name -match "$own|$net") { "$($e.Current.Name) $(if (Test-On $e) { 'on' } else { 'off' })" } }
  "$((@($sliders) + @($switches)) -join '; '); Windows $(Get-Windows)"
}
function Get-InUse {
  if (-not (Find-El "Save as Preset$([char] 0x2026)" 'Button' 0.5 $script:main)) { Click-On 'Presets' 'Button' $script:main }
  @(foreach ($e in $script:main.FindAll($Scope::Descendants, (New-Object System.Windows.Automation.PropertyCondition($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)))) { if ("$(Get-Value $e)" -like 'In use*') { $e.Current.Name } })
}
function Restart-And-Look([string] $What, [string] $Want) {
  Start-Sleep -Seconds 2
  $was = Get-Levels
  Close-App "preset-$($What -replace ' ', '-')"
  Open-App
  [void] (Wait-Until { Get-Toggles | Where-Object { $_.Current.Name -match $net } } 30)
  Start-Sleep -Seconds 5
  $name = Get-Value (Find-El 'Presets' 'Button' 3 $script:main)
  Shot "$($What -replace ' ', '-')-started"
  $rows = @(Get-InUse)
  $now = Get-Levels
  Shot "$($What -replace ' ', '-')-list"
  Record 'preset' "$What, quit and start: the name" ($name -eq $(if ($Want) { $Want } else { 'Choose a Preset' })) "Presets reads '$name'"
  Record 'preset' "$What, quit and start: the check" (($rows -join ',') -eq $Want) "in use in the list: '$($rows -join ', ')'"
  Record 'preset' "$What, quit and start: the levels" ($now -eq $was) $(if ($now -eq $was) { $now } else { "before: $was | after: $now" })
}
function Get-PanelChecks {
  Click-On 'Presets' 'Button' $script:panel
  Start-Sleep -Milliseconds 500
  Shot-Screen 'panel-preset-menu'
  @(foreach ($e in Get-Toggles) { if (@((Get-Saved).speaker_presets).name -contains $e.Current.Name -and (Test-On $e)) { $e.Current.Name } }) | Select-Object -Unique
}
function Move-Row([string] $Pattern, [double] $To) {
  $slider = Find-Like $Pattern 'Slider'
  $r = $slider.Current.BoundingRectangle
  Drag (Get-KnobX $slider (Get-Num $slider) 18) ($r.Y + $r.Height / 2) (Get-KnobX $slider $To 18) ($r.Y + $r.Height / 2)
}
$leg.preset = {
  $save = "Save as Preset$([char] 0x2026)"
  Open-App -Fresh
  foreach ($match in $net, $own) { Set-Speaker $match $true }
  [void] (Get-InUse)
  foreach ($set in @('Evening mix', 60, 45), @('Party', 25, 70)) {
    $name, $mine, $theirs = $set
    Move-Row $ownVolume $mine
    Move-Row "^$net volume$" $theirs
    Click-On $save 'Button'
    [void] (Find-El 'Preset name' 'Edit' 3)
    [Hand]::Type($name)
    Tap 'Enter'
    if (-not (Wait-Until { @((Get-Saved).speaker_presets).name -contains $name })) { throw "the preset '$name' was not saved" }
  }
  $party = Get-Levels
  Click-On 'Evening mix' 'Button'
  Start-Sleep -Seconds 1
  $levels = Get-Levels
  Record 'preset' 'pick by a click' ((Get-Value (Find-El 'Presets' 'Button')) -eq 'Evening mix' -and (@(Get-InUse) -join ',') -eq 'Evening mix' -and $levels -ne $party) "Presets reads '$(Get-Value (Find-El 'Presets' 'Button'))', in use '$(@(Get-InUse) -join ', ')'; $levels"
  Shot 'preset-picked'
  Restart-And-Look 'picked' 'Evening mix'
  Open-Panel
  $checked = @(Get-PanelChecks)
  Record 'preset' 'the tray panel after the start' (($checked -join ',') -eq 'Evening mix') "checked in its menu: '$($checked -join ', ')'; Presets there reads '$(Get-Value (Find-El 'Presets' 'Button' 2 $script:panel))'"
  Tap 'Escape' 2
  Focus-Window $script:main

  [void] (Get-InUse)
  Click-On 'Options for Evening mix' 'Button'
  Click-On "Rename$([char] 0x2026)"
  [void] (Find-El 'Preset name' 'Edit' 3)
  [Hand]::Type('Late night')
  Tap 'Enter'
  Record 'preset' 'rename' (Wait-Until { (Get-Value (Find-El 'Presets' 'Button' 3 $script:main)) -eq 'Late night' }) "Presets reads '$(Get-Value (Find-El 'Presets' 'Button' 3 $script:main))'"
  Restart-And-Look 'renamed' 'Late night'

  $was = Get-Num (Find-Like $ownVolume 'Slider')
  Move-Row $ownVolume 80
  $to = Get-Num (Find-Like $ownVolume 'Slider')
  Record 'preset' 'move a speaker after the pick' ($to -ne $was) "$was to $to; Presets reads '$(Get-Value (Find-El 'Presets' 'Button' 3 $script:main))', in use '$(@(Get-InUse) -join ', ')'"
  Restart-And-Look 'moved' 'Late night'

  Click-On 'Options for Late night' 'Button'
  Click-On 'Delete'
  [void] (Wait-Until { @((Get-Saved).speaker_presets).name -notcontains 'Late night' })
  Start-Sleep -Milliseconds 600
  Record 'preset' 'delete' ((Get-Value (Find-El 'Presets' 'Button' 3 $script:main)) -eq 'Choose a Preset' -and -not @(Get-InUse).Count) "Presets reads '$(Get-Value (Find-El 'Presets' 'Button' 3 $script:main))', in use '$(@(Get-InUse) -join ', ')'"
  Restart-And-Look 'deleted' ''

  # The next one from the tray panel's menu, and out while it plays.
  Open-Panel
  [void] (Get-PanelChecks)
  $item = Get-Toggles | Where-Object { $_.Current.Name -eq 'Party' } | Select-Object -First 1
  if (-not $item) { throw "no 'Party' in the panel's menu" }
  $r = $item.Current.BoundingRectangle
  Click-At ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
  Tap 'Escape'
  Focus-Window $script:main
  Record 'preset' 'pick in the tray panel' ((Get-Value (Find-El 'Presets' 'Button' 3 $script:main)) -eq 'Party') "Presets in the main window reads '$(Get-Value (Find-El 'Presets' 'Button' 3 $script:main))'"
  Set-Speaker '^Streaming$' $true
  Start-Sleep -Seconds 6
  Close-App 'preset-while-it-plays'
  Open-App
  Start-Sleep -Seconds 5
  $name = Get-Value (Find-El 'Presets' 'Button' 3 $script:main)
  Record 'preset' 'quit while it plays, start' ($name -eq 'Party' -and (@(Get-InUse) -join ',') -eq 'Party') "Presets reads '$name', in use '$(@(Get-InUse) -join ', ')'"
  Close-App 'preset-end'
}

# A zone with more speakers than the window shows: four more sound cards beside
# the first and the receiver.
$leg.zone = {
  # Four more receivers, each a container with its own copy of the fake one: the
  # machine was lost twice right after four more Scream cards.
  $folder = Split-Path -Parent $Rx
  $more = @('Den', 'Garden', 'Kitchen', 'Study')
  for ($i = 1; $i -le 4; $i++) {
    $text = [System.Text.Encoding]::Latin1.GetString([System.IO.File]::ReadAllBytes($Rx))
    if (-not $text.Contains('02005E005399@') -or -not $text.Contains('stranger-rx')) { throw 'the fake receiver has no identity to change' }
    $text = $text.Replace('02005E005399@', "02005E00539$i@").Replace('stranger-rx', "stranger-r$i")
    [System.IO.File]::WriteAllBytes((Join-Path $folder "rx$i.exe"), [System.Text.Encoding]::Latin1.GetBytes($text))
    docker run -d --name "stranger-r$i" --isolation process -v "${folder}:C:\rx" -i 'mcr.microsoft.com/windows/nanoserver:ltsc2025' cmd | Out-Host
    $ip = (docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "stranger-r$i").Trim()
    $stand = Start-Process docker -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $fixture "rx-more-$i.pcm") -RedirectStandardError "$Work/receiver-more-$i.txt" `
      -ArgumentList 'exec', "stranger-r$i", "C:\rx\rx$i.exe", $ip, $more[$i - 1]
    Start-Sleep -Seconds 3
    Note "$($more[$i - 1]) at $ip, running: $(-not $stand.HasExited)"
  }
  Open-App -Fresh
  Start-Sleep -Seconds 15
  $all = @((Get-Toggles | Where-Object { $_.Current.Name -match $own } | Select-Object -First 1).Current.Name) + @(@($net) + $more | ForEach-Object { "$_, AirPlay" })
  Note "the speakers: $($all -join ', ')"
  foreach ($name in $all) { Tab-To $name; if (-not (Test-On (Find-El $name))) { Tap 'Space'; Start-Sleep -Milliseconds 500 } }
  Tab-To 'Options'
  Tap 'Enter'
  Start-Sleep -Milliseconds 300
  Tap 'Down' 1
  Tap 'Enter'
  Start-Sleep -Seconds 1
  [Hand]::Type('Upstairs')
  Tap 'Enter'
  Start-Sleep -Seconds 1
  $shut = Find-El 'Show speakers in Upstairs' 'Button' 1 $script:main
  if ($shut) { Click-On 'Show speakers in Upstairs' 'Button' $script:main }
  $members = @(@((Get-Saved).speaker_zones)[0].members).Count
  Record 'zone' 'made and open' ($members -eq $all.Count -and [bool] (Find-El 'Hide speakers in Upstairs' 'Button' 2)) "$members of $($all.Count) speakers in the zone Upstairs"
  $frame = $script:main.Current.BoundingRectangle
  Drag ($frame.X + $frame.Width / 2) ($frame.Bottom - 4) ($frame.X + $frame.Width / 2) ($frame.Y + 436)
  Start-Sleep -Seconds 1
  Note "the window was $frame, pulled up by its lower edge it is $($script:main.Current.BoundingRectangle)"
  $compare = {
    param($Name, $Forward, $Backward, $Wanted)
    $missed = @(foreach ($n in $Wanted) { if ($Forward.Name -notcontains $n) { "$n by Tab" }; if ($Backward.Name -notcontains $n) { "$n by Shift+Tab" } })
    Record 'zone' "$Name, every speaker" ($missed.Count -eq 0) $(if ($missed) { "skipped: $($missed -join '; ')" } else { "$($Wanted.Count) controls of $($all.Count) speakers, by Tab and by Shift+Tab" })
    $f = @($Forward.Id); $b = @($Backward.Id); [array]::Reverse($b)
    $at = [array]::IndexOf($b, $f[0])
    $turned = if ($at -ge 0) { @($b[$at..($b.Count - 1)]) + @(if ($at) { $b[0..($at - 1)] }) } else { $b }
    Record 'zone' "$Name, Shift+Tab goes the same way back" (($turned -join ' ') -eq ($f -join ' ')) "$($f.Count) stops by Tab, $($b.Count) by Shift+Tab"
  }
  foreach ($theme in 'light', 'dark') {
    if ($theme -eq 'dark') {
      Click-On 'Options' 'Button' $script:main
      Click-On "Settings$([char] 0x2026)"
      if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Settings') } 8)) { throw 'no Settings window' }
      Start-Sleep -Milliseconds 700
      Click-On 'Dark' '' $script:w
      [void] (Wait-Until { (Get-Saved).appearance -eq 'dark' })
      Tap 'Escape'
      [void] (Wait-Until { -not (Find-Window 'Settings') } 4)
    }
    Focus-Window $script:main
    $f = Walk "zone-main-$theme" $script:main
    $b = Walk "zone-main-$theme-back" $script:main -Back
    & $compare "main window, $theme" $f $b (@($all) + @($all | ForEach-Object { "$($_ -replace ', AirPlay$') volume" }) + @($all | ForEach-Object { "Options for $($_ -replace ', AirPlay$')" }))
    Tab-To $all[-1]
    Shot "zone-main-$theme-last-speaker" $script:main
  }
  Save-Tree 'zone-main'
  Set-Screen 800 600
  foreach ($theme in 'dark', 'light') {
    if ($theme -eq 'light') {
      Set-Screen 1920 1080
      Focus-Window $script:main
      Click-On 'Options' 'Button' $script:main
      Click-On "Settings$([char] 0x2026)"
      if (-not (Wait-Until { $null -ne ($script:w = Find-Window 'Settings') } 8)) { throw 'no Settings window' }
      Start-Sleep -Milliseconds 700
      Click-On 'Light' '' $script:w
      [void] (Wait-Until { (Get-Saved).appearance -eq 'light' })
      Tap 'Escape'
      Set-Screen 800 600
    }
    Open-Panel
    if (Find-El 'Show speakers in Upstairs' 'Button' 4 $script:panel) { Tab-To 'Show speakers in Upstairs'; Tap 'Enter'; Start-Sleep -Milliseconds 800 }
    Shot "zone-panel-$theme" $script:panel
    $f = Walk "zone-panel-$theme" $script:panel
    $b = Walk "zone-panel-$theme-back" $script:panel -Back
    # The panel may name a zone's speaker with its zone.
    $here = @(foreach ($n in $all) { $as = "$($n -replace ', AirPlay$'), in Upstairs"; if ($f.Name -contains $as) { $as } else { $n } })
    & $compare "tray panel, $theme" $f $b $here
    Tab-To $here[-1]
    Shot "zone-panel-$theme-last-speaker" $script:panel
    if ($theme -eq 'dark') { Save-Tree 'zone-panel' }
    Tap 'Escape'
  }
  Set-Screen 1920 1080
  Close-App 'zone'
}

# Five minutes of what one does with it, in no particular order.
$leg.ordinary = {
  Open-App
  Click-On 'Maximize' 'Button' $script:main
  Both-On
  Save-Tree 'ordinary-start'
  $done = [ordered] @{}
  $acts = [ordered] @{
    'a speaker by the pointer' = { Move-Row $ownVolume (Get-Random -Minimum 20 -Maximum 80) }
    'Master by the keys' = { Focus-Window $script:main; Tab-To 'Master volume' 110; Tap $(Get-Random 'PageDown', 'PageUp'); Tap 'Right' 2 }
    'the receiver off and on' = { Set-Speaker "^$net, AirPlay$" $false; Start-Sleep -Seconds 1; Set-Speaker "^$net, AirPlay$" $true }
    'the panel, a few Tabs, Escape' = { Open-Panel; Tap 'Tab' 6; Tap 'Escape'; if (-not (Wait-Until { -not (Test-Panel) } 4)) { throw 'the panel stayed open' } }
    'a preset' = { Focus-Window $script:main; if (-not @((Get-Saved).speaker_presets).Count) { [void] (Get-InUse); Click-On "Save as Preset$([char] 0x2026)" 'Button'; [void] (Find-El 'Preset name' 'Edit' 3); [Hand]::Type('Today'); Tap 'Enter'; Start-Sleep -Seconds 1 }; [void] (Get-InUse); Click-On 'Today' 'Button'; if ((Get-Value (Find-El 'Presets' 'Button' 3 $script:main)) -ne 'Today') { throw 'the picked preset is not named' } }
    'streaming off and on' = { Set-Speaker '^Streaming$' $false; Start-Sleep -Seconds 1; Set-Speaker '^Streaming$' $true; Start-Sleep -Seconds 4 }
    'mute and unmute' = { Focus-Window $script:main; Click-On 'Mute Master Volume' 'Button' $script:main; Click-On 'Unmute Master Volume' 'Button' $script:main }
    'the zone shut and opened' = { Focus-Window $script:main; Click-On 'Hide speakers in Upstairs' 'Button' $script:main; Click-On 'Show speakers in Upstairs' 'Button' $script:main }
    'the equalizer window' = { Focus-Window $script:main; Tab-To 'Equalizer' 110; Tap 'Enter'; if (-not (Wait-Until { $null -ne (Find-Window 'Equalizer') } 8)) { throw 'no Equalizer window' }; Tap 'Escape'; if (-not (Wait-Until { -not (Find-Window 'Equalizer') } 4)) { throw 'the Equalizer stayed open' } }
    'a notice away by the keys' = { if (@(Get-Notices).Count) { Open-Panel; $n = @(Get-PanelNotices); if ($n.Count) { Tab-To "Dismiss: $($n[0])"; Tap 'Space'; Start-Sleep -Milliseconds 500 }; Tap 'Escape' } }
  }
  $until = (Get-Date).AddMinutes(5)
  while ((Get-Date) -lt $until) {
    foreach ($act in $acts.Keys | Get-Random -Count $acts.Count) {
      if ((Get-Date) -ge $until) { break }
      if (-not $done.Contains($act)) { $done[$act] = @(0, @()) }
      $done[$act][0]++
      try { & $acts[$act] } catch { $done[$act][1] += $_.Exception.Message; Shot-Screen "ordinary-$($act -replace '[ ,]+', '-')"; Tap 'Escape' }
      if ($script:app.HasExited) { throw "the app ended during '$act'" }
    }
  }
  foreach ($act in $done.Keys) { Record 'ordinary' $act ($done[$act][1].Count -eq 0) "$($done[$act][0]) times$(if ($done[$act][1].Count) { '; ' + ($done[$act][1] -join '; ') })" }
  Focus-Window $script:main
  Shot 'ordinary-end' $script:main
  $level = Get-Levels
  Set-Speaker '^Streaming$' $false
  Start-Sleep -Seconds 1
  Note "at the end: $level"
  Close-App 'ordinary'
}

# Last, since it changes the machine: Enter on Fix It in the panel.
$leg.fixit = {
  Open-App -Fresh
  Click-On 'Maximize' 'Button' $script:main
  Both-On
  if (-not (Wait-Until { @(Get-Notices) -contains 'double audio' } 15)) { throw 'no notice about the sound heard twice' }
  Open-Panel
  Tab-To 'Fix It'
  Shot 'fix-it-focus' $script:panel
  Tap 'Enter'
  Start-Sleep -Seconds 2
  Shot-Screen 'fix-it-pressed'
  Save-Tree 'fix-it-pressed'
  Start-Sleep -Seconds 45
  Shot-Screen 'fix-it-later'
  Save-Tree 'fix-it-later'
  $said = @(Get-Content $log -ErrorAction SilentlyContinue | Select-String -Pattern 'CABLE|silent output|driver' | ForEach-Object Line)
  Record 'fixit' 'Enter on Fix It' ($said.Count -gt 0) "the log: $(@($said | Select-Object -Last 4) -join ' | ')"
  Close-App 'fixit'
}

# A drag's own time on the way: the button held 100 ms before it moves and 150 ms after.
function Pull([int] $X, [int] $Y, [int] $ByX, [int] $ByY) {
  [Hand]::Move($X, $Y, 4, 12)
  Start-Sleep -Milliseconds 100
  [Hand]::Button($true, $false)
  Start-Sleep -Milliseconds 100
  $was = [Hand]::Place($script:window)
  if ($ByX -or $ByY) { [Hand]::Move($X + $ByX, $Y + $ByY, 10, 25); Start-Sleep -Milliseconds 150 }
  [Hand]::Button($false, $false)
  # The window's new place, which the click after it aims at.
  for ($wait = 0; ($ByX -or $ByY) -and $wait -lt 100 -and "$([Hand]::Place($script:window))" -eq "$was"; $wait++) { Start-Sleep -Milliseconds 10 }
}
# One click on the gear, held 100 ms, and whether its menu came; it closes again.
function Test-Gear([int[]] $Off) {
  $at = [Hand]::Place($script:window)
  [Hand]::Move($at[0] + $Off[0], $at[1] + $Off[1], 3, 10)
  [Hand]::Button($true, $false)
  Start-Sleep -Milliseconds 100
  [Hand]::Button($false, $false)
  if (-not (Find-El 'Settings…' '' 0.8)) { return $false }
  Tap 'Escape'
  [void] (Wait-Until { -not (Find-El 'Settings…' '' 0) } 2)
  $true
}
# The clicks the gear takes right after a resize by the lower edge, a move by
# the top row, and a press on the top row that moves nothing.
$leg.clicks = {
  [Hand]::DragWholeWindows()
  Open-App -Fresh
  $script:window = [IntPtr] $script:mainHandle
  $first = [Hand]::Place($script:window)
  $gear = (Find-El 'Options' 'Button').Current.BoundingRectangle
  $off = [int] ($gear.X + $gear.Width / 2 - $first[0]), [int] ($gear.Y + $gear.Height / 2 - $first[1])
  foreach ($inset in 4, 2, 1, 6, 9, 12) {
    Pull ($first[0] + 500) ($first[1] + $first[3] - $inset) 0 -60
    Start-Sleep -Milliseconds 300
    $smaller = [Hand]::Place($script:window)[3] -lt $first[3] - 20
    [Hand]::PutBack($script:window, $first)
    Start-Sleep -Milliseconds 300
    if ($smaller) { break }
  }
  Note "window $first, gear $off, edge $inset px in"
  if (-not $smaller) { throw 'no edge that resizes the window' }
  Shot 'clicks-before'
  foreach ($do in 'resize', 'move', 'press on the top row without moving') {
    $times = if ($do -like 'press*') { 20 } else { 100 }
    $plain = $real = $counted = $lost = 0
    for ($i = 1; $i -le $times; $i++) {
      $plain += [int] (Test-Gear $off)
      $was = [Hand]::Place($script:window)
      switch ($do) {
        'resize' { Pull ($was[0] + 500) ($was[1] + $was[3] - $inset) 0 -60 }
        'move' { Pull ($was[0] + 500) ($was[1] + 24) 40 20 }
        default { Pull ($was[0] + 500) ($was[1] + 24) 0 0 }
      }
      $now = [Hand]::Place($script:window)
      $moved = $now[0] -ne $was[0] -and $now[1] -ne $was[1]
      $sized = $now[3] -ne $was[3]
      $real += [int] $(switch ($do) { 'resize' { $sized -and -not $moved } 'move' { $moved -and -not $sized } default { -not $moved -and -not $sized } })
      $took = 0
      for ($try = 1; $try -le 3 -and -not $took; $try++) { if (Test-Gear $off) { $took = $try } else { $lost++; if ($lost -eq 1) { Shot "clicks-lost-$($do.Split(' ')[0])" } } }
      $counted += [int] ($took -eq 1)
      if ($i -eq 1) { Shot "clicks-after-$($do.Split(' ')[0])" }
      [Hand]::PutBack($script:window, $first)
      Start-Sleep -Milliseconds 200
    }
    $what = switch ($do) { 'resize' { 'really changed its size' } 'move' { 'really moved' } default { 'stayed where it was' } }
    Record 'clicks' $do ($counted -eq $times -and $real -eq $times) "the first click counted $counted of $times; $lost clicks lost; the window $what $real of $times; control, a click before it: $plain of $times"
  }
  Close-App 'clicks'
}

$os = Get-CimInstance Win32_OperatingSystem
Note "os: $($os.Caption) build $($os.BuildNumber); $Exe"
try { Set-DisplayResolution -Width 1920 -Height 1080 -Force } catch { Note "the screen stays as it is: $($_.Exception.Message)" }
Start-Sleep -Seconds 2
Note "screen: $([System.Windows.Forms.Screen]::PrimaryScreen.Bounds)"
foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service -Name $name -StartupType Automatic; Start-Service -Name $name }
Set-NetFirewallProfile -All -Enabled False

# The card and the receiver's container as in the system volume proof.
$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-driver')).FullName
if (-not $Warm) {
$zip = Join-Path $fixture 'Scream4.0.zip'
Invoke-WebRequest -TimeoutSec 60 -MaximumRetryCount 4 -RetryIntervalSec 5 -Uri 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' -OutFile $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash
if ($hash -ne 'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520') { throw "Scream4.0.zip hash $hash" }
Expand-Archive -Force $zip (Join-Path $fixture 'scream')
$driver = Join-Path $fixture 'scream/Install/driver/x64'
$options = 'HKLM:\SYSTEM\CurrentControlSet\Services\Scream\Options'
New-Item -Force -Path $options | Out-Null
Set-ItemProperty -Path $options -Name UnicastIPv4 -Value '127.0.0.1'
Set-ItemProperty -Path $options -Name UnicastPort -Value 4010 -Type DWord
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=AudioSync CI test driver' -CertStoreLocation Cert:\LocalMachine\My
$cer = Join-Path $fixture 'ci-driver.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
foreach ($store in 'Root', 'TrustedPublisher') { Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null }
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
& $signtool.FullName sign /fd SHA256 /sm /s My /sha1 $cert.Thumbprint (Join-Path $driver 'scream.cat')
if ($LASTEXITCODE -ne 0) { throw "signtool could not sign the Scream catalog (exit $LASTEXITCODE)" }
$inf = (Resolve-Path (Join-Path $driver 'Scream.inf')).Path
pnputil /add-driver $inf /install
if ($Rx) {
  $image = 'mcr.microsoft.com/windows/nanoserver:ltsc2025'
  Start-Service docker -ErrorAction SilentlyContinue
  for ($try = 1; $try -le 4; $try++) { docker pull -q $image; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Seconds 10 }
  docker run -d --name stranger-rx --isolation process -v "$(Split-Path -Parent $Rx):C:\rx" -i $image cmd
  if ($LASTEXITCODE -ne 0) { throw "the receiver's container did not start (docker exit $LASTEXITCODE)" }
  $ip = (docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' stranger-rx).Trim()
  # What it plays goes to a file outside the uploaded folder.
  Start-Receiver
  Note "receiver in a container at $ip, running: $(-not $script:receiver.HasExited)"
}

# After the container, whose network adapter took the card's output away again.
Note "Scream: $([NamedDevnode]::Create('AUDIOSYNCCI\SCREAM\0001', $inf))"
if (-not (Wait-Until { [Endpoints]::ActiveCount() -eq 1 } 60)) { throw "$([Endpoints]::ActiveCount()) active outputs, one wanted" }
Start-Sleep -Seconds 10
if ([Endpoints]::ActiveCount() -ne 1) { throw "the card's output went away: $([Endpoints]::ActiveCount()) active outputs" }
} else {
  $inf = (Resolve-Path (Join-Path $fixture 'scream/Install/driver/x64/Scream.inf')).Path
  docker restart -t 1 stranger-rx | Out-Host
  Start-Receiver
  Note "the machine as the step before left it: $([Endpoints]::ActiveCount()) active outputs, receiver running: $(-not $script:receiver.HasExited)"
}
[Endpoints]::SetMute($false)
[Endpoints]::SetLevel(0.5)

# The music: a quiet 440 Hz tone, looped.
$wave = Join-Path $fixture 'tone.wav'
$w = New-Object System.IO.BinaryWriter ([System.IO.File]::Create($wave))
$frames = 48000 * 5
foreach ($part in 'RIFF', [int] (36 + $frames * 4), 'WAVE', 'fmt ', [int] 16, [int16] 1, [int16] 2, [int] 48000, [int] 192000, [int16] 4, [int16] 16, 'data', [int] ($frames * 4)) {
  if ($part -is [string]) { $w.Write([System.Text.Encoding]::ASCII.GetBytes($part)) } else { $w.Write($part) }
}
for ($i = 0; $i -lt $frames; $i++) { $v = [int16] (2000 * [math]::Sin(2 * [math]::PI * 440 * $i / 48000)); $w.Write($v); $w.Write($v) }
$w.Close()
$player = New-Object System.Media.SoundPlayer $wave
$player.PlayLooping()
Note 'the tone plays'

$began = Get-Date
foreach ($name in $Legs -split ',') {
  Note "leg $name"
  try { & $leg[$name] } catch {
    Record $name 'leg' $false "stopped: $($_.Exception.Message) ($($_.InvocationInfo.ScriptLineNumber))"
    try { Shot "stopped-$name"; Save-Tree "stopped-$name"; Close-App "stopped-$name" } catch { Note "after the stop: $($_.Exception.Message)" }
    if ($script:app -and -not $script:app.HasExited) { Stop-Process -Id $script:app.Id -Force; Start-Sleep -Seconds 2 }
  }
  $script:results | Set-Content -Encoding utf8 "$Work/results.txt"
}
$crashes = @(Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Application'; StartTime = $began; Id = 1000, 1001, 1002 } | Where-Object Message -Match 'audiosync')
Record 'Windows' 'crash reports' ($crashes.Count -eq 0) "$($crashes.Count) in the event log"
$crashes | ForEach-Object Message | Set-Content -Encoding utf8 "$Work/crashes.txt"
$script:results | Set-Content -Encoding utf8 "$Work/results.txt"
$player.Stop()
Note "$($script:results.Count) lines, $script:failed failed"
exit 0
