# The folder rows of uninstall_levels.ps1 (-Part folders), which runs this in
# its own scope: what the uninstaller's restore writes in the data folder, whom
# the files belong to afterwards, and whether the default output goes back. A
# record in settings.json says that AudioSync moved the default from A to B.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

// Undocumented; only SetDefaultEndpoint is called, the other methods hold its vtable slots.
[ComImport, Guid("870AF99C-171D-4F9E-AF0D-E63DF40C2BC9")]
class PolicyConfigClass {}

[ComImport, Guid("F8679F50-850A-41CF-9C72-430F290290C8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPolicyConfig {
  [PreserveSig] int GetMixFormat();
  [PreserveSig] int GetDeviceFormat();
  [PreserveSig] int ResetDeviceFormat();
  [PreserveSig] int SetDeviceFormat();
  [PreserveSig] int GetProcessingPeriod();
  [PreserveSig] int SetProcessingPeriod();
  [PreserveSig] int GetShareMode();
  [PreserveSig] int SetShareMode();
  [PreserveSig] int GetPropertyValue();
  [PreserveSig] int SetPropertyValue();
  [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
}

public static class DefaultOutput {
  public static void Set(string id) {
    var policy = (IPolicyConfig)new PolicyConfigClass();
    for (int role = 0; role < 3; role++) Marshal.ThrowExceptionForHR(policy.SetDefaultEndpoint(id, role));
  }
}
'@

$account = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$administrators = 'BUILTIN\Administrators'
$shared = "$env:SystemDrive\ordinary"
New-Item -ItemType Directory -Force $shared | Out-Null
icacls $shared /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
Say "account $account, administrator $(([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators'))"

function Check([bool] $Ok, [string] $What) {
  Say "$(if ($Ok) { 'PASS' } else { 'FAIL' }) | $($script:row.Name) | $What"
  if (-not $Ok) { $script:failed++ }
}

# Runs a command line with the account's ordinary rights and returns what it says.
function Invoke-Ordinary([string] $Command) {
  $file, $out, $done = 'cmd', 'txt', 'done' | ForEach-Object { Join-Path $shared "command.$_" }
  Remove-Item $out, $done -ErrorAction SilentlyContinue
  Set-Content -Encoding ascii $file "@echo off", "($Command) > $out 2>&1", "echo done > $done"
  runas.exe /trustlevel:0x20000 "cmd /c $file" | Out-Null
  for ($i = 0; $i -lt 300 -and -not (Test-Path $done); $i++) { Start-Sleep -Milliseconds 200 }
  if (-not (Test-Path $done)) { throw 'the command with ordinary rights did not end' }
  Get-Content -Raw $out
}
$level = Invoke-Ordinary 'whoami /groups'
$medium = $level -match 'S-1-16-8192'
Say "a command with ordinary rights runs at medium integrity: $medium"
if (-not $medium) { $failed++ }

# Each file with its content, last write, owner and rights.
function Get-Files([string] $Folder) {
  Get-ChildItem -Recurse -Force -File $Folder | Sort-Object FullName | ForEach-Object {
    $acl = Get-Acl $_.FullName
    $rules = $acl.Access | ForEach-Object { "$($_.IdentityReference) $($_.AccessControlType) $($_.FileSystemRights)" } | Sort-Object
    [pscustomobject]@{
      Name = $_.Name; Content = (Get-FileHash $_.FullName).Hash.Substring(0, 12); Written = $_.LastWriteTimeUtc.ToString('o')
      Owner = $acl.Owner; Rights = $rules -join '; '
    }
  }
}

$own = $env:LOCALAPPDATA
$folderRows = @(
  @{ Name = 'a folder only administrators may write'; For = 'ALLUSERS'; Base = "$env:SystemDrive\administrators-only" },
  @{ Name = "the account's own folder"; For = 'ALLUSERS'; Base = $own; Owner = $account },
  @{ Name = "the account's own folder, files an administrator made"; For = 'ALLUSERS'; Base = $own; Owner = $administrators },
  @{ Name = "the account's own folder, uninstalled with ordinary rights"; For = 'CURRENTUSER'; Base = $own; Owner = $account; Ordinary = $true }
)
foreach ($row in $folderRows) {
  $script:row = $row
  Say "=== $($row.Name) ($($row.For))"
  Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force
  $dir = if ($row.For -eq 'ALLUSERS') { Join-Path $env:ProgramFiles 'AudioSync' } else { Join-Path $own 'Programs\AudioSync' }
  $data = Join-Path $row.Base 'AudioSync'
  Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
  Step 'install'
  $install = Start-Process -FilePath $Setup -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/$($row.For)"
  if (-not $install.WaitForExit(240000) -or -not (Test-Path (Join-Path $dir 'audiosync.exe'))) { throw 'the install failed' }

  New-Item -ItemType Directory -Force $data | Out-Null
  $settings = Join-Path $data 'settings.json'
  $kept = Join-Path $data 'silent-output-defaults.json'
  @{ version = 3; default_output = @{ console = $a; multimedia = $a; silent = $b } } | ConvertTo-Json | Set-Content -Encoding ascii $settings
  '{"install":1,"before":[null,null,null,null,null,null]}' | Set-Content -Encoding ascii $kept
  if ($row.Owner) {
    $settings, $kept | ForEach-Object { icacls $_ /setowner $row.Owner | Out-Null }
  } else {
    icacls $row.Base /inheritance:r /grant '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
    $refused = Invoke-Ordinary "echo x > $data\probe.txt"
    Check (-not (Test-Path "$data\probe.txt")) "the account may not write there ($("$refused".Trim()))"
  }
  [DefaultOutput]::Set($b)
  Start-Sleep -Seconds 2
  if ((Get-State).Default -ne 'B') { Say 'WEAK: B is not the default before the uninstall'; $failed++ }
  $before = @(Get-Files $data)
  $before | ForEach-Object { Say "before: $($_.Name) $($_.Content) $($_.Written), owner $($_.Owner), $($_.Rights)" }

  $watcher = [IO.FileSystemWatcher]::new($data)
  $watcher.NotifyFilter = 'FileName, DirectoryName, LastWrite, Security, Size'
  'Created', 'Changed', 'Renamed', 'Deleted' | ForEach-Object { Register-ObjectEvent $watcher $_ -SourceIdentifier "data-$_" }
  $watcher.EnableRaisingEvents = $true
  Step 'uninstall'
  $from = Get-Date
  $unins = Join-Path $dir 'unins000.exe'
  if ($row.Ordinary) {
    $null = Invoke-Ordinary "start /wait `"`" `"$unins`" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART"
  } else {
    $env:LOCALAPPDATA = $row.Base
    $null = Start-Process -FilePath $unins -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    $env:LOCALAPPDATA = $own
  }
  do {
    Start-Sleep -Milliseconds 300
    $busy = @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' })
  } while ($busy -and ((Get-Date) - $from).TotalSeconds -lt 90)
  Step 'uninstall ended'
  Check (-not $busy) 'the uninstall ended by itself'
  $busy | Stop-Process -Force -ErrorAction SilentlyContinue
  for ($i = 0; $i -lt 15 -and (Get-State).Default -ne 'A'; $i++) { Start-Sleep -Seconds 1 }
  $watcher.EnableRaisingEvents = $false
  Start-Sleep -Milliseconds 500
  $touched = @(Get-Event | Where-Object { $_.SourceIdentifier -like 'data-*' } | ForEach-Object { "$($_.SourceEventArgs.ChangeType) $($_.SourceEventArgs.Name)" } | Select-Object -Unique)
  Get-EventSubscriber | Where-Object { $_.SourceIdentifier -like 'data-*' } | Unregister-Event
  Get-Event | Where-Object { $_.SourceIdentifier -like 'data-*' } | Remove-Event
  $watcher.Dispose()
  $after = @(Get-Files $data)
  $after | ForEach-Object { Say "after: $($_.Name) $($_.Content) $($_.Written), owner $($_.Owner), $($_.Rights)" }
  Say "touched: $(if ($touched) { $touched -join ', ' } else { 'nothing' })"

  Check ((Get-State).Default -eq 'A') "the default output is back on A (now $((Get-State).Default))"
  Check (-not (Test-Path (Join-Path $dir 'audiosync.exe'))) 'the program is gone'
  if ($row.Owner) {
    $now = $after | Where-Object Name -eq 'settings.json'
    $was = $before | Where-Object Name -eq 'settings.json'
    Check ($null -eq (Get-Content -Raw $settings | ConvertFrom-Json).default_output) 'the record is gone from settings.json'
    Check ($after.Count -eq 1) "nothing else is left in the folder ($(@($after.Name) -join ', '))"
    Check ($now.Owner -eq $account) "settings.json belongs to the account ($($was.Owner) before, $($now.Owner) after)"
    Check ($now.Rights -eq $was.Rights) 'its rights are what they were'
    $null = Invoke-Ordinary "type $settings > nul && echo. >> $settings"
    Check ((Get-Item $settings).LastWriteTimeUtc.ToString('o') -ne $now.Written) 'the account can read and write it'
  } else {
    Check (-not $touched) 'nothing was written in the folder'
    Check (($after | Out-String) -eq ($before | Out-String)) 'its files are what they were'
  }
}
[DefaultOutput]::Set($a)
Say "$failed checks failed"
