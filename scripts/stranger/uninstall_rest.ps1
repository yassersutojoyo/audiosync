# What an uninstall leaves behind on Windows: after an update of an install for
# all users, while something keeps starting AudioSync, and with an older
# audiosync.exe put into the folder. One PASS or FAIL line per check.
#   pwsh scripts/stranger/uninstall_rest.ps1 -Pkg <folder> -Work <folder>
# -Pkg holds AudioSync-Setup.exe, audiosync.exe, THIRD-PARTY-NOTICES.txt,
# uninstaller.bin when the build makes one, and update-rig.exe, the desktop
# tests with update_rig.rs in them. -Older is an audiosync.exe of an earlier
# version that knows two arguments of the uninstaller.
param(
  [Parameter(Mandatory)] [string] $Pkg,
  [Parameter(Mandatory)] [string] $Older,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs and uninstalls: GitHub runners only' }
$Pkg = (Resolve-Path $Pkg).Path
$Older = (Resolve-Path $Older).Path
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$result = Join-Path $Work 'result.txt'
$setup = Join-Path $Pkg 'AudioSync-Setup.exe'
$appsKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{85361868-5B14-4E92-80A1-E6C401069633}_is1'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$script:failed = 0
$script:keeper = $null
if (-not (Test-Path $runKey)) { New-Item -Path $runKey | Out-Null }
function Say([string] $What) { "$(Get-Date -Format HH:mm:ss) $What" | Tee-Object -FilePath $result -Append }
function Check([bool] $Ok, [string] $What) {
  Say "$(if ($Ok) { 'PASS' } else { 'FAIL' }) | $script:row | $What"
  if (-not $Ok) { $script:failed++ }
}

auditpol /set /subcategory:"{0CCE922B-69AE-11D9-BED3-505054503030}" /success:enable | Out-Null
$audit = New-Item -Force 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\Audit'
Set-ItemProperty $audit.PSPath ProcessCreationIncludeCmdLine_Enabled 1 -Type DWord

# A released file, checked against that release's SHA256SUMS.txt.
function Get-Released([string] $Version, [string] $File) {
  $into = (New-Item -ItemType Directory -Force -Path (Join-Path $env:RUNNER_TEMP "released-$Version")).FullName
  $base = "https://github.com/yassersutojoyo/audiosync/releases/download/v$Version"
  foreach ($name in $File, 'SHA256SUMS.txt') { Invoke-WebRequest -TimeoutSec 300 -Uri "$base/$name" -OutFile (Join-Path $into $name) }
  $path = Join-Path $into $File
  $sum = (Get-FileHash -Algorithm SHA256 $path).Hash
  if (-not (Select-String -Path (Join-Path $into 'SHA256SUMS.txt') -Pattern "^$sum\s+\*?$([regex]::Escape($File))$")) { throw "$File of $Version fails its checksum" }
  $path
}

function Install([string] $Setup, [string] $For) {
  $script:dir = if ($For -eq 'ALLUSERS') { Join-Path $env:ProgramFiles 'AudioSync' } else { Join-Path $env:LOCALAPPDATA 'Programs\AudioSync' }
  $script:exe = Join-Path $script:dir 'audiosync.exe'
  $script:apps = if ($For -eq 'ALLUSERS') { "HKLM:\$appsKey" } else { "HKCU:\$appsKey" }
  $p = Start-Process -FilePath $Setup -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/$For"
  $null = $p.Handle
  if (-not $p.WaitForExit(420000)) { throw 'the installer did not end' }
  if ($p.ExitCode -ne 0 -or -not (Test-Path $script:exe)) { throw "install failed (exit $($p.ExitCode))" }
  $entry = Get-ItemProperty $script:apps
  Say "$script:row | installed $((Get-Item $script:exe).VersionInfo.ProductVersion) $For; Apps shows $($entry.DisplayVersion), $($entry.EstimatedSize) KB"
}

function Uninstallers { Get-Process | Where-Object { $_.ProcessName -match '^(_?unins|_iu)' } }

# Runs the uninstaller for at most $Seconds and says which windows AudioSync
# opened meanwhile. One that waits on an open window is let go by ending it.
function Uninstall([int] $Seconds) {
  $from = Get-Date
  $windows = @()
  $null = Start-Process -FilePath (Join-Path $script:dir 'unins000.exe') -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
  do {
    Start-Sleep -Milliseconds 200
    $windows += Get-Process audiosync* -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | ForEach-Object { "$($_.Id): $($_.MainWindowTitle)" }
  } while (((Get-Date) - $from).TotalSeconds -lt $Seconds -and (Uninstallers))
  $took = [int]((Get-Date) - $from).TotalSeconds
  $ended = -not (Uninstallers)
  for ($i = 0; $i -lt 60 -and (Uninstallers); $i++) {
    Get-Process audiosync* -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1
  }
  $started = Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Security'; Id = 4688; StartTime = $from } | ForEach-Object {
    $f = @{}
    foreach ($field in ([xml]$_.ToXml()).Event.EventData.Data) { $f[$field.Name] = $field.'#text' }
    if ($f.ParentProcessName -match '\\(_?unins|_iu)[^\\]*$' -and $f.NewProcessName -notmatch '\\(_?unins|_iu)[^\\]*$') { "$(Split-Path -Leaf $f.NewProcessName) | $($f.CommandLine)" }
  } | Select-Object -Unique
  $started | ForEach-Object { Say "$script:row | the uninstaller started $($_.Substring(0, [math]::Min(150, $_.Length)))" }
  [pscustomobject]@{ Ended = $ended; Seconds = $took; Started = @($started); Windows = @($windows | Select-Object -Unique) }
}

function Check-Gone {
  Start-Sleep -Seconds 3
  $left = @(Get-Process audiosync* -ErrorAction SilentlyContinue)
  Check ($left.Count -eq 0) "no copy runs after the uninstall ($($left.Count))"
  $files = @(Get-ChildItem -Recurse -Force $script:dir -ErrorAction SilentlyContinue | ForEach-Object Name)
  Check (-not (Test-Path $script:dir)) "the install folder is gone ($($files -join ', '))"
  Check (-not (Test-Path $script:apps)) 'Settings > Apps lists it no more'
}

function Clear-Row {
  if ($script:keeper) { $script:keeper | Stop-Process -Force -ErrorAction SilentlyContinue; $script:keeper = $null }
  Get-Process audiosync* -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Seconds 1
  Remove-Item -Recurse -Force $script:dir, $script:apps -ErrorAction SilentlyContinue
  Remove-Item -Force "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk", "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk" -ErrorAction SilentlyContinue
}

function Row([string] $Name, [scriptblock] $Do) {
  $script:row = $Name
  try { & $Do } catch { Check $false "the row stopped: $($_.Exception.Message)" }
  Clear-Row
}

Row 'update for all users' {
  Install (Get-Released '0.9.4' 'AudioSync-Setup.exe') 'ALLUSERS'
  $unins = Join-Path $script:dir 'unins000.exe'
  $data = Join-Path $script:dir 'unins000.dat'
  $before = (Get-FileHash $data).Hash
  $program = (Get-FileHash $unins).Hash
  $icon = Test-Path "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk"
  $zip = Join-Path $env:RUNNER_TEMP 'update.zip'
  Remove-Item $zip -ErrorAction SilentlyContinue
  $files = 'audiosync.exe', 'THIRD-PARTY-NOTICES.txt', 'uninstaller.bin' | ForEach-Object { Join-Path $Pkg $_ } | Where-Object { Test-Path $_ }
  Compress-Archive -Path $files -DestinationPath $zip
  $env:RIG_ZIP = $zip
  $env:RIG_DIR = $script:dir
  $env:RIG_LOG = Join-Path $Work 'update.log'
  $env:RIG_VERSION = (Get-Item (Join-Path $Pkg 'audiosync.exe')).VersionInfo.ProductVersion
  $watch = [Diagnostics.Stopwatch]::StartNew()
  $said = & (Join-Path $Pkg 'update-rig.exe') updater::rig::updates_a_real_install --ignored --exact --nocapture 2>&1 | Out-String
  $code = $LASTEXITCODE
  Say "$script:row | the update took $([int]$watch.Elapsed.TotalSeconds) s"
  $said, $(if (Test-Path $env:RIG_LOG) { Get-Content $env:RIG_LOG }) | Out-File (Join-Path $Work 'update.txt')
  Check ($code -eq 0) 'the elevated copy says the update is installed'
  Check ((Get-FileHash $script:exe).Hash -eq (Get-FileHash (Join-Path $Pkg 'audiosync.exe')).Hash) 'the new audiosync.exe is in place'
  # The same Inno Setup writes the same program; what it does is in the data.
  Check ((Get-FileHash $data).Hash -ne $before) "the uninstaller's data is new"
  Say "$script:row | the uninstaller's program is $(if ((Get-FileHash $unins).Hash -eq $program) { 'the same' } else { 'another' })"
  $names = @(Get-ChildItem -Force $script:dir | ForEach-Object Name)
  Check (-not ($names -match '^(uninstaller|unins001|is-)')) "nothing of the update stays in the folder ($($names -join ', '))"
  $entry = Get-ItemProperty $script:apps
  Check ($entry.DisplayVersion -eq $env:RIG_VERSION -and $entry.UninstallString -like '*unins000.exe*') "Settings > Apps shows $($entry.DisplayVersion), $($entry.EstimatedSize) KB, $($entry.UninstallString)"
  Check ($icon -and (Test-Path "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk")) 'the Start menu entry is still there'
  $app = Start-Process -FilePath $script:exe -PassThru
  $null = $app.Handle
  Start-Sleep -Seconds 15
  Set-ItemProperty -Path $runKey -Name AudioSync -Value "`"$($script:exe)`" --background"
  Check (-not $app.HasExited) 'the app runs'
  $u = Uninstall 90
  Check $u.Ended "the uninstall ended by itself ($($u.Seconds) s)"
  Check (-not ($u.Started -match '^(powershell|cmd|taskkill)')) 'the uninstaller started no program of Windows'
  Check ($app.HasExited -and $app.ExitCode -eq 0) "the app quit when asked (exit $($app.ExitCode))"
  Check-Gone
  Check (-not (Test-Path "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\AudioSync.lnk")) 'the Start menu entry is gone'
  Check ($null -eq (Get-ItemProperty $runKey).AudioSync) 'the sign-in entry is gone'
}
Remove-ItemProperty -Path $runKey -Name AudioSync -ErrorAction SilentlyContinue

foreach ($for in 'ALLUSERS', 'CURRENTUSER') {
  Row "started again and again, $for" {
    Install $setup $for
    $keep = "while (`$true) { try { (Start-Process '$($script:exe)' -PassThru).WaitForExit() } catch { }; Start-Sleep -Milliseconds 100 }"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($keep))
    $script:keeper = Start-Process -FilePath (Get-Process -Id $PID).Path -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile', '-EncodedCommand', $encoded
    Start-Sleep -Seconds 15
    Set-ItemProperty -Path $runKey -Name AudioSync -Value "`"$($script:exe)`" --background"
    Check (@(Get-Process audiosync -ErrorAction SilentlyContinue).Count -gt 0) 'the app runs'
    $u = Uninstall 120
    Check $u.Ended "the uninstall ended by itself ($($u.Seconds) s)"
    Check-Gone
    Check ($null -eq (Get-ItemProperty $runKey).AudioSync) 'the sign-in entry is gone'
  }
  Remove-ItemProperty -Path $runKey -Name AudioSync -ErrorAction SilentlyContinue
}

Row 'an earlier version put into the folder, running' {
  Install $setup 'CURRENTUSER'
  Copy-Item -Force $Older $script:exe
  Say "$script:row | in the folder: $((Get-Item $script:exe).VersionInfo.ProductVersion)"
  $app = Start-Process -FilePath $script:exe -PassThru
  $null = $app.Handle
  Start-Sleep -Seconds 15
  Check (-not $app.HasExited) 'the app runs'
  $u = Uninstall 90
  Check $u.Ended "the uninstall ended by itself ($($u.Seconds) s)"
  Check ($app.HasExited -and $app.ExitCode -eq 0) "the app quit when asked (exit $($app.ExitCode))"
  Check-Gone
}

foreach ($version in '0.9.2', '0.9.4') {
  Row "$version put into the folder" {
    $zip = Get-Released $version "AudioSync-$version-windows-x64.zip"
    $old = Join-Path $env:RUNNER_TEMP "exe-$version"
    Expand-Archive -Force $zip $old
    Install $setup 'CURRENTUSER'
    Copy-Item -Force (Join-Path $old 'audiosync.exe') $script:exe
    Say "$script:row | in the folder: $((Get-Item $script:exe).VersionInfo.ProductVersion)"
    $u = Uninstall 45
    Check ($u.Windows.Count -eq 0) "AudioSync opened no window ($($u.Windows -join '; '))"
    Check $u.Ended "the uninstall ended by itself ($($u.Seconds) s)"
    Check-Gone
  }
}
Say "$script:failed checks failed"
exit [int]($script:failed -gt 0)
