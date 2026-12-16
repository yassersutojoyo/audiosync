# The Windows row of the multichannel fold (docs/PLATFORM_DIFFERENCES.md),
# run by .github/workflows/win-8ch-fold.yml on a clean runner: the Scream
# sound card (MS-PL, checked by hash, runner only) as the only output, set
# once to stereo and once to 7.1, and desktop/examples/fold_probe.exe playing
# a -6 dBFS tone while it captures the output's loopback as AudioSync did and
# as it does now (S492). Passes when what AudioSync gets on 7.1, the process
# loopback at the output's own channels after the core's fold, is within 1 dB
# of what it gets on stereo; the rows Windows folds are printed as before.
#
#   pwsh scripts/stranger/windows_8ch_fold.ps1 -Probe <fold_probe.exe> -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Probe,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$Probe = (Resolve-Path $Probe).Path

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

  // WAVEFORMATEXTENSIBLE at 48 kHz: 16-bit PCM for the device, 32-bit float for the mix.
  static IntPtr Extensible(ushort channels, uint mask, bool isFloat) {
    ushort bits = (ushort)(isFloat ? 32 : 16);
    ushort block = (ushort)(channels * bits / 8);
    var bytes = new byte[40];
    BitConverter.GetBytes((ushort)0xFFFE).CopyTo(bytes, 0);
    BitConverter.GetBytes(channels).CopyTo(bytes, 2);
    BitConverter.GetBytes(48000u).CopyTo(bytes, 4);
    BitConverter.GetBytes(48000u * block).CopyTo(bytes, 8);
    BitConverter.GetBytes(block).CopyTo(bytes, 12);
    BitConverter.GetBytes(bits).CopyTo(bytes, 14);
    BitConverter.GetBytes((ushort)22).CopyTo(bytes, 16);
    BitConverter.GetBytes(bits).CopyTo(bytes, 18);
    BitConverter.GetBytes(mask).CopyTo(bytes, 20);
    new Guid(isFloat ? "00000003-0000-0010-8000-00aa00389b71" : "00000001-0000-0010-8000-00aa00389b71").ToByteArray().CopyTo(bytes, 24);
    IntPtr p = Marshal.AllocHGlobal(40);
    Marshal.Copy(bytes, 0, p, 40);
    return p;
  }

  public static int SetFormat(string id, ushort channels, uint mask) {
    IntPtr device = Extensible(channels, mask, false), mix = Extensible(channels, mask, true);
    try { return ((IPolicyConfig)new PolicyConfigClass()).SetDeviceFormat(id, device, mix); }
    finally { Marshal.FreeHGlobal(device); Marshal.FreeHGlobal(mix); }
  }
}
'@

$summary = if ($env:GITHUB_STEP_SUMMARY) { $env:GITHUB_STEP_SUMMARY } else { Join-Path $Work 'summary.md' }
function Note([string] $Line) { "$(Get-Date -Format HH:mm:ss) $Line" | Tee-Object -FilePath "$Work/result.txt" -Append }
function Wait-For([scriptblock] $Test, [int] $Seconds) {
  for ($i = 0; $i -lt $Seconds; $i++) { if (& $Test) { return $true }; Start-Sleep -Seconds 1 }
  [bool](& $Test)
}

"## Multichannel fold on Windows" | Out-File -Append -Encoding utf8 $summary
$os = Get-CimInstance Win32_OperatingSystem
Note "os: $($os.Caption) build $($os.BuildNumber)"
foreach ($name in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service -Name $name -StartupType Automatic; Start-Service -Name $name }

$fixture = (New-Item -ItemType Directory -Force -Path (Join-Path ([IO.Path]::GetTempPath()) 'audiosync-ci-fold')).FullName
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

$levels = @{}
foreach ($layout in @(@{ Name = 'stereo'; Channels = 2; Mask = 0x3 }, @{ Name = '7.1'; Channels = 8; Mask = 0x63F })) {
  $hr = [Output]::SetFormat($id, $layout.Channels, $layout.Mask)
  if ($hr -ne 0) { throw ('SetDeviceFormat {0} gave 0x{1:X8}' -f $layout.Name, $hr) }
  Start-Sleep -Seconds 2
  $out = & $Probe 2>&1 | Out-String
  $code = $LASTEXITCODE
  foreach ($line in $out -split '\r?\n' | Where-Object { $_ }) { Note "$($layout.Name): $line" }
  if ($code -ne 0) { throw "fold_probe on $($layout.Name) failed" }
  if ($out -notmatch "MIX channels=$($layout.Channels) ") { throw "the output's mix format is not $($layout.Channels) channels" }
  foreach ($match in [regex]::Matches($out, 'LEVEL path=(\S+) channels=\d+ peaks_db=\S+ folded_db=(\S+)')) {
    $levels["$($layout.Name)/$($match.Groups[1].Value)"] = ($match.Groups[2].Value -split ',' | ForEach-Object { [double]$_ } | Measure-Object -Maximum).Maximum
  }
}
$failed = $false
foreach ($path in 'endpoint-stereo', 'process-stereo', 'process-native') {
  $wide = $levels["7.1/$path"]; $narrow = $levels["stereo/$path"]
  $gap = [math]::Abs($wide - $narrow)
  $ok = $gap -le 1.0
  if ($path -eq 'process-native' -and -not $ok) { $failed = $true }
  $line = '{0} WIN-8CH-FOLD {1}: louder of L and R after the fold, 7.1 {2:N2} dBFS, stereo {3:N2} dBFS, gap {4:N2} dB (limit 1 dB)' -f $(if ($path -ne 'process-native') { 'WINDOWS-FOLD' } elseif ($ok) { 'PASS' } else { 'FAIL' }), $path, $wide, $narrow, $gap
  Note $line
  "- $line" | Out-File -Append -Encoding utf8 $summary
}
if ($failed) { exit 1 }
