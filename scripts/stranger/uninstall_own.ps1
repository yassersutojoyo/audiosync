# The rows of uninstall_levels.ps1 -Part own, which runs this in its own scope:
# whether an account that installed AudioSync only for itself can remove it
# without administrator rights, with the command lines Settings > Apps uses, from
# the released 0.9.4 and from the version in -Setup, closed and while it plays.
. (Join-Path $PSScriptRoot 'ordinary.ps1')
. (Join-Path $PSScriptRoot 'default_output.ps1')
$shared = "$env:SystemDrive\ordinary"
New-Item -ItemType Directory -Force $shared | Out-Null
icacls $shared /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
$entryKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{85361868-5B14-4E92-80A1-E6C401069633}_is1'
$menu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk"

$policy = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
Say "EnableLUA $($policy.EnableLUA), ConsentPromptBehaviorAdmin $($policy.ConsentPromptBehaviorAdmin), session $((Get-Process -Id $PID).SessionId), interactive $([Environment]::UserInteractive)"
function Get-Rights([string] $Text) {
  ($Text -split "`r?`n" | Select-String 'Mandatory Label', 'S-1-5-32-544' | ForEach-Object { ($_.Line -replace '\s+', ' ').Trim() }) -join ' | '
}
function Invoke-Trust([string] $Command) {
  $file, $out, $done = 'cmd', 'txt', 'done' | ForEach-Object { Join-Path $shared "trust.$_" }
  Remove-Item $out, $done -ErrorAction SilentlyContinue
  Set-Content -Encoding ascii $file '@echo off', "$Command > $out 2>&1", "echo exit %errorlevel% >> $out", "echo done > $done"
  runas.exe /trustlevel:0x20000 "cmd /c $file" | Out-Null
  for ($i = 0; $i -lt 500 -and -not (Test-Path $done); $i++) { Start-Sleep -Milliseconds 200 }
  "$(Get-Content -Raw $out -ErrorAction SilentlyContinue)".Trim()
}
Set-Content -Encoding ascii "$shared\who.cmd" '@echo off', "whoami /groups > $shared\who.txt"
$null = [Ordinary]::Wait([Ordinary]::Start("cmd /c $shared\who.cmd", $shared), 60000)
Say "ordinary start: $(Get-Rights (Get-Content -Raw "$shared\who.txt"))"
Say "runas trust level: $(Get-Rights (Invoke-Trust 'whoami /groups'))"

$base = 'https://github.com/yassersutojoyo/audiosync/releases/download/v0.9.4'
foreach ($name in 'AudioSync-Setup.exe', 'SHA256SUMS.txt') { Invoke-WebRequest -TimeoutSec 300 -Uri "$base/$name" -OutFile (Join-Path $shared $name) }
$sum = (Get-FileHash -Algorithm SHA256 "$shared\AudioSync-Setup.exe").Hash
if (-not (Select-String -Path "$shared\SHA256SUMS.txt" -Pattern "^$sum\s+\*?AudioSync-Setup\.exe$")) { throw 'the released setup fails its checksum' }
Move-Item -Force "$shared\AudioSync-Setup.exe" "$shared\released.exe"
Copy-Item -Force $Setup "$shared\candidate.exe"

function Start-App {
  $null = [Ordinary]::Start("`"$exe`"", $dir)
  Get-Process -Id ([Ordinary]::Pid)
}
function Uninstallers { @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' -or $_.Id -eq $script:probe }) }

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Save-Screen([string] $Name) {
  try {
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $shot = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
    [System.Drawing.Graphics]::FromImage($shot).CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
    $shot.Save((Join-Path $Work "$Name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $shot.Dispose()
  } catch { Say "no screenshot $($Name): $($_.Exception.Message)" }
}
function Save-Windows([string] $Name) {
  @(foreach ($w in $A11y::RootElement.FindAll($Scope::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    try { "$((Get-Process -Id $w.Current.ProcessId -ErrorAction SilentlyContinue).Name) $($w.Current.ProcessId) [$($w.Current.ClassName)] $($w.Current.Name)" } catch { "a window went away: $($_.Exception.Message)" }
  }) | Set-Content (Join-Path $Work "$Name.txt")
}

# Presses the button, then tries the keyboard, and says how long its window took
# to go.
$script:asked = 0
$script:ways = 'press', 'keyboard'
function Send-Answer([IntPtr] $Button, [Collections.Generic.List[string]] $Said) {
  $window = [Ordinary]::GetAncestor($Button, 2)
  $what = "the answer in window $window"
  $script:asked++
  $shot = "row-$n-$script:asked"
  Save-Screen "$shot-before"
  $from = Get-Date
  foreach ($way in $script:ways) {
    if ($way -eq 'press') { [Ordinary]::Press($window, $Button) } elseif (-not [Ordinary]::Keys($window, $Button)) { $Said.Add("the $way way: window $window did not come to the front") }
    for ($i = 0; $i -lt 50 -and [Ordinary]::IsWindow($window); $i++) { Start-Sleep -Milliseconds 100 }
    if (-not [Ordinary]::IsWindow($window)) { break }
  }
  $took = [math]::Round(((Get-Date) - $from).TotalSeconds, 1)
  $Said.Add($(if ([Ordinary]::IsWindow($window)) { "WEAK: the rig's press of $what did not take in $took s" } else { "pressed $what by $way, the window was gone after $took s" }))
  Save-Screen "$shot-after"
}

# Reads each window of the uninstaller and answers it as a user does.
function Watch-Uninstall([datetime] $From, [Collections.Generic.List[string]] $Said, [int] $Limit = 90) {
  do {
    Start-Sleep -Milliseconds 300
    $busy = Uninstallers
    foreach ($p in $busy) {
      try {
        $mine = New-Object System.Windows.Automation.PropertyCondition($A11y::ProcessIdProperty, $p.Id)
        foreach ($w in $A11y::RootElement.FindAll($Scope::Children, $mine)) {
          $texts = @($w.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -Unique)
          $line = "[$($w.Current.Name)] $($texts -join ' / ')"
          if (-not $Said.Contains($line)) { $Said.Add($line) }
        }
      } catch {
        $why = "a window could not be read: $($_.Exception.Message)"
        if (-not $Said.Contains($why)) { $Said.Add($why) }
      }
      $answer = [Ordinary]::Answer($p.Id)
      if ($answer -ne [IntPtr]::Zero) { Send-Answer $answer $Said }
    }
  } while (($busy -or ((Get-Date) - $From).TotalSeconds -lt 2) -and ((Get-Date) - $From).TotalSeconds -lt $Limit)
}

# The rig answers questions of its own first, one in each way: a message box ends
# with 6 for Yes.
$ask = "Add-Type -AssemblyName System.Windows.Forms; exit [int][System.Windows.Forms.MessageBox]::Show('Does the rig press Yes?', 'Rig', 'YesNo', 'Question', 'Button2')"
$n = 'rig'
$proven = @()
foreach ($way in 'press', 'keyboard') {
  $script:ways = @($way)
  $said = [Collections.Generic.List[string]]::new()
  $handle = [Ordinary]::Start("powershell.exe -NoProfile -EncodedCommand $([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($ask)))", $shared)
  $script:probe = [Ordinary]::Pid
  Watch-Uninstall (Get-Date) $said 30
  $exit = [Ordinary]::Wait($handle, 1000)
  $said | ForEach-Object { Say "rig, $($way): $_" }
  Say "rig, $($way): its own question ended with $exit"
  if ($exit -eq 6) { $proven += $way } else { Save-Windows "rig-$way-windows"; Stop-Process -Force -Id $script:probe -ErrorAction SilentlyContinue }
}
$script:probe = 0
if (-not $proven) { throw 'the rig does not press Yes, no row was run' }
$script:ways = $proven

$ownRows = @(foreach ($version in 'released', 'candidate') {
  foreach ($way in 'plain', 'quiet') { foreach ($state in 'closed', 'playing') { @{ Version = $version; Way = $way; State = $state; Installed = 'ordinary'; By = 'ordinary' } } }
  foreach ($way in 'plain', 'quiet') { @{ Version = $version; Way = $way; State = 'closed'; Installed = 'as administrator'; By = 'ordinary' } }
})
$ownRows += @{ Version = 'candidate'; Way = 'quiet'; State = 'closed'; Installed = 'ordinary'; By = 'runas trust level' }
$ownRows += @{ Version = 'candidate'; Way = 'quiet'; State = 'closed'; Installed = 'as administrator'; By = 'runas trust level' }
# Run 51408996218 measured the quiet way; what is left is the plain one, whose
# question that run read but left unanswered.
$ownRows = @($ownRows | Where-Object { $_.Version -eq $env:OWN_VERSION -and $_.Way -eq 'plain' -and $_.Installed -eq 'ordinary' })
$ownTable = @()
$n = if ($env:OWN_VERSION -eq 'released') { 20 } else { 0 }
foreach ($row in $ownRows) {
  $n++
  $script:asked = 0
  $name = "$($row.Version), installed $($row.Installed), $($row.State), removed the $($row.Way) way by $($row.By)"
  Say "=== $n $name"
  Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
  Uninstallers | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Seconds 1
  Remove-Item -Recurse -Force $dir, $data, $entryKey, $menu, $log -ErrorAction SilentlyContinue
  [DefaultOutput]::Set($a)
  Start-Sleep -Seconds 1
  Set-Output $a 0.42 $false
  Set-Output $b 0.63 $false
  Set-Output $c 0.27 $true
  $switches = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER'
  if ($row.Installed -eq 'ordinary') {
    $code = [Ordinary]::Wait([Ordinary]::Start("`"$shared\$($row.Version).exe`" $switches", $shared), 240000)
  } else {
    $setupRun = Start-Process -FilePath "$shared\$($row.Version).exe" -PassThru -ArgumentList $switches
    $null = $setupRun.Handle
    $null = $setupRun.WaitForExit(240000)
    $code = $setupRun.ExitCode
  }
  $entry = Get-ItemProperty $entryKey -ErrorAction SilentlyContinue
  Say "installed: exit $code, program $(Test-Path $exe), entry $($null -ne $entry), $($entry.UninstallString) and $($entry.QuietUninstallString)"
  if (-not $entry) { Say 'WEAK: no entry in Settings > Apps, the row stops'; $failed++; continue }
  New-Item -ItemType Directory -Force $data | Out-Null
  $script:app = $null
  if ($row.State -eq 'playing') {
    @{ version = 3; show_virtual_devices = $true; system_master = @{}; met_speakers = @() } | ConvertTo-Json | Set-Content -Encoding ascii $settings
    try { Start-Playing } catch { Say "WEAK: $($_.Exception.Message)" }
    $during = Get-State
    Say "playing on $((Get-On) -join '+'): default $($during.Default), processes $(@(Get-Process audiosync -ErrorAction SilentlyContinue).Count)"
    if ($during.Default -eq 'A') { Say 'WEAK: AudioSync moved no default' }
  }
  $its = Join-Path $shared "uninstall-$n.log"
  $line = if ($row.Way -eq 'plain') { $entry.UninstallString } else { $entry.QuietUninstallString }
  $line = "$line /LOG=`"$its`""
  $said = [Collections.Generic.List[string]]::new()
  $from = Get-Date
  if ($row.By -eq 'ordinary') {
    $handle = [Ordinary]::Start($line, $shared)
    Watch-Uninstall $from $said
    $exit = [Ordinary]::Wait($handle, 1000)
  } else {
    $exit = Invoke-Trust "start `"`" /wait $line"
    Watch-Uninstall $from $said
  }
  $seconds = [math]::Round(((Get-Date) - $from).TotalSeconds)
  Start-Sleep -Seconds 2
  $busy = Uninstallers
  if ($busy) { Save-Screen "row-$n-standing"; Save-Windows "row-$n-windows" }
  $gone = -not (Test-Path $dir) -and -not (Test-Path $entryKey) -and -not (Test-Path $menu)
  $copies = @(Get-Process audiosync -ErrorAction SilentlyContinue).Count
  $state = Get-State
  $ok = $gone -and -not $busy -and $copies -eq 0 -and $state.Default -eq 'A'
  $said | ForEach-Object { Say "window: $($_.Substring(0, [math]::Min(400, $_.Length)))" }
  if (Test-Path $its) {
    Copy-Item $its $Work
    $lines = @(Get-Content $its)
    Say "its log, $($lines.Count) lines:"
    @(@($lines | Select-Object -First 14) + @($lines | Select-Object -Last 12)) | Select-Object -Unique | ForEach-Object { Say "  $($_.Substring(0, [math]::Min(220, $_.Length)))" }
  } else { Say 'it wrote no log' }
  Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Security'; Id = 4688; StartTime = $from } | ForEach-Object {
    $f = @{}
    foreach ($field in ([xml]$_.ToXml()).Event.EventData.Data) { $f[$field.Name] = $field.'#text' }
    if ($f.NewProcessName -match '\\(unins|_unins|_iu)[^\\]*$' -or $f.ParentProcessName -match '\\(unins|_unins|_iu)[^\\]*$') { "$(Split-Path -Leaf $f.NewProcessName) at $($f.MandatoryLabel), $($f.TokenElevationType), from $(Split-Path -Leaf $f.ParentProcessName)" }
  } | Select-Object -Unique | ForEach-Object { Say "started: $_" }
  if ($script:app) { Say "the app: $(if ($script:app.HasExited) { "exit $($script:app.ExitCode)" } else { 'still runs' })" }
  $left = @(Get-ChildItem -Recurse -Force $dir -ErrorAction SilentlyContinue | ForEach-Object Name) -join ', '
  Say "$(if ($ok) { 'REMOVED' } else { 'NOT REMOVED' }): exit $exit, $seconds s, still busy $([bool]$busy), files left ($left), entry left $(Test-Path $entryKey), copies running $copies, default $($state.Default), outputs $($state.Outputs)"
  if (-not $ok) { $failed++ }
  $ownTable += "| $n | $($row.Version) | $($row.Installed) | $($row.State) | $($row.Way) | $($row.By) | $(if ($ok) { 'removed' } else { 'NOT REMOVED' }) | $exit |"
}
Say '| row | version | installed | state | way | removed by | result | exit |'
Say '|---|---|---|---|---|---|---|---|'
$ownTable | ForEach-Object { Say $_ }
