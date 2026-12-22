# The Windows half of .github/workflows/system-volume-proof.yml: three Scream
# sound cards (MS-PL, checked by hash, runner only) that read as the PC's own
# outputs, made as windows_silent_output.ps1 makes one, the fake AirPlay
# receiver in a Windows container, and AudioSync put in by its installer with
# the VB-CABLE a user gets; then system_volume_proof.py on the installed app.
#
#   pwsh scripts/stranger/windows_system_volume.ps1 -Setup <AudioSync-Setup.exe> -Work <folder> [-Rx <stranger_rx.exe>] [-Rows 6,1,4,5] [-Cards 1] [-NewRules] [-OnlyReceiver] [-CableAsC] [-Update <AudioSync-Setup.exe>] [-SecondIsB]
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Work,
  # Without it the AirPlay speaker isn't measured.
  [string] $Rx = '',
  [string] $Rows = '6,1,4,5',
  # With one or two the AirPlay receiver is the second speaker; the second card is C.
  [ValidateSet(1, 2, 3)] [int] $Cards = 3,
  [switch] $NewRules,
  # The local outputs aren't recorded while AudioSync runs.
  [switch] $OnlyReceiver,
  # With one card: C is VB-CABLE's 16-channel output, since machines with two cards are lost.
  # Not for row 8: it shares one stream with the output AudioSync moves the default to.
  [switch] $CableAsC,
  # Row 9u: the installer that updates the one in -Setup.
  [string] $Update = '',
  # The second card is B, a speaker AudioSync plays on, in place of C.
  [switch] $SecondIsB
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this script installs drivers and changes volumes and the default output: CI runners only' }
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
if ($Rx) { $Rx = (Resolve-Path $Rx).Path }
if ($Update) { $Update = (Resolve-Path $Update).Path }

function Note([string] $Line) { "$(Get-Date -Format HH:mm:ss) $Line" | Tee-Object -FilePath "$Work/setup.txt" -Append }
function Wait-For([scriptblock] $Test, [int] $Seconds) {
  for ($i = 0; $i -lt $Seconds; $i++) { if (& $Test) { return $true }; Start-Sleep -Seconds 1 }
  [bool](& $Test)
}
# A program with a deadline, its output in setup.txt.
function Invoke-Bounded([int] $Seconds, [string] $File, [string[]] $Arguments) {
  # Not on the output, which is the exit code.
  Note "$File $($Arguments -join ' ')" | Write-Host
  $run = Start-Process -FilePath $File -ArgumentList $Arguments -PassThru -NoNewWindow `
    -RedirectStandardOutput "$Work/bounded.out" -RedirectStandardError "$Work/bounded.err"
  $null = $run.Handle
  $ended = $run.WaitForExit($Seconds * 1000)
  Get-Content "$Work/bounded.out", "$Work/bounded.err" | Out-File -Append "$Work/setup.txt"
  if (-not $ended) { $run.Kill(); throw "$File did not end within $Seconds s" }
  $run.ExitCode
}
$enumerator = '{a45c254e-df1c-4efd-8020-67d146a850e0},24'
$adapter = '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
# The active Scream endpoints as AudioSync and Windows name them.
function Get-Scream {
  foreach ($key in Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render') {
    $read = Get-ItemProperty (Join-Path $key.PSPath 'Properties') -ErrorAction SilentlyContinue
    if ($key.GetValue('DeviceState') -eq 1 -and $read.$adapter -match 'Scream') {
      [pscustomobject]@{ Id = "{0.0.0.00000000}.$($key.PSChildName)"; Bus = $read.$enumerator }
    }
  }
}

$os = Get-CimInstance Win32_OperatingSystem
Note "os: $($os.Caption) build $($os.BuildNumber)"
foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service -Name $name -StartupType Automatic; Start-Service -Name $name }
Set-NetFirewallProfile -All -Enabled False
# The image denies desktop apps the microphone, which the call app of rows 12 and 13 opens.
foreach ($hive in 'HKLM:', 'HKCU:') {
  foreach ($key in 'microphone', 'microphone\NonPackaged') {
    $path = "$hive\SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\$key"
    if (-not (Test-Path $path)) { New-Item -Force -Path $path | Out-Null }
    Set-ItemProperty -Path $path -Name Value -Value 'Allow'
  }
}

$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-driver')).FullName
$zip = Join-Path $fixture 'Scream4.0.zip'
Invoke-WebRequest -TimeoutSec 60 -MaximumRetryCount 4 -RetryIntervalSec 5 -Uri 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' -OutFile $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash
if ($hash -ne 'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520') { throw "Scream4.0.zip hash $hash" }
$scream = Join-Path $fixture 'Scream4.0'
Expand-Archive -Force $zip $scream
$driver = Join-Path $scream 'Install/driver/x64'
# To this computer as windows_silent_output.ps1 has it: multicast from three
# cards also goes to the container's network, and runners were lost with it.
$options = 'HKLM:\SYSTEM\CurrentControlSet\Services\Scream\Options'
New-Item -Force -Path $options | Out-Null
Set-ItemProperty -Path $options -Name UnicastIPv4 -Value '127.0.0.1'
Set-ItemProperty -Path $options -Name UnicastPort -Value 4010 -Type DWord
# The catalog signed again with a certificate this machine trusts, as windows_default_device.ps1 does.
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=AudioSync CI test driver' -CertStoreLocation Cert:\LocalMachine\My
$cer = Join-Path $fixture 'ci-driver.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
foreach ($store in 'Root', 'TrustedPublisher') { Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null }
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
& $signtool.FullName sign /fd SHA256 /sm /s My /sha1 $cert.Thumbprint (Join-Path $driver 'scream.cat')
if ($LASTEXITCODE -ne 0) { throw "signtool could not sign the Scream catalog (exit $LASTEXITCODE)" }
$inf = Join-Path $driver 'Scream.inf'
$code = Invoke-Bounded 120 'pnputil' @('/add-driver', "`"$inf`"", '/install')
Note "pnputil exit $code"
# windows_silent_output.ps1's devnode under its own enumerator: a ROOT card reads
# as virtual, and AudioSync would take a spare one as its stand-in.
$source = (Get-Content -Raw (Join-Path $PSScriptRoot 'windows_silent_output.ps1')) -replace "`r`n", "`n"
if ($source -notmatch '(?s)public static class NamedDevnode \{.*?\n\}\n') { throw 'no NamedDevnode class in windows_silent_output.ps1' }
Add-Type -TypeDefinition "using System;`nusing System.Runtime.InteropServices;`n$($Matches[0])"
if ($Rx) {
  $rxDir = Split-Path -Parent $Rx
  $image = 'mcr.microsoft.com/windows/nanoserver:ltsc2025'
  for ($try = 1; $try -le 4; $try++) {
    Start-Service docker -ErrorAction SilentlyContinue
    $code = Invoke-Bounded 120 'docker' 'pull', '-q', $image
    if ($code -eq 0) { break }
    Note "docker pull failed: $(Get-Content "$Work/bounded.err")"
    Start-Sleep -Seconds 10
  }
  if ($code -ne 0) { throw "the receiver's image could not be pulled (docker exit $code)" }
  $code = Invoke-Bounded 120 'docker' 'run', '-d', '--name', 'stranger-rx', '--isolation', 'process', '-v', "`"${rxDir}:C:\rx`"", '-i', $image, 'cmd'
  if ($code -ne 0) { throw "the receiver's container did not start (docker exit $code)" }
}

Note 'installing AudioSync'
$install = Start-Process -FilePath (Resolve-Path $Setup).Path -PassThru `
  -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', "/LOG=`"$Work\install.log`""
$null = $install.Handle
if (-not $install.WaitForExit(240000)) { throw 'the silent install did not end within 240 s' }
$exe = Join-Path $env:ProgramFiles 'AudioSync\audiosync.exe'
if ($install.ExitCode -ne 0 -or -not (Test-Path $exe)) { throw "install failed (exit $($install.ExitCode))" }
# After the install: one before it often lost its output to VB-CABLE's.
foreach ($card in 1..$Cards) {
  Note "Scream card ${card}: creating"
  $made = [NamedDevnode]::Create("AUDIOSYNCCI\SCREAM\000$card", (Join-Path $driver 'Scream.inf'))
  Note "Scream card ${card}: $made"
  if (-not (Wait-For { @(Get-Scream).Count -eq $card } 60)) { throw "$(@(Get-Scream).Count) Scream outputs after installing $card" }
}
Note "Scream enumerators: $(@(Get-Scream).Bus -join ', ')"
if (@(Get-Scream).Bus -contains 'ROOT') { throw 'a Scream output is still ROOT, listed as virtual' }
Get-PnpDevice -PresentOnly -Class MEDIA, AudioEndpoint -ErrorAction SilentlyContinue |
  Format-Table -AutoSize Status, Class, FriendlyName, InstanceId | Out-String -Width 200 | Tee-Object -FilePath "$Work/setup.txt" -Append

$ids = @(Get-Scream | Sort-Object Id | ForEach-Object Id)
if ($ids.Count -ne $Cards) { throw "$($ids.Count) Scream outputs after the install" }
if ($CableAsC) {
  $description = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'
  $cable = @(foreach ($key in Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render') {
      $read = Get-ItemProperty (Join-Path $key.PSPath 'Properties') -ErrorAction SilentlyContinue
      if ($key.GetValue('DeviceState') -eq 1 -and $read.$description -match '16 ?ch') { "{0.0.0.00000000}.$($key.PSChildName)" }
    })
  if ($cable.Count -ne 1) { throw "$($cable.Count) outputs of 16 channels after the install" }
  $cable = $cable[0]
}
$more = @(if ($NewRules) { '--new-rules' }; if ($OnlyReceiver) { '--only-receiver' }; if ($Cards -eq 3) { '--b'; $ids[1] }; if ($Cards -gt 1) { if ($SecondIsB) { '--b' } else { '--c' }; $ids[-1] }; if ($CableAsC) { '--c'; $cable }; if ($Update) { '--update-to'; $Update })
# One process per row, so one that hangs costs its own row only.
$failed = 0
foreach ($row in $Rows -split ',') {
  $with = @()
  if ($Rx) {
    # The restart ends the last row's receiver.
    $null = Invoke-Bounded 90 'docker' 'restart', '-t', '5', 'stranger-rx'
    $rxIp = (docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' stranger-rx).Trim()
    Note "row ${row}: stranger_rx in a container at $rxIp"
    $with = @('--receiver', "docker exec stranger-rx C:\rx\$(Split-Path -Leaf $Rx) $rxIp `"Stranger Receiver`"")
  }
  python -I -u (Join-Path $PSScriptRoot 'system_volume_proof.py') --a $ids[0] --app $exe --work $Work `
    --rows $row @with @more
  if ($LASTEXITCODE -ne 0) { $failed = 1 }
  # The music player outlives its row, as does the Chrome of one that hung: both would play into the next one.
  $null = Invoke-Bounded 30 'taskkill' '/F', '/IM', 'mpv.exe', '/IM', 'chrome.exe'
  if (-not (Wait-For { -not (Get-Process mpv, chrome -ErrorAction SilentlyContinue) } 20)) { throw "a player of row $row still runs" }
}
exit $failed
