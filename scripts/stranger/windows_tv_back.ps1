# The Windows half of .github/workflows/tv-back-proof.yml: one Scream sound
# card (MS-PL, checked by hash, runner only) that reads as the PC's own output,
# the fake TV and the fake AirPlay speaker in a Windows container each, and
# AudioSync put in by its installer; then tv_back_proof.py on the installed app.
#
#   pwsh scripts/stranger/windows_tv_back.ps1 -Setup <AudioSync-Setup.exe> -Work <folder> -Bin <folder with heard_cast.exe and stranger_rx.exe> [-Rows 1a,1b,2,3] [-Takes 3] [-ReportOnly]
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Work,
  [Parameter(Mandatory)] [string] $Bin,
  [string] $Rows = '1a,1b,2,3',
  [int] $Takes = 3,
  # The released version: its numbers, with no verdict.
  [switch] $ReportOnly
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this script installs a driver and changes volumes and the default output: CI runners only' }
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$Bin = (Resolve-Path $Bin).Path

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

$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-driver')).FullName
$zip = Join-Path $fixture 'Scream4.0.zip'
Invoke-WebRequest -TimeoutSec 60 -MaximumRetryCount 4 -RetryIntervalSec 5 -Uri 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' -OutFile $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash
if ($hash -ne 'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520') { throw "Scream4.0.zip hash $hash" }
$scream = Join-Path $fixture 'Scream4.0'
Expand-Archive -Force $zip $scream
$driver = Join-Path $scream 'Install/driver/x64'
# To this computer, not multicast, which would also go to the containers' network.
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

$image = 'mcr.microsoft.com/windows/nanoserver:ltsc2025'
for ($try = 1; $try -le 4; $try++) {
  Start-Service docker -ErrorAction SilentlyContinue
  $code = Invoke-Bounded 120 'docker' 'pull', '-q', $image
  if ($code -eq 0) { break }
  Note "docker pull failed: $(Get-Content "$Work/bounded.err")"
  Start-Sleep -Seconds 10
}
if ($code -ne 0) { throw "the receivers' image could not be pulled (docker exit $code)" }
$at = @{}
foreach ($name in 'rig-tv', 'rig-speaker') {
  $code = Invoke-Bounded 120 'docker' 'run', '-d', '--name', $name, '--isolation', 'process', '-v', "`"${Bin}:C:\rx`"", '-i', $image, 'cmd'
  if ($code -ne 0) { throw "the container of $name did not start (docker exit $code)" }
  $at[$name] = (docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' $name).Trim()
  Note "$name is at $($at[$name])"
}

Note 'installing AudioSync'
$install = Start-Process -FilePath (Resolve-Path $Setup).Path -PassThru `
  -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', "/LOG=`"$Work\install.log`""
$null = $install.Handle
if (-not $install.WaitForExit(240000)) { throw 'the silent install did not end within 240 s' }
$exe = Join-Path $env:ProgramFiles 'AudioSync\audiosync.exe'
if ($install.ExitCode -ne 0 -or -not (Test-Path $exe)) { throw "install failed (exit $($install.ExitCode))" }
# After the install: one before it often lost its output to VB-CABLE's.
$made = [NamedDevnode]::Create('AUDIOSYNCCI\SCREAM\0001', (Join-Path $driver 'Scream.inf'))
Note "Scream card: $made"
if (-not (Wait-For { @(Get-Scream).Count -eq 1 } 60)) { throw "$(@(Get-Scream).Count) Scream outputs after the install" }
if (@(Get-Scream).Bus -contains 'ROOT') { throw 'the Scream output is still ROOT, listed as virtual' }
$computer = @(Get-Scream)[0].Id

$more = @(if ($ReportOnly) { '--report-only' })
python -I -u (Join-Path $PSScriptRoot 'tv_back_proof.py') --a $computer --app $exe --work $Work --rows $Rows --takes $Takes @more `
  --tv "docker exec -i -e GITHUB_ACTIONS=true rig-tv C:\rx\heard_cast.exe $($at['rig-tv'])" --tv-address $at['rig-tv'] `
  --receiver "docker exec rig-speaker C:\rx\stranger_rx.exe $($at['rig-speaker']) `"Stranger Receiver`""
exit $LASTEXITCODE
