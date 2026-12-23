# What an uninstall leaves of the computer's sound while AudioSync plays: each
# output's level and mute and the default output before AudioSync is installed,
# while it plays and after the uninstall. Three Scream virtual outputs: A is the
# default and plays (with -Play AB, B too), C is free and muted, so AudioSync
# moves the default off A. Two Scream outputs that play at once have frozen the
# whole runner, so -Play AB runs last, after the first results are uploaded.
# In the hang rows AudioSync's process is suspended, so it never hears the
# request to quit.
#   pwsh scripts/stranger/uninstall_levels.ps1 -Setup <AudioSync-Setup.exe> -Work <folder> -For ALLUSERS|CURRENTUSER
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Work,
  [ValidateSet('ALLUSERS', 'CURRENTUSER')] [string] $For = 'ALLUSERS',
  [ValidateSet('A', 'AB')] [string] $Play = 'A',
  # The rows below, or those of uninstall_folders.ps1 or uninstall_own.ps1.
  [ValidateSet('levels', 'folders', 'own')] [string] $Part = 'levels'
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs a driver and changes volumes: GitHub runners only' }
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$Setup = (Resolve-Path $Setup).Path
$result = Join-Path $Work 'result.txt'
function Say([string] $What) { $What | Tee-Object -FilePath $result -Append }
function Step([string] $What) { Say "step $(Get-Date -Format HH:mm:ss): $What" }
function Invoke-Bounded([int] $Seconds, [string] $File, [string[]] $Arguments) {
  $p = Start-Process -FilePath $File -ArgumentList $Arguments -NoNewWindow -PassThru -RedirectStandardOutput "$Work/native-out.txt" -RedirectStandardError "$Work/native-err.txt"
  $null = $p.Handle
  if (-not $p.WaitForExit($Seconds * 1000)) { throw "$File did not end within $Seconds s" }
}

$rig = Get-Content -Raw (Join-Path $PSScriptRoot 'windows_default_device.ps1')
Add-Type -TypeDefinition ([regex]::Match($rig, "(?s)Add-Type -TypeDefinition @'\r?\n(.*?)\r?\n'@").Groups[1].Value)
Add-Type -Namespace Native -Name Process -MemberDefinition '[DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service $name -StartupType Automatic; Start-Service $name }
# Which programs the uninstaller starts, with their arguments.
auditpol /set /subcategory:"{0CCE922B-69AE-11D9-BED3-505054503030}" /success:enable | Out-Null
$audit = New-Item -Force 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\Audit'
Set-ItemProperty $audit.PSPath ProcessCreationIncludeCmdLine_Enabled 1 -Type DWord

$known = Join-Path ([IO.Path]::GetTempPath()) 'levels-outputs.txt'
if (-not (Test-Path $known)) {
  Step 'driver'
  # Its sound goes to this machine, not to a multicast group of the network.
  $options = 'HKLM:\SYSTEM\CurrentControlSet\Services\Scream\Options'
  New-Item -Force -Path $options | Out-Null
  Set-ItemProperty -Path $options -Name UnicastIPv4 -Value '127.0.0.1'
  Set-ItemProperty -Path $options -Name UnicastPort -Value 4010 -Type DWord
  $fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-driver')).FullName
  $zip = Join-Path $fixture 'Scream4.0.zip'
  Invoke-WebRequest -TimeoutSec 60 -Uri 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' -OutFile $zip
  if ((Get-FileHash -Algorithm SHA256 $zip).Hash -ne 'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520') { throw 'Scream4.0.zip hash' }
  Expand-Archive -Force $zip (Join-Path $fixture 'scream')
  $driver = Join-Path $fixture 'scream/Install/driver/x64'
  $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=AudioSync CI test driver' -CertStoreLocation Cert:\LocalMachine\My
  $cer = Join-Path $fixture 'ci-driver.cer'
  Export-Certificate -Cert $cert -FilePath $cer | Out-Null
  foreach ($store in 'Root', 'TrustedPublisher') { Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null }
  $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
  & $signtool.FullName sign /fd SHA256 /sm /s My /sha1 $cert.Thumbprint (Join-Path $driver 'scream.cat') | Out-Null
  Invoke-Bounded 120 'pnputil.exe' @('/add-driver', "`"$(Join-Path $driver 'Scream.inf')`"", '/install')
  foreach ($n in 1..3) {
    Step "output $n"
    Invoke-Bounded 120 (Join-Path $fixture 'scream/Install/helpers/devcon-x64.exe') @('install', "`"$(Join-Path $driver 'Scream.inf')`"", '*Scream')
    for ($i = 0; $i -lt 60 -and [Endpoints]::ActiveCount() -lt $n; $i++) { Start-Sleep -Seconds 1 }
  }
  Start-Sleep -Seconds 5
  $ids = @([Endpoints]::Readings() -split "`n" | ForEach-Object { ($_ -split ' ')[0] })
  if ($ids.Count -ne 3) { throw "$($ids.Count) outputs, three needed" }
  $first = [Endpoints]::Default(0)
  @($first) + @($ids | Where-Object { $_ -ne $first }) | Set-Content $known
}
$a, $b, $c = Get-Content $known
$letters = @{ $a = 'A'; $b = 'B'; $c = 'C' }
function Get-Letter([string] $Id) { if ($letters[$Id]) { $letters[$Id] } else { 'cable' } }

# "A 42.0% | B 63.0% | C 27.0% muted", and the default for both roles.
function Get-State {
  $lines = @([Endpoints]::Readings() -split "`n" | ForEach-Object { $p = $_ -split ' '; "$(Get-Letter $p[0]) $($p[1])$(if ($p[2] -eq 'muted') { ' muted' })" } | Sort-Object)
  $roles = @([Endpoints]::Default(0), [Endpoints]::Default(1) | ForEach-Object { Get-Letter $_ } | Select-Object -Unique) -join '+'
  [pscustomobject]@{ Outputs = @($lines | Where-Object { $_ -notlike 'cable*' }) -join ' | '; All = $lines -join ' | '; Default = $roles }
}
function Set-Output([string] $Id, [single] $Level, [bool] $Mute) {
  [Endpoints]::Target = $Id
  [Endpoints]::SetLevel($Level)
  [Endpoints]::SetMute($Mute)
  [Endpoints]::Target = $null
}

$A11y = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$TogglePattern = [System.Windows.Automation.TogglePattern]::Pattern
function Get-Toggles {
  $mine = New-Object System.Windows.Automation.PropertyCondition($A11y::ProcessIdProperty, $script:app.Id)
  $can = New-Object System.Windows.Automation.PropertyCondition($A11y::IsTogglePatternAvailableProperty, $true)
  @(foreach ($w in $A11y::RootElement.FindAll($Scope::Children, $mine)) { $w.FindAll($Scope::Descendants, $can) })
}
function Test-On($Element) { $Element.GetCurrentPattern($TogglePattern).Current.ToggleState -eq 'On' }
function Get-Rows { @(Get-Toggles | Where-Object { $_.Current.Name -match 'Speakers|Scream' }) }

$dir = if ($For -eq 'ALLUSERS') { Join-Path $env:ProgramFiles 'AudioSync' } else { Join-Path $env:LOCALAPPDATA 'Programs\AudioSync' }
$exe = Join-Path $dir 'audiosync.exe'
$data = Join-Path $env:LOCALAPPDATA 'AudioSync'
$settings = Join-Path $data 'settings.json'
$log = Join-Path $env:TEMP 'audiosync-debug.log'
function Get-On {
  $saved = (Get-Content -Raw $settings -ErrorAction SilentlyContinue | ConvertFrom-Json).outputs
  @($saved.PSObject.Properties | Where-Object { $_.Value.enabled } | ForEach-Object { Get-Letter $_.Name } | Sort-Object)
}

function Start-App { Start-Process -FilePath $exe -WorkingDirectory $dir -PassThru }
function Start-Playing {
  Step 'launch'
  $env:AUDIOSYNC_DEBUG = '1'
  $script:app = Start-App
  Remove-Item Env:AUDIOSYNC_DEBUG
  $null = $script:app.Handle
  for ($i = 0; $i -lt 40 -and -not (Get-Toggles); $i++) { Start-Sleep -Seconds 1 }
  Start-Sleep -Seconds 4
  # A row's switch says no endpoint ID, the settings file does.
  for ($r = 0; $r -lt (Get-Rows).Count -and ((Get-On) -join '') -ne $Play; $r++) {
    $row = (Get-Rows)[$r]
    if (Test-On $row) { continue }
    $before = Get-On
    $row.GetCurrentPattern($TogglePattern).Toggle()
    for ($i = 0; $i -lt 20 -and (Get-On).Count -eq $before.Count; $i++) { Start-Sleep -Milliseconds 500 }
    if (Get-On | Where-Object { $_ -notin $Play.ToCharArray() }) { (Get-Rows)[$r].GetCurrentPattern($TogglePattern).Toggle(); Start-Sleep -Seconds 3 }
  }
  Step 'streaming on'
  $streaming = Get-Toggles | Where-Object { $_.Current.Name -eq 'Streaming' } | Select-Object -First 1
  if (-not (Test-On $streaming)) { $streaming.GetCurrentPattern($TogglePattern).Toggle() }
  for ($i = 0; $i -lt 20 -and (Get-State).Default -eq 'A'; $i++) { Start-Sleep -Seconds 1 }
  Start-Sleep -Seconds 4
}

$table = @()
$failed = 0
$n = 0
if ($Part -ne 'levels') {
  . (Join-Path $PSScriptRoot "uninstall_$Part.ps1")
  exit [int]($failed -gt 0)
}
# "Updated" rows start from the settings an earlier version left, with A's own
# slider at its first position, 60; the others from a new install's.
$rows = @(
  @{ Name = 'new install, quits' },
  @{ Name = 'new install, hangs'; Hang = $true }
)
if ($Play -eq 'A') {
  $rows += @{ Name = 'updated from 0.9.4, quits'; Updated = $true }
  if ($For -eq 'CURRENTUSER') {
    $rows += @{ Name = '0.9.4 put into the folder, not running'; Older = $true; Updated = $true; Idle = $true }, @{ Name = '0.9.4 put into the folder, playing'; Older = $true; Updated = $true }
  }
}
foreach ($row in $rows) {
  $n++
  Say "=== row $n ($For): $($row.Name)"
  Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
  Remove-Item -Recurse -Force $data, $log -ErrorAction SilentlyContinue
  Set-Output $a 0.42 $false
  Set-Output $b 0.63 $false
  Set-Output $c 0.27 $true
  $before = Get-State
  Say "before: default $($before.Default); $($before.All)"
  if ($before.Default -ne 'A') { Say 'WEAK: A is not the default before the install'; $failed++ }
  Step 'install'
  $install = Start-Process -FilePath $Setup -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/$For"
  if (-not $install.WaitForExit(240000) -or -not (Test-Path $exe)) { throw 'the install failed' }
  if ($row.Older) {
    $ours = (Get-FileHash $exe).Hash
    & (Join-Path $PSScriptRoot '../install.ps1') -Version 0.9.4 | Out-Null
    # It opens the app it installed.
    Start-Sleep -Seconds 5
    Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 2
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
    Say "0.9.4 is in the folder: $((Get-FileHash $exe).Hash -ne $ours); the uninstaller is still there: $(Test-Path (Join-Path $dir 'unins000.exe'))"
  }
  New-Item -ItemType Directory -Force $data | Out-Null
  $start = @{ version = 3; show_virtual_devices = $true }
  if ($row.Updated) { $start.outputs = @{ $a = @{ enabled = $true } } } else { $start.system_master = @{}; $start.met_speakers = @() }
  $start | ConvertTo-Json -Depth 4 | Set-Content -Encoding ascii $settings
  $during = $null
  if (-not $row.Idle) {
    Start-Playing
    $during = Get-State
    Say "playing on $((Get-On) -join '+'): default $($during.Default); $($during.All); processes $(@(Get-Process audiosync).Count)"
    if ($during.Default -eq 'A') { Say 'WEAK: AudioSync moved no default'; $failed++ }
    if (((Get-On) -join '') -ne $Play) { Say "WEAK: it does not play on $Play"; $failed++ }
    if ($row.Move) {
      Set-Output $b 0.35 $false
      Start-Sleep -Seconds 3
      $during = Get-State
      Say "B moved: default $($during.Default); $($during.All)"
    }
    if ($row.Hang) { Step 'suspend'; Say "suspended: 0x$('{0:X8}' -f [Native.Process]::NtSuspendProcess($script:app.Handle))" }
  }
  Step 'uninstall'
  $from = Get-Date
  $uninstall = Start-Process -FilePath (Join-Path $dir 'unins000.exe') -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
  $modules = $null
  $window = ''
  do {
    Start-Sleep -Milliseconds 300
    $stop = Get-CimInstance Win32_Process -Filter "Name='audiosync.exe'" | Where-Object { $_.CommandLine -match '--stop-copies' } | Select-Object -First 1
    if ($stop) {
      if (-not $modules) { $modules = try { @((Get-Process -Id $stop.ProcessId).Modules.FileName) } catch { $null } }
      $shown = (Get-Process -Id $stop.ProcessId -ErrorAction SilentlyContinue).MainWindowTitle
      if ($shown) { $window = $shown }
    }
    $busy = @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' })
  } while ($busy -and ((Get-Date) - $from).TotalSeconds -lt 90)
  Step 'uninstall ended'
  $seconds = [math]::Round(((Get-Date) - $from).TotalSeconds)
  if ($busy) { Say 'FAIL: the uninstaller still runs after 90 s'; $failed++; $busy | Stop-Process -Force -ErrorAction SilentlyContinue }
  if ($window) { Say "FAIL: the step showed a window: $window"; $failed++ }
  for ($i = 0; $i -lt 15 -and ("$((Get-State).Default)$((Get-State).Outputs)" -ne "$($before.Default)$($before.Outputs)"); $i++) { Start-Sleep -Seconds 1 }
  $after = Get-State
  $left = @(Get-Process audiosync -ErrorAction SilentlyContinue).Count
  $exit = if ($row.Idle) { 'not started' } elseif ($script:app.HasExited) { "exit $($script:app.ExitCode)" } else { 'still runs' }
  Say "after: default $($after.Default); $($after.All); app $exit; copies left $left; program file there $(Test-Path $exe); $seconds s"
  $same = $after.Default -eq $before.Default -and $after.Outputs -eq $before.Outputs
  if (-not $same) { $failed++ }
  Say "$(if ($same) { 'SAME' } else { 'DIFFERENT' }): $($row.Name)"
  if ($modules) {
    $foreign = @($modules | Where-Object { $_ -notlike "$env:SystemRoot\System32\*" -and $_ -notlike "$env:SystemRoot\WinSxS\*" -and $_ -notlike "$dir\*" })
    Say "the step has $($modules.Count) modules loaded, $($foreign.Count) from outside System32, WinSxS and the install folder $($foreign -join ', ')"
  }
  Step 'programs started'
  Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Security'; Id = 4688; StartTime = $from } |
    ForEach-Object {
      $f = @{}
      foreach ($field in ([xml]$_.ToXml()).Event.EventData.Data) { $f[$field.Name] = $field.'#text' }
      if ($f.ParentProcessName -match '\\(_?unins|_iu)[^\\]*$' -and $f.NewProcessName -notmatch '\\(_?unins|_iu)[^\\]*$') {
        $line = "$($f.CommandLine)"
        "started: $($line.Substring(0, [math]::Min(110, $line.Length)))"
      }
    } | Select-Object -Unique | ForEach-Object { Say $_ }
  foreach ($file in $log, $settings) { if (Test-Path $file) { Copy-Item $file (Join-Path $Work "row$n-$(Split-Path -Leaf $file)") } }
  if (Test-Path $log) { Select-String -Path $log -SimpleMatch 'default output:', 'put back', 'device volume' -ErrorAction SilentlyContinue | Select-Object -Last 8 | ForEach-Object { Say "log: $($_.Line)" } }
  $table += "| $($row.Name) | $($before.Default); $($before.Outputs) | $(if ($during) { "$($during.Default); $($during.Outputs)" }) | $($after.Default); $($after.Outputs) | $(if ($same) { 'same' } else { 'DIFFERENT' }), $exit, $seconds s |"
}
Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
Remove-Item -Recurse -Force $dir, $data -ErrorAction SilentlyContinue
Say '| row | before | while it plays | after the uninstall | |'
Say '|---|---|---|---|---|'
$table | ForEach-Object { Say $_ }
Say "$failed rows or checks differ"
exit [int]($failed -gt 0)
