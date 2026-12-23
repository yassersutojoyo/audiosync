# What an uninstall leaves of the computer's sound while AudioSync plays: each
# output's level and mute and the default output before AudioSync is installed,
# while it plays and after the uninstall. Three Scream virtual outputs: A is the
# default and plays (with -Play AB, B too), C is free and muted, so AudioSync
# moves the default off A. Two Scream outputs that play at once have frozen the
# whole runner, so -Play AB runs last, after the first results are uploaded.
# In the hang rows AudioSync's process is suspended, so it never hears the
# request to quit.
# AudioSync plays in the account "listener", which has no administrator rights;
# the uninstaller runs in the same session as the account "helper", which has.
# -SignedIn first signs helper in to a session of its own, through Remote
# Desktop from the machine to itself, and runs one row.
#   pwsh scripts/stranger/uninstall_levels.ps1 -Setup <AudioSync-Setup.exe> -Accounts <folder of listener.xml and helper.xml> -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Work,
  [Parameter(Mandatory)] [string] $Accounts,
  [switch] $SignedIn,
  [ValidateSet('ALLUSERS')] [string] $For = 'ALLUSERS',
  [ValidateSet('A', 'AB')] [string] $Play = 'A'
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

function Check([bool] $Ok, [string] $What) {
  Say "$(if ($Ok) { 'ok' } else { 'FAIL' }): $What"
  if (-not $Ok) { $script:failed++ }
}
# In this session, with the environment and the settings of that account.
function Start-As([pscredential] $Who, [string] $File, [string] $Arguments = '', [string] $In = $env:SystemRoot) {
  $start = New-Object System.Diagnostics.ProcessStartInfo $File
  $start.Arguments = $Arguments
  $start.UserName = $Who.GetNetworkCredential().UserName
  $start.Domain = $env:COMPUTERNAME
  $start.Password = $Who.Password
  $start.LoadUserProfile = $true
  $start.UseShellExecute = $false
  $start.CreateNoWindow = $true
  $start.WorkingDirectory = $In
  [System.Diagnostics.Process]::Start($start)
}
function Get-Sid([pscredential] $Who) { ([Security.Principal.NTAccount] $Who.UserName).Translate([Security.Principal.SecurityIdentifier]).Value }
function Get-Home([pscredential] $Who) {
  for ($i = 0; $i -lt 60; $i++) {
    $at = (Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$(Get-Sid $Who)" -ErrorAction SilentlyContinue).ProfileImagePath
    if ($at -and (Test-Path "$at\AppData\Local")) { return $at }
    Start-Sleep -Seconds 1
  }
  throw "no profile for $($Who.UserName)"
}
# "helper in session 2" for a process that still runs.
function Get-Who([int] $Id) {
  $p = Get-Process -Id $Id -IncludeUserName -ErrorAction SilentlyContinue
  if ($p) { "$(($p.UserName -split '\\')[-1]) in session $($p.SessionId)" }
}

$listener = Import-Clixml (Join-Path $Accounts 'listener.xml')
$helper = Import-Clixml (Join-Path $Accounts 'helper.xml')
[Environment]::SetEnvironmentVariable('AUDIOSYNC_DEBUG', '1', 'Machine')
# Keeps the account's registry loaded, as for one that is signed in.
$null = Start-As $listener "$env:SystemRoot\System32\ping.exe" '-n 3600 127.0.0.1'
(Start-As $helper "$env:SystemRoot\System32\cmd.exe" '/c exit').WaitForExit()

$dir = Join-Path $env:ProgramFiles 'AudioSync'
$exe = Join-Path $dir 'audiosync.exe'
$local = Join-Path (Get-Home $listener) 'AppData\Local'
$data = Join-Path $local 'AudioSync'
$settings = Join-Path $data 'settings.json'
$log = Join-Path $local 'Temp\audiosync-debug.log'
$signIn = "Registry::HKEY_USERS\$(Get-Sid $listener)\Software\Microsoft\Windows\CurrentVersion\Run"
# The second account uses AudioSync too, and plays on B.
$theirData = Join-Path (Get-Home $helper) 'AppData\Local\AudioSync'
$theirs = Join-Path $theirData 'settings.json'
New-Item -ItemType Directory -Force $theirData | Out-Null
@{ version = 3; outputs = @{ $b = @{ enabled = $true } } } | ConvertTo-Json -Depth 4 | Set-Content -Encoding ascii $theirs
$theirHash = (Get-FileHash $theirs).Hash
function Get-On {
  $saved = (Get-Content -Raw $settings -ErrorAction SilentlyContinue | ConvertFrom-Json).outputs
  @($saved.PSObject.Properties | Where-Object { $_.Value.enabled } | ForEach-Object { Get-Letter $_.Name } | Sort-Object)
}

function Start-Playing {
  Step 'launch'
  $script:app = Start-As $listener $exe '' $dir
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
# "Updated" rows start from the settings an earlier version left, with A's own
# slider at its first position, 60; the others from a new install's.
$rows = @(
  @{ Name = 'new install, quits' },
  @{ Name = 'new install, hangs'; Hang = $true }
)
if ($Play -eq 'A') { $rows += @{ Name = 'updated from 0.9.4, quits'; Updated = $true } }
$here = (Get-Process -Id $PID).SessionId
$policy = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
Say "this is session $here; administrators are asked: EnableLUA $($policy.EnableLUA), answer for them $($policy.ConsentPromptBehaviorAdmin)"
if ($SignedIn) {
  $rows = @(@{ Name = 'new install, quits, second account signed in too' })
  Step 'sign the second account in'
  Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server' fDenyTSConnections 0 -Type DWord
  Set-Service TermService -StartupType Manual
  Start-Service TermService
  $client = 'HKCU:\Software\Microsoft\Terminal Server Client'
  if (-not (Test-Path $client)) { New-Item -Force $client | Out-Null }
  Set-ItemProperty $client AuthenticationLevelOverride 0 -Type DWord
  cmdkey /generic:TERMSRV/127.0.0.2 "/user:$($helper.UserName)" "/pass:$($helper.GetNetworkCredential().Password)" | Out-Null
  $remote = Start-Process mstsc -PassThru -ArgumentList '/v:127.0.0.2', '/w:1024', '/h:768'
  function Get-TheirSession { Get-Process explorer -IncludeUserName -ErrorAction SilentlyContinue | Where-Object { $_.UserName -eq $helper.UserName -and $_.SessionId -ne $here } | Select-Object -First 1 }
  for ($i = 0; $i -lt 150 -and -not (Get-TheirSession); $i++) { Start-Sleep -Seconds 1 }
  $theirSession = Get-TheirSession
  if (-not $theirSession) {
    $remote.Refresh()
    Say "NOT MEASURED: the second account got no session of its own in 150 s; the client's window says '$($remote.MainWindowTitle)', ended $($remote.HasExited)"
    quser 2>&1 | ForEach-Object { Say "sessions: $_" }
    exit 1
  }
  Say "the second account is signed in: $(Get-Who $theirSession.Id); this is session $here"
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
  if (-not (Test-Path $signIn)) { New-Item -Force $signIn | Out-Null }
  Set-ItemProperty $signIn AudioSync "`"$exe`" --background"
  New-Item -ItemType Directory -Force $data | Out-Null
  $start = @{ version = 3; show_virtual_devices = $true }
  if ($row.Updated) { $start.outputs = @{ $a = @{ enabled = $true } } } else { $start.system_master = @{}; $start.met_speakers = @() }
  $start | ConvertTo-Json -Depth 4 | Set-Content -Encoding ascii $settings
  Start-Playing
  $during = Get-State
  Say "playing on $((Get-On) -join '+'): default $($during.Default); $($during.All); processes $(@(Get-Process audiosync).Count)"
  if ($during.Default -eq 'A') { Say 'WEAK: AudioSync moved no default'; $failed++ }
  if (((Get-On) -join '') -ne $Play) { Say "WEAK: it does not play on $Play"; $failed++ }
  Check ((Get-Who $script:app.Id) -eq "listener in session $here") "AudioSync runs as $(Get-Who $script:app.Id); administrators of the two: $(@(net localgroup Administrators | Where-Object { $_ -in 'listener', 'helper' }) -join ', ')"
  Check ([bool](Get-Content -Raw $settings | ConvertFrom-Json).default_output) 'the default to go back to is in the settings of the account that plays'
  # An update's first stream gives A Master's level (S502), and A keeps that.
  $level = ($during.Outputs -split ' \| ')[0]
  $want = if ($row.Updated) { $before.Outputs -replace '^A [^|]+?(?= \|)', $level } else { $before.Outputs }
  if ($row.Updated) { Check ([double]($level -replace '[^\d.]') -le 42) "the update made A no louder: $level" }
  if ($row.Hang) { Step 'suspend'; Say "suspended: 0x$('{0:X8}' -f [Native.Process]::NtSuspendProcess($script:app.Handle))" }
  Step 'uninstall'
  $from = Get-Date
  # The runner's own policy says yes to the question Windows asks here.
  $null = Start-As $helper (Get-Process -Id $PID).Path "-NoProfile -Command `"Start-Process -Verb RunAs -FilePath '$dir\unins000.exe' -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART'`""
  $modules = $null
  $window = ''
  $by = ''
  $asked = $null
  do {
    Start-Sleep -Milliseconds 200
    $busy = @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' })
    if ($busy -and -not $by) { $by = Get-Who $busy[0].Id }
    $stop = Get-CimInstance Win32_Process -Filter "Name='audiosync.exe'" | Where-Object { $_.CommandLine -match '--stop-copies' } | Select-Object -First 1
    if ($stop) {
      $asked = $stop.CreationDate
      if (-not $modules) { $modules = try { @((Get-Process -Id $stop.ProcessId).Modules.FileName) } catch { $null } }
      $shown = (Get-Process -Id $stop.ProcessId -ErrorAction SilentlyContinue).MainWindowTitle
      if ($shown) { $window = $shown }
    }
  } while (($busy -or -not $by) -and ((Get-Date) - $from).TotalSeconds -lt 90)
  Step 'uninstall ended'
  $seconds = [math]::Round(((Get-Date) - $from).TotalSeconds)
  if ($busy) { Say 'FAIL: the uninstaller still runs after 90 s'; $failed++; $busy | Stop-Process -Force -ErrorAction SilentlyContinue }
  if ($window) { Say "FAIL: the step showed a window: $window"; $failed++ }
  for ($i = 0; $i -lt 15 -and ("$((Get-State).Default)$((Get-State).Outputs)" -ne "$($before.Default)$want"); $i++) { Start-Sleep -Seconds 1 }
  $after = Get-State
  $left = @(Get-Process audiosync -ErrorAction SilentlyContinue).Count
  $exit = if ($script:app.HasExited) { "exit $($script:app.ExitCode)" } else { 'still runs' }
  Say "after: default $($after.Default); $($after.All); app $exit; copies left $left; program file there $(Test-Path $exe); $seconds s"
  $same = $after.Default -eq $before.Default -and $after.Outputs -eq $want
  if (-not $same) { $failed++ }
  Say "$(if ($same) { 'AS IT SHOULD' } else { 'DIFFERENT' }): $($row.Name)"
  Check ($by -eq "helper in session $here") "the uninstaller ran as $by"
  Check ($exit -eq $(if ($row.Hang) { 'exit 1' } else { 'exit 0' })) "AudioSync ended with $exit$(if ($asked -and $script:app.HasExited) { ", $([math]::Round(($script:app.ExitTime - $asked).TotalSeconds, 1)) s after the request began" })"
  Check ($left -eq 0 -and -not (Test-Path $exe)) 'no copy runs and the program is gone'
  $saved = Get-Content -Raw $settings | ConvertFrom-Json
  Check (-not $saved.default_output -and -not $saved.app_output) 'nothing is left to put back in the settings of the account that played'
  Check (((Get-On) -join '') -eq $Play) "the account that played keeps its outputs: $((Get-On) -join '+')"
  Check ((Get-FileHash $theirs).Hash -eq $theirHash) "the second account's settings are as they were"
  Say "sign-in entry of the account that played: $(if ((Get-ItemProperty $signIn).AudioSync) { 'still there' } else { 'gone' })"
  if (-not (Test-Path $log)) { Say "no debug log at $log" }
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
        "started by $($f.SubjectUserName): $($line.Substring(0, [math]::Min(110, $line.Length)))"
      }
    } | Select-Object -Unique | ForEach-Object { Say $_ }
  foreach ($file in $log, $settings) { if (Test-Path $file) { Copy-Item $file (Join-Path $Work "row$n-$(Split-Path -Leaf $file)") } }
  if (Test-Path $log) { Select-String -Path $log -SimpleMatch 'default output:', 'put back', 'device volume' -ErrorAction SilentlyContinue | Select-Object -Last 8 | ForEach-Object { Say "log: $($_.Line)" } }
  $table += "| $($row.Name) | $($before.Default); $($before.Outputs) | $($during.Default); $($during.Outputs) | $($after.Default); $($after.Outputs) | $(if ($same) { 'as it should' } else { 'DIFFERENT' }), $exit, $seconds s |"
}
Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
Remove-Item -Recurse -Force $dir, $data -ErrorAction SilentlyContinue
Say '| row | before | while it plays | after the uninstall | |'
Say '|---|---|---|---|---|'
$table | ForEach-Object { Say $_ }
Say "$failed rows or checks differ"
exit [int]($failed -gt 0)
