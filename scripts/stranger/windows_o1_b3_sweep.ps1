# Run by .github/workflows/o1-b3-sweep.yml on a clean runner: the Scream sound
# card (MS-PL, checked by hash, runner only) as the only and default output,
# music on it, then the desktop test how_long_a_written_volume_takes_to_show,
# which times how long a volume AudioSync writes takes to show.
#
#   pwsh scripts/stranger/windows_o1_b3_sweep.ps1 -Tests <audiosync test exe> -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Tests,
  [Parameter(Mandatory)] [string] $Work,
  # idle or busy: power_loss_windows.py in place of the timing test.
  [string] $PowerLoss
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$Tests = (Resolve-Path $Tests).Path

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
class MMDeviceEnumeratorClass {}

[ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator {
  [PreserveSig] int EnumAudioEndpoints(int dataFlow, int stateMask, out IMMDeviceCollection devices);
}

[ComImport, Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceCollection {
  [PreserveSig] int GetCount(out uint count);
  [PreserveSig] int Item(uint index, out IMMDevice device);
}

[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice {
  [PreserveSig] int Activate(ref Guid iid, int context, IntPtr parameters, [MarshalAs(UnmanagedType.IUnknown)] out object face);
  [PreserveSig] int OpenPropertyStore(int access, out IntPtr store);
  [PreserveSig] int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
}

// Undocumented; the methods not called hold their vtable slots.
[ComImport, Guid("870AF99C-171D-4F9E-AF0D-E63DF40C2BC9")]
class PolicyConfigClass {}

[ComImport, Guid("F8679F50-850A-41CF-9C72-430F290290C8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPolicyConfig {
  [PreserveSig] int GetMixFormat();
  [PreserveSig] int GetDeviceFormat();
  [PreserveSig] int ResetDeviceFormat();
  [PreserveSig] int SetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr endpointFormat, IntPtr mixFormat);
  [PreserveSig] int GetProcessingPeriod();
  [PreserveSig] int SetProcessingPeriod();
  [PreserveSig] int GetShareMode();
  [PreserveSig] int SetShareMode();
  [PreserveSig] int GetPropertyValue();
  [PreserveSig] int SetPropertyValue();
  [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
}

public static class Output {
  public static string FirstRender() {
    var enumerator = (IMMDeviceEnumerator)new MMDeviceEnumeratorClass();
    IMMDeviceCollection devices;
    IMMDevice device;
    string id;
    if (enumerator.EnumAudioEndpoints(0, 1, out devices) != 0 || devices.Item(0, out device) != 0 || device.GetId(out id) != 0) return null;
    return id;
  }

  public static int MakeDefault(string id) {
    var policy = (IPolicyConfig)new PolicyConfigClass();
    for (int role = 0; role < 3; role++) {
      int hr = policy.SetDefaultEndpoint(id, role);
      if (hr != 0) return hr;
    }
    return 0;
  }
}
'@

$summary = if ($env:GITHUB_STEP_SUMMARY) { $env:GITHUB_STEP_SUMMARY } else { Join-Path $Work 'summary.md' }
function Note([string] $Line) { "$(Get-Date -Format HH:mm:ss) $Line" | Tee-Object -FilePath "$Work/result.txt" -Append }
function Wait-For([scriptblock] $Test, [int] $Seconds) {
  for ($i = 0; $i -lt $Seconds; $i++) { if (& $Test) { return $true }; Start-Sleep -Seconds 1 }
  [bool](& $Test)
}

"## How long a written volume takes to show, Windows" | Out-File -Append -Encoding utf8 $summary
$os = Get-CimInstance Win32_OperatingSystem
Note "os: $($os.Caption) build $($os.BuildNumber)"
foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service -Name $name -StartupType Automatic; Start-Service -Name $name }

$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-o1-b3')).FullName
$zip = Join-Path $fixture 'Scream4.0.zip'
Invoke-WebRequest -Uri 'https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip' -OutFile $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash
if ($hash -ne 'FA33E25F9A46C61E4E0CD83362C51C3D2A45C6FE4091AAD7507E240E40F1A520') { throw "Scream4.0.zip hash $hash" }
$scream = Join-Path $fixture 'Scream4.0'
Expand-Archive -Force $zip $scream
$driver = Join-Path $scream 'Install/driver/x64'
# The catalog signed again with a certificate this machine trusts, as windows_silent_output.ps1 does.
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=AudioSync CI test driver' -CertStoreLocation Cert:\LocalMachine\My
$cer = Join-Path $fixture 'ci-driver.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
foreach ($store in 'Root', 'TrustedPublisher') { Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null }
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
& $signtool.FullName sign /fd SHA256 /sm /s My /sha1 $cert.Thumbprint (Join-Path $driver 'scream.cat')
if ($LASTEXITCODE -ne 0) { throw "signtool could not sign the Scream catalog (exit $LASTEXITCODE)" }
pnputil /add-driver (Join-Path $driver 'Scream.inf') /install | Out-File -Append "$Work/env.txt"
& (Join-Path $scream 'Install/helpers/devcon-x64.exe') install (Join-Path $driver 'Scream.inf') '*Scream' | Out-File -Append "$Work/env.txt"
if (-not (Wait-For { [Output]::FirstRender() } 60)) { throw 'Scream gave no active output' }
$id = [Output]::FirstRender()
Note "output: $id"
$made = [Output]::MakeDefault($id)
if ($made -ne 0) { throw ('Scream could not be made the default output (0x{0:X8})' -f $made) }

$wav = Join-Path $fixture 'music.wav'
python -I -c "import math,struct,sys,wave; f=wave.open(sys.argv[1],'wb'); f.setnchannels(2); f.setsampwidth(2); f.setframerate(48000); f.writeframes(b''.join(struct.pack('<hh',s,s) for s in (int(8000*math.sin(2*math.pi*440*n/48000)) for n in range(48000)))); f.close()" $wav
$music = Start-Process -PassThru -WindowStyle Hidden powershell.exe -ArgumentList '-NoProfile', '-Command', "(New-Object Media.SoundPlayer '$wav').PlayLooping(); Start-Sleep -Seconds 5400"
Start-Sleep -Seconds 8
Note "music: process $($music.Id), running: $(-not $music.HasExited)"

if ($PowerLoss) {
  python (Join-Path $PSScriptRoot 'power_loss_windows.py') $Tests $PowerLoss $Work
  exit $LASTEXITCODE
}

$env:WRITE_TIMES_OUT = Join-Path $Work 'writes.csv'
$out = & $Tests 'how_long_a_written_volume_takes_to_show' --ignored --nocapture --test-threads=1 2>&1 | Out-String
$code = $LASTEXITCODE
Note "music still running: $(-not $music.HasExited)"
foreach ($line in $out -split '\r?\n' | Where-Object { $_ }) { Note $line }
foreach ($line in $out -split '\r?\n' | Where-Object { $_ -match '^(RESULT|HALF|OUTPUT|ERROR)' }) { "- $line" | Out-File -Append -Encoding utf8 $summary }
if ($code -ne 0) { exit 1 }
