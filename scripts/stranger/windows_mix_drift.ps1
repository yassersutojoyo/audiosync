# The Windows half of .github/workflows/mix-drift.yml: two sound cards of
# different drivers, Scream (MS-PL) and VB-CABLE (donationware), and the player
# mpv (GPL-2.0-or-later), each checked by hash and put on the runner only, never
# bundled or vendored; then mix_drift.rs, built into AudioSync's own tests, plays
# mpv and the Chrome the image has, and mix_drift.py reads its log.
#
#   pwsh scripts/stranger/windows_mix_drift.ps1 -Tests desktop-tests.exe -Outputs 1|2 -Minutes 61 -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Tests,
  [Parameter(Mandatory)] [ValidateSet(1, 2)] [int] $Outputs,
  [Parameter(Mandatory)] [double] $Minutes,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this script installs drivers and plays sound: CI runners only' }
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path $env:RUNNER_TEMP 'mix-drift')).FullName

function Get-Checked([string] $Url, [string] $Sha256) {
  $file = Join-Path $fixture (Split-Path -Leaf $Url)
  Invoke-WebRequest -TimeoutSec 60 -MaximumRetryCount 4 -RetryIntervalSec 5 -Uri $Url -OutFile $file
  $hash = (Get-FileHash -Algorithm SHA256 $file).Hash
  if ($hash -ne $Sha256) { throw "$file hash $hash" }
  $into = Join-Path $fixture ([IO.Path]::GetFileNameWithoutExtension($file))
  7z x -y "-o$into" $file | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "7z could not unpack $file (exit $LASTEXITCODE)" }
  $into
}
# The sound cards of the active outputs.
function Get-Cards {
  $adapter = '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
  Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render' | Where-Object { $_.GetValue('DeviceState') -eq 1 } |
    ForEach-Object { (Get-ItemProperty (Join-Path $_.PSPath 'Properties')).$adapter } | Sort-Object -Unique
}

$os = Get-CimInstance Win32_OperatingSystem
"os: $($os.Caption) build $($os.BuildNumber)"
foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service -Name $name -StartupType Automatic; Start-Service -Name $name }

$scream = Get-Checked 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' `
  'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520'
$devcon = Join-Path $scream 'Install/helpers/devcon-x64.exe'
$driver = Join-Path $scream 'Install/driver/x64'
# To this computer only, as windows_silent_output.ps1 has it: its multicast fills the runner's network.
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
pnputil /add-driver (Join-Path $driver 'Scream.inf') /install
& $devcon install (Join-Path $driver 'Scream.inf') '*Scream'

$cable = Get-Checked 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip' `
  'BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90'
$signer = (Get-AuthenticodeSignature (Join-Path $cable 'vbaudio_cable64_win10.cat')).SignerCertificate
if ($signer) {
  $vbCer = Join-Path $fixture 'vbcable.cer'
  [IO.File]::WriteAllBytes($vbCer, $signer.Export('Cert'))
  Import-Certificate -FilePath $vbCer -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null
}
pnputil /add-driver (Join-Path $cable 'vbMmeCable64_win10.inf') /install
& $devcon install (Join-Path $cable 'vbMmeCable64_win10.inf') 'VBAudioVACWDM'
for ($i = 0; $i -lt 60 -and @(Get-Cards).Count -lt 2; $i++) { Start-Sleep -Seconds 1 }
"sound cards: $(@(Get-Cards) -join ', ')"
if (@(Get-Cards).Count -lt 2) { throw 'two sound cards are needed' }

$player = Get-Checked 'https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261210/mpv-x86_64-20261210-git-afd386480c.7z' `
  'F91B579ECBBF620C7DCD4DE100E5A79589FB5EA224E9D2E95C78C792D5EEA63A'
$env:MIX_DRIFT_MPV = (Get-ChildItem $player -Recurse -Filter 'mpv.exe' | Select-Object -First 1).FullName
$env:MIX_DRIFT_CHROME = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
"chrome: $((Get-Item $env:MIX_DRIFT_CHROME).VersionInfo.ProductVersion)"

$env:MIX_DRIFT_OUTPUTS = $Outputs
$env:MIX_DRIFT_MINUTES = $Minutes
$env:MIX_DRIFT_WORK = $Work
& $Tests mix_drift::two_apps --ignored --nocapture
$played = $LASTEXITCODE
python -I (Join-Path $PSScriptRoot 'mix_drift.py') (Join-Path $Work 'drift.log') | Tee-Object -FilePath (Join-Path $Work 'result.txt')
$code = $LASTEXITCODE
"## Two apps on $Outputs output(s)" | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY
Get-Content (Join-Path $Work 'result.txt') | ForEach-Object { "- $_" } | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY
if ($played -ne 0) { throw "the measurement ended early (exit $played)" }
exit $code
