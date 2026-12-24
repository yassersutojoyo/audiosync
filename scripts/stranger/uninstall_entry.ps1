# Which sign-in entries an uninstall for all users takes, and what else it
# leaves of each account's registry. AudioSync belongs to the account
# "listener", which has no administrator rights; the uninstaller runs in the
# same session as the account "helper", which has. The account "absent" has an
# entry too and is not signed in.
#   pwsh scripts/stranger/uninstall_entry.ps1 -Setup <the installer> -Accounts <folder of the three accounts' xml files> -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Work,
  [Parameter(Mandatory)] [string] $Accounts
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs AudioSync and changes accounts: GitHub runners only' }
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$Setup = (Resolve-Path $Setup).Path
$result = Join-Path $Work 'result.txt'
$failed = 0
function Say([string] $What) { $What | Tee-Object -FilePath $result -Append }
function Check([bool] $Ok, [string] $What) {
  Say "$(if ($Ok) { 'ok' } else { 'FAIL' }): $What"
  if (-not $Ok) { $script:failed++ }
}

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class Keys {
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    static extern int RegCreateKeyExW(IntPtr root, string path, int reserved, string kind, int options, int access, IntPtr security, out IntPtr key, out int made);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    static extern int RegOpenKeyExW(IntPtr root, string path, int options, int access, out IntPtr key);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    static extern int RegSetValueExW(IntPtr key, string name, int reserved, int type, byte[] data, int size);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    static extern int RegRenameKey(IntPtr key, string path, string name);
    [DllImport("advapi32.dll")]
    static extern int RegCloseKey(IntPtr key);
    [DllImport("ntdll.dll")]
    static extern int NtDeleteKey(IntPtr key);

    static readonly IntPtr Users = new IntPtr(unchecked((int)0x80000003));
    static void Check(string what, int status) {
        if (status != 0) throw new Exception(what + ": 0x" + status.ToString("X8") + " " + new Win32Exception(status).Message);
    }

    public static void Rename(string path, string name) {
        IntPtr key;
        Check("open to rename", RegOpenKeyExW(Users, path, 0, 0xF003F, out key));
        try { Check("rename", RegRenameKey(key, null, name)); } finally { RegCloseKey(key); }
    }
    public static void Link(string path, string target) {
        IntPtr key; int made;
        Check("make a link", RegCreateKeyExW(Users, path, 0, null, 2, 0xF003F, IntPtr.Zero, out key, out made));
        try {
            byte[] data = Encoding.Unicode.GetBytes(target);
            Check("set its target", RegSetValueExW(key, "SymbolicLinkValue", 0, 6, data, data.Length));
        } finally { RegCloseKey(key); }
    }
    public static void Unlink(string path) {
        IntPtr key;
        Check("open the link", RegOpenKeyExW(Users, path, 8, 0xF003F, out key));
        try { Check("delete the link", NtDeleteKey(key)); } finally { RegCloseKey(key); }
    }
}
'@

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
function Invoke-As([pscredential] $Who, [string] $File, [string] $Arguments) {
  $p = Start-As $Who $File $Arguments
  if (-not $p.WaitForExit(60000)) { throw "'$File $Arguments' did not end" }
  $p.ExitCode
}
function Get-Sid([pscredential] $Who) { ([Security.Principal.NTAccount] $Who.UserName).Translate([Security.Principal.SecurityIdentifier]).Value }
function Get-Who([int] $Id) {
  $p = Get-Process -Id $Id -IncludeUserName -ErrorAction SilentlyContinue
  if ($p) { "$(($p.UserName -split '\\')[-1]) in session $($p.SessionId)" }
}
function Get-Entry([string] $Key, [string] $Name = 'AudioSync') { (Get-ItemProperty $Key -ErrorAction SilentlyContinue).$Name }

$listener, $helper, $absent = 'listener', 'helper', 'absent' | ForEach-Object { Import-Clixml (Join-Path $Accounts "$_.xml") }
$here = (Get-Process -Id $PID).SessionId
$dir = Join-Path $env:ProgramFiles 'AudioSync'
$exe = Join-Path $dir 'audiosync.exe'
$ours = "`"$exe`" --background"
$oursToo = "`"$exe`" --restore-at-sign-in"
$version = 'Software\Microsoft\Windows\CurrentVersion'
$ping = "$env:SystemRoot\System32\ping.exe"
$reg = "$env:SystemRoot\System32\reg.exe"
# Keeps the accounts' registry loaded, as for one that is signed in.
$null = Start-As $listener $ping '-n 3600 127.0.0.1'
$null = Start-As $helper $ping '-n 3600 127.0.0.1'
Start-Sleep -Seconds 5
$user = Get-Sid $listener
$run = "Registry::HKEY_USERS\$user\$version\Run"
$helperRun = "Registry::HKEY_USERS\$(Get-Sid $helper)\$version\Run"
$absentKey = "Registry::HKEY_USERS\$(Get-Sid $absent)"
$computer = 'HKLM:\SOFTWARE\AudioSync entry rows'

function Install {
  $install = Start-Process -FilePath $Setup -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS'
  if (-not $install.WaitForExit(240000) -or -not (Test-Path $exe)) { throw 'the install failed' }
}
function Uninstall {
  $from = Get-Date
  $by = ''
  # The runner's own policy says yes to the question Windows asks here.
  $null = Start-As $helper (Get-Process -Id $PID).Path "-NoProfile -Command `"Start-Process -Verb RunAs -FilePath '$dir\unins000.exe' -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART'`""
  do {
    Start-Sleep -Milliseconds 200
    $busy = @(Get-Process | Where-Object { $_.Name -match '^(unins|_unins|_iu)' })
    if ($busy -and -not $by) { $by = Get-Who $busy[0].Id }
  } while (($busy -or -not $by) -and ((Get-Date) - $from).TotalSeconds -lt 90)
  $seconds = [math]::Round(((Get-Date) - $from).TotalSeconds)
  $left = @(Get-Process audiosync -ErrorAction SilentlyContinue).Count
  Check (-not $busy -and $by -eq "helper in session $here") "the uninstaller ran as $by and ended after $seconds s"
  Check ($left -eq 0 -and -not (Test-Path $exe)) "the program is gone, copies left $left"
}
# The account's whole registry as text.
function Export-Account([string] $Name) {
  $to = Join-Path $Work "$Name.reg"
  & $reg export "HKU\$user" $to /y | Out-Null
  Get-Content $to
}
function Set-Entries {
  foreach ($key in $run, $helperRun) {
    if (-not (Test-Path $key)) { New-Item -Force $key | Out-Null }
    Set-ItemProperty $key AudioSync $ours
  }
  Set-ItemProperty $run 'AudioSync Restore Outputs' $oursToo
  Set-ItemProperty $run 'Another program' '"C:\Program Files\Another\another.exe" --background'
}
function Show-Entry([string] $Key, [string] $Name = 'AudioSync') { if (Get-Entry $Key $Name) { 'still there' } else { 'gone' } }

Say "this is session $here; administrators of the three: $(@(net localgroup Administrators | Where-Object { $_ -in 'listener', 'helper', 'absent' }) -join ', ')"
$quoted = $ours -replace '"', '\"'
Check ((Invoke-As $absent $reg "add HKCU\$version\Run /v AudioSync /d `"$quoted`" /f") -eq 0) 'the account that is not signed in has an entry'

foreach ($open in $false, $true) {
  Say "=== AudioSync is $(if ($open) { 'open' } else { 'closed' }), another administrator uninstalls"
  Install
  Set-Entries
  if ($open) {
    $app = Start-As $listener $exe '' $dir
    $null = $app.Handle
    Start-Sleep -Seconds 12
    Check (-not $app.HasExited -and (Get-Who $app.Id) -eq "listener in session $here") "AudioSync runs as $(Get-Who $app.Id)"
  }
  for ($i = 0; $i -lt 30 -and (Test-Path $absentKey); $i++) { Start-Sleep -Seconds 1 }
  Say "registry of the account that is not signed in: $(if (Test-Path $absentKey) { 'loaded' } else { 'not loaded' })"
  $before = Export-Account "open-$open-before"
  Uninstall
  $after = Export-Account "open-$open-after"
  if ($open) { Check ($app.HasExited -and $app.ExitCode -eq 0) "AudioSync quit by itself: $(if ($app.HasExited) { "exit $($app.ExitCode)" } else { 'still runs' })" }
  Check (-not (Get-Entry $run)) "Launch at Sign-In of the account that used AudioSync: $(Show-Entry $run)"
  Check (-not (Get-Entry $run 'AudioSync Restore Outputs')) "its entry that puts the outputs back: $(Show-Entry $run 'AudioSync Restore Outputs')"
  Check ([bool](Get-Entry $run 'Another program')) "another program's entry there: $(Show-Entry $run 'Another program')"
  Check (-not (Get-Entry $helperRun)) "Launch at Sign-In of the account that uninstalled: $(Show-Entry $helperRun)"
  $changes = @(Compare-Object $before $after | ForEach-Object { "$($_.SideIndicator) $($_.InputObject)" })
  Say "lines of the first account's registry that changed: $($changes.Count)"
  $changes | Select-Object -First 12 | ForEach-Object { Say "  $($_.Substring(0, [math]::Min(150, $_.Length)))" }
  if (-not $open) { Check (@($changes | Where-Object { $_ -notmatch '^<= "AudioSync' }).Count -eq 0) 'nothing else in its registry changed' }
}
Check ((Invoke-As $absent $reg "query HKCU\$version\Run /v AudioSync") -eq 0) 'the entry of the account that is not signed in is as it was'

Say "=== another program under AudioSync's name"
Install
Set-ItemProperty $run AudioSync '"C:\Program Files\Another\audiosync.exe" --background'
Uninstall
Check ((Get-Entry $run) -like '*Another*') 'it stays'
Remove-ItemProperty $run AudioSync -ErrorAction SilentlyContinue

# Whether a removal that doesn't look where it goes would have taken the entry.
function Remove-Plainly([string] $Sid, [string] $Other) {
  $plain = Start-Process $reg -NoNewWindow -Wait -PassThru -ArgumentList 'delete', "`"HKU\$Sid\$version\Run`"", '/v', 'AudioSync', '/f'
  Say "a plain removal through the list (exit $($plain.ExitCode)) $(if (Get-Entry $Other) { 'does not reach it' } else { 'takes it' })"
}

# The list is a link to another key, which holds AudioSync's own command.
foreach ($row in @(
    @{ Name = 'the list leads to another key of that account'; Path = "$version\Run"; Aside = 'RunAside'; At = "$version\RunAside" },
    @{ Name = 'the list leads to a key of the computer'; Path = "$version\Run"; Aside = 'RunAside' }
  )) {
  Say "=== $($row.Name)"
  Install
  $parent = Split-Path $row.Path
  [Keys]::Rename("$user\$($row.Path)", $row.Aside)
  if ($row.At) {
    $other = "Registry::HKEY_USERS\$user\$($row.At)"
    [Keys]::Link("$user\$($row.Path)", "\Registry\User\$user\$parent\$($row.Aside)")
  } else {
    $other = $computer
    New-Item -Force $computer | Out-Null
    [Keys]::Link("$user\$($row.Path)", '\Registry\Machine\SOFTWARE\AudioSync entry rows')
  }
  Set-ItemProperty $other AudioSync $ours
  $seen = try { (Get-ItemProperty $run -ErrorAction Stop).AudioSync } catch { "Windows refuses: $($_.Exception.Message)" }
  Say "the entry read through the list: $seen"
  Uninstall
  Check ((Get-Entry $other) -eq $ours) "the entry in the other key: $(Show-Entry $other)"
  Remove-Plainly $user $other
  [Keys]::Unlink("$user\$($row.Path)")
  [Keys]::Rename("$user\$parent\$($row.Aside)", (Split-Path -Leaf $row.Path))
  Remove-ItemProperty $run AudioSync -ErrorAction SilentlyContinue
}
# That key holds others Windows protects, so nobody can move it aside. An account
# made up here, loaded from a file with only the list, stands for one that could.
Say '=== the key above the list leads to another key of that account'
Install
$third = 'S-1-5-21-1000-2000-3000-1001'
$thirdKey = "Registry::HKEY_USERS\$third"
$made = 'HKCU:\Software\AudioSync entry rows'
New-Item -Force "$made\Software\Microsoft\Windows\VersionAside\Run" | Out-Null
& $reg save 'HKCU\Software\AudioSync entry rows' "$Work\third.hiv" /y | Out-Null
& $reg load "HKU\$third" "$Work\third.hiv" | Out-Null
$other = "$thirdKey\Software\Microsoft\Windows\VersionAside\Run"
Set-ItemProperty $other AudioSync $ours
[Keys]::Link("$third\$version", "\Registry\User\$third\Software\Microsoft\Windows\VersionAside")
Say "the entry read through the list: $(Get-Entry "$thirdKey\$version\Run")"
Uninstall
Check ((Get-Entry $other) -eq $ours) "the entry in the other key: $(Show-Entry $other)"
Remove-Plainly $third $other

Say '=== the same account with a list of its own'
Install
[Keys]::Unlink("$third\$version")
New-Item -Force "$thirdKey\$version\Run" | Out-Null
Set-ItemProperty "$thirdKey\$version\Run" AudioSync $ours
Uninstall
Check (-not (Get-Entry "$thirdKey\$version\Run")) "its entry: $(Show-Entry "$thirdKey\$version\Run")"
Say "$failed checks fail"
exit [int]($failed -gt 0)
