# Which sign-in entries an uninstall for all users takes, and what else it
# leaves of each account's registry. AudioSync belongs to the account
# "listener", which has no administrator rights; the uninstaller runs in the
# same session as the account "helper", which has. The rows with the account
# "absent" and with links were measured in runs 51499967207 and 51503317802.
#   pwsh scripts/stranger/uninstall_entry.ps1 -Setup <the installer> -Older <0.9.5's> -Accounts <folder of the accounts' xml files> -Work <folder>
param(
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $Older,
  [Parameter(Mandatory)] [string] $Work,
  [Parameter(Mandatory)] [string] $Accounts
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs AudioSync and changes accounts: GitHub runners only' }
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$Setup = (Resolve-Path $Setup).Path
$Older = (Resolve-Path $Older).Path
$result = Join-Path $Work 'result.txt'
$failed = 0
function Say([string] $What) { $What | Tee-Object -FilePath $result -Append }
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
function Get-Who([int] $Id) {
  $p = Get-Process -Id $Id -IncludeUserName -ErrorAction SilentlyContinue
  if ($p) { "$(($p.UserName -split '\\')[-1]) in session $($p.SessionId)" }
}
function Get-Entry([string] $Key, [string] $Name = 'AudioSync') { (Get-ItemProperty $Key -ErrorAction SilentlyContinue).$Name }

$listener, $helper = 'listener', 'helper' | ForEach-Object { Import-Clixml (Join-Path $Accounts "$_.xml") }
$here = (Get-Process -Id $PID).SessionId
$pwsh = (Get-Process -Id $PID).Path
$dir = Join-Path $env:ProgramFiles 'AudioSync'
$exe = Join-Path $dir 'audiosync.exe'
$ours = "`"$exe`" --background"
$oursToo = "`"$exe`" --restore-at-sign-in"
$version = 'Software\Microsoft\Windows\CurrentVersion'
$ping = "$env:SystemRoot\System32\ping.exe"
# Keeps the accounts' registry loaded, as for one that is signed in.
$null = Start-As $listener $ping '-n 3600 127.0.0.1'
$null = Start-As $helper $ping '-n 3600 127.0.0.1'
Start-Sleep -Seconds 5
$user = Get-Sid $listener
$run = "Registry::HKEY_USERS\$user\$version\Run"
$helperRun = "Registry::HKEY_USERS\$(Get-Sid $helper)\$version\Run"

function Install([string] $From = $Setup) {
  $install = Start-Process -FilePath $From -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS'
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
function Set-Entries {
  foreach ($key in $run, $helperRun) {
    if (-not (Test-Path $key)) { New-Item -Force $key | Out-Null }
    Set-ItemProperty $key AudioSync $ours
  }
  Set-ItemProperty $run 'AudioSync Restore Outputs' $oursToo
  Set-ItemProperty $run 'Another program' '"C:\Program Files\Another\another.exe" --background'
}
function Show-Entry([string] $Key, [string] $Name = 'AudioSync') { if (Get-Entry $Key $Name) { 'still there' } else { 'gone' } }

Say "this is session $here; administrators of the two: $(@(net localgroup Administrators | Where-Object { $_ -in 'listener', 'helper' }) -join ', ')"

Say "=== the entry as an update's restart wrote it"
Install
Copy-Item $exe (Join-Path $Work 'program.bin')
Set-Entries
foreach ($key in $run, $helperRun) { Set-ItemProperty $key AudioSync "`"\\?\$exe`" --background" }
Say "the entry: $(Get-Entry $run)"
Uninstall
Check (-not (Get-Entry $run)) "Launch at Sign-In of the account that used AudioSync: $(Show-Entry $run)"
Check (-not (Get-Entry $helperRun)) "Launch at Sign-In of the account that uninstalled: $(Show-Entry $helperRun)"
Check ([bool](Get-Entry $run 'Another program')) "another program's entry there: $(Show-Entry $run 'Another program')"

Say '=== restores without an uninstall, as an administrator'
Install
Set-Entries
foreach ($argument in '--restore-at-sign-in', '--restore-outputs') {
  $outer = Start-As $helper $pwsh "-NoProfile -Command `"exit (Start-Process -Verb RunAs -Wait -PassThru -FilePath '$exe' -ArgumentList '$argument').ExitCode`""
  if (-not $outer.WaitForExit(60000)) { throw "$argument did not end" }
  Check ([bool](Get-Entry $run)) "$argument, exit $($outer.ExitCode): Launch at Sign-In of the other account $(Show-Entry $run), of its own $(Show-Entry $helperRun)"
}
Uninstall

Say "=== 0.9.5's uninstaller, with this version put in by an update"
Install $Older
Say "installed: $((Get-Item $exe).VersionInfo.ProductVersion)"
Copy-Item -Force (Join-Path $Work 'program.bin') $exe
Say "after the update: $((Get-Item $exe).VersionInfo.ProductVersion)"
Set-Entries
Uninstall
Check (-not (Get-Entry $run)) "Launch at Sign-In of the account that used AudioSync: $(Show-Entry $run)"
Check (-not (Get-Entry $run 'AudioSync Restore Outputs')) "its entry that puts the outputs back: $(Show-Entry $run 'AudioSync Restore Outputs')"
Check (-not (Get-Entry $helperRun)) "Launch at Sign-In of the account that uninstalled: $(Show-Entry $helperRun)"
Check ([bool](Get-Entry $run 'Another program')) "another program's entry there: $(Show-Entry $run 'Another program')"
Say "$failed checks fail"
exit [int]($failed -gt 0)
