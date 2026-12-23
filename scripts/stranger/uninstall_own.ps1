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
function Uninstallers { @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' }) }

# Reads each window of the uninstaller and answers it as a user does.
function Watch-Uninstall([datetime] $From, [Collections.Generic.List[string]] $Said) {
  $button = New-Object System.Windows.Automation.PropertyCondition($A11y::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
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
          $answer = @($w.FindAll($Scope::Descendants, $button) | Where-Object { $_.Current.Name -match '^&?(Yes|OK)$' }) | Select-Object -First 1
          if ($answer) {
            $key = if ($answer.Current.Name -match 'Yes') { 6 } else { 1 }
            $window = [IntPtr]$w.Current.NativeWindowHandle
            try { $answer.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke() } catch { $Said.Add("the button could not be invoked: $($_.Exception.Message)") }
            Start-Sleep -Milliseconds 700
            if (Uninstallers | Where-Object { $_.MainWindowHandle -eq $window }) { [Ordinary]::Press($window, $key); Start-Sleep -Milliseconds 500 }
          }
        }
      } catch {
        $why = "a window could not be read: $($_.Exception.Message)"
        if (-not $Said.Contains($why)) { $Said.Add($why) }
      }
    }
  } while (($busy -or ((Get-Date) - $From).TotalSeconds -lt 2) -and ((Get-Date) - $From).TotalSeconds -lt 90)
}

$ownRows = @(foreach ($version in 'released', 'candidate') {
  foreach ($way in 'plain', 'quiet') { foreach ($state in 'closed', 'playing') { @{ Version = $version; Way = $way; State = $state; Installed = 'ordinary'; By = 'ordinary' } } }
  foreach ($way in 'plain', 'quiet') { @{ Version = $version; Way = $way; State = 'closed'; Installed = 'as administrator'; By = 'ordinary' } }
})
$ownRows += @{ Version = 'candidate'; Way = 'quiet'; State = 'closed'; Installed = 'ordinary'; By = 'runas trust level' }
$ownRows += @{ Version = 'candidate'; Way = 'quiet'; State = 'closed'; Installed = 'as administrator'; By = 'runas trust level' }
# What plays can freeze a runner, so those rows run after the others are uploaded.
$ownRows = @($ownRows | Where-Object { $_.State -eq $env:OWN_STATE } | Sort-Object -Stable { $_.Version })
$ownTable = @()
$n = if ($env:OWN_STATE -eq 'playing') { 20 } else { 0 }
foreach ($row in $ownRows) {
  $n++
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
  Say "$(if ($ok) { 'REMOVED' } else { 'NOT REMOVED' }): exit $exit, $seconds s, still busy $([bool]$busy), files left ($left), entry left $(Test-Path $entryKey), copies running $copies, default $($state.Default)"
  if (-not $ok) { $failed++ }
  $ownTable += "| $n | $($row.Version) | $($row.Installed) | $($row.State) | $($row.Way) | $($row.By) | $(if ($ok) { 'removed' } else { 'NOT REMOVED' }) | $exit |"
}
Say '| row | version | installed | state | way | removed by | result | exit |'
Say '|---|---|---|---|---|---|---|---|'
$ownTable | ForEach-Object { Say $_ }
