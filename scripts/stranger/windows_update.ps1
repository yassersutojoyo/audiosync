# The in-app update of an install for everyone (spec S457), run by a manual run
# of .github/workflows/stranger.yml: AudioSync-Setup.exe installs for all users,
# then a new administrator account starts the app, without admin rights as on a
# home PC, and presses Install Update twice. First Windows asks as a home PC's
# does: the question must show, and ending it must leave the old version. Then
# Windows approves on its own, since no script can press Yes there, and Restart
# Now must end on the version the app offered. The app itself downloads that
# version, the latest release, and checks its signature.
# results.txt holds one PASS or FAIL line per check.
#
# With -Released, a folder with the released 0.9.3.exe and 0.9.4.exe, it measures
# those versions instead. They install only a download signed with the release
# key, so none can be offered a build of this branch. 0.9.3 is offered the
# released 0.9.4, installed for the account only (forme) and for everyone
# (refused-0.9.3). 0.9.4 gets the same offer once its version number is changed to
# 0.9.3 (refused-0.9.4). Last, -Setup is started by hand while the untouched
# 0.9.4 for everyone runs, and its wizard is clicked through (byhand).
#
#   pwsh scripts/stranger/windows_update.ps1 -Setup <AudioSync-Setup.exe> -Work <folder> [-Released <folder>]
param(
  [Parameter(Mandatory, ParameterSetName = 'Run')] [string] $Setup,
  [Parameter(ParameterSetName = 'Run')] [string] $Released,
  # The part the new account runs, started by the rest of this script.
  [Parameter(Mandatory, ParameterSetName = 'Drive')] [ValidateSet('ask', 'install', 'forme', 'refused-0.9.3', 'refused-0.9.4', 'byhand')] [string] $Drive,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$results = Join-Path $Work 'results.txt'
$dir = Join-Path $env:ProgramFiles 'AudioSync'
$exe = Join-Path $dir 'audiosync.exe'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$Invoke = [System.Windows.Automation.InvokePattern]::Pattern
$Any = [System.Windows.Automation.Condition]::TrueCondition
$script:failed = 0

function Record([bool] $Ok, [string] $What) {
  Add-Content $results "$(if ($Ok) { 'PASS' } else { 'FAIL' }) | $What"
  if (-not $Ok) { $script:failed++ }
}

# What $Test returns once it returns something, or nothing after $Seconds.
function Wait-For([scriptblock] $Test, [int] $Seconds) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  do {
    # An element can go away while it is read.
    try { $found = & $Test } catch { $found = $null }
    if ($found) { return $found }
    Start-Sleep -Milliseconds 250
  } while ((Get-Date) -lt $deadline)
}

function Save-Screen([string] $Name) {
  try {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $shot = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    [System.Drawing.Graphics]::FromImage($shot).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $shot.Save((Join-Path $Work "$Name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
  } catch { Add-Content $results "note | no picture $Name ($($_.Exception.Message))" }
}

if ($Drive) {
  Add-Type -Namespace Native -Name Window -MemberDefinition '[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);'
  $log = Join-Path $env:TEMP 'audiosync-debug.log'
  $settings = Join-Path $env:LOCALAPPDATA 'AudioSync\settings.json'
  $swapEnded = 'updater: the elevated swap ended'

  function Get-Elements {
    $mine = New-Object System.Windows.Automation.PropertyCondition($A::ProcessIdProperty, $script:app.Id)
    foreach ($window in $A::RootElement.FindAll($Scope::Children, $mine)) {
      if ([Native.Window]::IsWindowVisible([IntPtr]$window.Current.NativeWindowHandle)) {
        $window.FindAll($Scope::Descendants, $Any)
      }
    }
  }

  function Find-Button([string] $Name) {
    $pattern = $null
    Get-Elements | Where-Object { $_.Current.Name -eq $Name -and $_.TryGetCurrentPattern($Invoke, [ref]$pattern) } |
      Select-Object -First 1
  }

  function Press([string] $Name) {
    $button = Wait-For { Find-Button $Name } 90
    if (-not $button) { throw "the app shows no '$Name' button" }
    # Invoke can report an error after the click landed; what follows checks the effect.
    try { $button.GetCurrentPattern($Invoke).Invoke() } catch { "invoke '$Name': $($_.Exception.Message)" }
  }

  # The copies of AudioSync on this PC, how often Windows lists it, and whether
  # the theme and the preset written before the update are still there.
  function Record-Install {
    $copies = @((Join-Path $env:ProgramFiles 'AudioSync'), (Join-Path $env:LOCALAPPDATA 'Programs\AudioSync') |
      Where-Object { Test-Path (Join-Path $_ 'audiosync.exe') })
    $lists = 'HKLM:\SOFTWARE', 'HKLM:\SOFTWARE\WOW6432Node', 'HKCU:\SOFTWARE' |
      ForEach-Object { "$_\Microsoft\Windows\CurrentVersion\Uninstall\*" }
    $listed = @(Get-ItemProperty $lists -ErrorAction SilentlyContinue | Where-Object DisplayName -like 'AudioSync*')
    Record ($copies.Count -eq 1 -and $copies[0] -eq $dir -and $listed.Count -eq 1) `
      "${Drive}: one copy, listed once by Windows (copies: $($copies -join ', '); listed as: $($listed.DisplayVersion -join ', '))"
    $kept = Get-Content -Raw $settings
    Record ($kept -match '"appearance":\s*"dark"' -and $kept -match '"Kept"') "${Drive}: the settings are kept"
  }

  function Exit-Drive {
    if (Test-Path $log) { Copy-Item $log (Join-Path $Work "audiosync-debug-$Drive.log") }
    Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    exit $script:failed
  }

  Start-Transcript (Join-Path $Work "drive-$Drive.txt") | Out-Null
  try {
    "account $env:USERNAME, its data in $env:LOCALAPPDATA"
    $me = New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())
    Record (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) "${Drive}: the app starts without admin rights"
    # A stored check would put the next one off for a day.
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue (Join-Path $env:LOCALAPPDATA 'AudioSync'), $log
    if ($Drive -notin 'ask', 'install') {
      New-Item -ItemType Directory (Split-Path $settings) | Out-Null
      Set-Content -Encoding ascii $settings ('{"version":3,"appearance":"dark","speaker_presets_migrated":true,"speaker_presets":[' +
        '{"id":"kept","name":"Kept","members":[{"key":"lc:absent","volume":0.5}],"zones":[],"master_volume":50,' +
        '"gains_db":[0,0,0,0,0,0,0,0,0,0],"reference_member":true}]}')
    }
    if ($Drive -eq 'forme') {
      $dir = Join-Path $env:LOCALAPPDATA 'Programs\AudioSync'
      $exe = Join-Path $dir 'audiosync.exe'
      Start-Process (Join-Path $Work '0.9.3.exe') -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER'
    }
    if ($Drive -eq 'byhand') {
      # What the app writes when Launch at Sign-In is switched on (launch_at_login.rs).
      $run = 'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
      if (-not (Test-Path $run)) { New-Item $run | Out-Null }
      $atSignIn = "`"$exe`" --background"
      New-ItemProperty $run 'AudioSync' -Value $atSignIn | Out-Null
    }
    $env:AUDIOSYNC_DEBUG = '1'
    $script:app = Start-Process -FilePath $exe -WorkingDirectory $dir -PassThru

    if ($Drive -eq 'byhand') {
      if (-not (Wait-For { Get-Elements } 60)) { throw 'the app shows no window' }
      Save-Screen 'byhand-0-before'
      $file = Join-Path $Work 'AudioSync-Setup.exe'
      $new = (Get-Item $file).VersionInfo.ProductVersion.Trim()
      $wizard = Start-Process $file -PassThru
      if (-not $wizard.WaitForExit(300000)) { throw 'Setup did not end within 5 minutes' }
      $script:app = Wait-For { Get-Process audiosync | Where-Object Id -ne $script:app.Id | Select-Object -First 1 } 60
      if (-not $script:app) { throw 'AudioSync does not run after Setup' }
      $shown = [bool](Wait-For { Get-Elements } 60)
      Save-Screen 'byhand-9-after'
      $runs = $script:app.MainModule.FileVersionInfo.ProductVersion
      Record ($shown -and $script:app.Path -eq $exe -and $runs -eq $new) "byhand: Setup $new opens $runs from $($script:app.Path), its window shows: $shown"
      Record-Install
      $kept = (Get-ItemProperty $run).AudioSync
      # Windows marks an entry it doesn't start by an odd first byte.
      $mark = (Get-ItemProperty 'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run' -ErrorAction SilentlyContinue).AudioSync
      Record ($kept -eq $atSignIn -and -not ($mark -and ($mark[0] -band 1))) "byhand: Launch at Sign-In is as it was: $kept, now $((Get-Item $exe).VersionInfo.ProductVersion)"
      Exit-Drive
    }

    $offer = 'AudioSync (\S+) is available\. You have (\S+)\.'
    $notice = Wait-For { Get-Elements | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match $offer } | Select-Object -First 1 } 120
    if (-not ($notice -match $offer)) { throw 'the app offers no update' }
    $new, $old = $Matches[1], $Matches[2]
    Record ((Get-Item $exe).VersionInfo.ProductVersion -eq $old) "${Drive}: $old is installed and the app offers $new"
    Save-Screen "$Drive-1-offer"
    Press 'Install Update'
    # Longer than the 2 minutes Windows' question stays open.
    $ended = Wait-For {
      $line = (Select-String -Path $log -SimpleMatch $swapEnded | Select-Object -Last 1).Line
      if ($line) { $line }
      elseif (Find-Button 'Open Release Page') { 'the app only offers the release page' }
      elseif (Find-Button 'Restart Now') { 'installed without admin rights' }
    } 300
    Start-Sleep -Seconds 2
    Save-Screen "$Drive-2-after-install-update"
    Add-Content $results "note | ${Drive}: after Install Update: $ended"

    if ($Drive -like 'refused-*') {
      $says = Get-Elements | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match 'release page\.' } | Select-Object -First 1
      $still = (Get-Item $exe).VersionInfo.ProductVersion
      Record ($says -and (Find-Button 'Open Release Page') -and $still -eq $old -and -not $script:app.HasExited) `
        "${Drive}: nothing is installed, the old version runs on, and the app says: $($says -replace '\s+', ' ')"
      Record-Install
    }

    if ($Drive -in 'install', 'forme') {
      if ($Drive -eq 'install') { Record ($ended -like "*$swapEnded (Ok(*") 'install: the app ran its copy with admin rights' }
      Press 'Restart Now'
      $next = Wait-For { if ($script:app.HasExited) { Get-Process audiosync | Sort-Object StartTime | Select-Object -First 1 } } 60
      if (-not $next) { throw 'no new copy runs after Restart Now' }
      Start-Sleep -Seconds 10
      Save-Screen "$Drive-3-restarted"
      $runs = if ($next.HasExited) { 'nothing' } else { $next.MainModule.FileVersionInfo.ProductVersion }
      Record ($runs -eq $new) "${Drive}: after Restart Now $runs runs, $new was offered"
    }

    if ($Drive -eq 'forme') {
      Record-Install
      Start-Process (Join-Path $dir 'unins000.exe') -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
      if (-not (Wait-For { -not (Test-Path $exe) } 60)) { throw 'the uninstall left audiosync.exe' }
    }
  } catch {
    Record $false "${Drive}: $($_.Exception.Message)"
    Save-Screen "$Drive-failed"
  }
  Exit-Drive
}

if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this adds an account and changes how Windows asks: GitHub runners only' }
$policy = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
if ((Get-ItemProperty $policy).EnableLUA -ne 1) { throw 'not measured: this runner has UAC off, so Windows asks nobody' }

function Install-ForEveryone([string] $File) {
  $install = Start-Process -FilePath $File -Wait -PassThru `
    -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', "/LOG=`"$Work\install-$((Get-Item $File).BaseName).log`""
  if ($install.ExitCode -ne 0 -or -not (Test-Path $exe)) { throw "install failed (exit $($install.ExitCode))" }
}

# The runner's own account always has admin rights. A second administrator gets
# UAC's ordinary token; its password is made here and never printed.
$account = 'update-check'
$password = "Aa1!$([guid]::NewGuid().ToString('N').Substring(0, 10))"
net user $account $password /add | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'the test account could not be made' }
net localgroup Administrators $account /add | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'the test account is no administrator' }
icacls $Work /grant "${account}:(OI)(CI)M" | Out-Null
$copy = Join-Path $Work 'windows_update.ps1'
Copy-Item $PSCommandPath $copy

function Start-Drive([string] $Part) {
  $start = New-Object System.Diagnostics.ProcessStartInfo (Get-Process -Id $PID).Path
  $start.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$copy`" -Drive $Part -Work `"$Work`""
  $start.UserName = $account
  $start.Domain = $env:COMPUTERNAME
  $start.Password = ConvertTo-SecureString $password -AsPlainText -Force
  $start.LoadUserProfile = $true
  $start.UseShellExecute = $false
  $start.CreateNoWindow = $true
  $start.WorkingDirectory = $Work
  [System.Diagnostics.Process]::Start($start)
}

function Complete-Drive($Process, [string] $Part) {
  if (-not $Process.WaitForExit(600000)) { $Process.Kill(); Record $false "${Part}: still running after 10 minutes" }
  elseif ($Process.ExitCode -ne 0) { $script:failed++ }
}

# Whether Windows asks for admin rights before $Driver ends. Nobody presses Yes.
function Watch-Question($Driver, [string] $Part) {
  [void](Wait-For { $Driver.HasExited -or (Get-Process consent -ErrorAction SilentlyContinue) } 540)
  $asks = [bool](Get-Process consent -ErrorAction SilentlyContinue)
  if ($asks) {
    Start-Sleep -Seconds 3
    Save-Screen "$Part-question"
    taskkill /F /IM consent.exe | Out-Null
  }
  $asks
}

Add-Type -Namespace Native -Name Setup -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string name, string title);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint process);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
[DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hwnd);
[DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr hwnd);
[DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr hwnd);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageTimeout(IntPtr hwnd, uint message, IntPtr w, System.Text.StringBuilder l, uint flags, uint ms, out IntPtr result);
'@

# The visible windows $Processes have on the desktop, each with everything visible inside it.
function Get-Shown([int[]] $Processes, [IntPtr] $Parent = [IntPtr]::Zero) {
  $none = [NullString]::Value
  $hwnd = [IntPtr]::Zero
  while (($hwnd = [Native.Setup]::FindWindowEx($Parent, $hwnd, $none, $none)) -ne [IntPtr]::Zero) {
    $process = [uint32]0
    [void][Native.Setup]::GetWindowThreadProcessId($hwnd, [ref]$process)
    if ($process -notin $Processes -or -not [Native.Setup]::IsWindowVisible($hwnd)) { continue }
    $text = New-Object System.Text.StringBuilder 400
    $result = [IntPtr]::Zero
    # 13 is WM_GETTEXT, 2 gives up on a window that hangs.
    [void][Native.Setup]::SendMessageTimeout($hwnd, 13, [IntPtr]400, $text, 2, 1000, [ref]$result)
    [pscustomobject]@{ Window = $hwnd; Text = ($text.ToString() -replace '&' -replace '\s+', ' ').Trim() }
    Get-Shown $Processes $hwnd
  }
}

# Presses the button each page of Setup's wizard proposes, and notes what the page says.
# By window messages: UI Automation found no button on a page that showed Next.
function Complete-Wizard($Driver) {
  $page = 0
  while (-not $Driver.HasExited) {
    Start-Sleep -Seconds 1
    $setups = @(Get-Process 'AudioSync-Setup*' -ErrorAction SilentlyContinue | ForEach-Object Id)
    if (-not $setups) { continue }
    $shown = @(Get-Shown $setups)
    $says = ($shown.Text | Where-Object { $_ } | Select-Object -Unique) -join ' / '
    $button = $shown | Where-Object { $_.Text -in 'Next', 'Install', 'Finish', 'OK', 'Yes' -and [Native.Setup]::IsWindowEnabled($_.Window) } |
      Select-Object -First 1
    if (-not $button) { continue }
    $page++
    Save-Screen "byhand-$page-setup"
    Add-Content $results "note | byhand: Setup's page $page, '$($button.Text)' pressed: $says"
    # 0x111 is WM_COMMAND, which a button sends its parent when it is clicked: 0 for a click above the 16 bits of its id.
    [void][Native.Setup]::PostMessage([Native.Setup]::GetParent($button.Window), 0x111,
      [IntPtr]([Native.Setup]::GetDlgCtrlID($button.Window) -band 0xFFFF), $button.Window)
  }
  if (Get-Process 'AudioSync-Setup*' -ErrorAction SilentlyContinue) {
    Add-Content $results "note | byhand: Setup is still open and shows: $says"
    Get-Process 'AudioSync-Setup*' | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 2
  }
}

# 5 is a home PC's setting: ask before any program that isn't Windows' own.
# Off the secure desktop, so a picture shows the question.
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 5 -Type DWord
Set-ItemProperty $policy PromptOnSecureDesktop 0 -Type DWord

if ($Released) {
  Copy-Item (Join-Path $Released '*.exe'), $Setup $Work
  Complete-Drive (Start-Drive 'forme') 'forme'

  foreach ($version in '0.9.3', '0.9.4') {
    $part = "refused-$version"
    Install-ForEveryone (Join-Path $Work "$version.exe")
    $untouched = [IO.File]::ReadAllBytes($exe)
    if ($version -eq '0.9.4') {
      # Latin-1 maps every byte to one character and back; the version stands in the exe as ASCII and as UTF-16.
      $latin = [Text.Encoding]::Latin1
      $code = $latin.GetString($untouched).Replace('0.9.4', '0.9.3').Replace("0`0.`09`0.`04`0", "0`0.`09`0.`03`0")
      [IO.File]::WriteAllBytes($exe, $latin.GetBytes($code))
    }
    $before = (Get-FileHash $exe).Hash
    $driver = Start-Drive $part
    $asks = Watch-Question $driver $part
    Add-Content $results "note | ${part}: Windows asks for admin rights after Install Update: $asks"
    Complete-Drive $driver $part
    Record ((Get-FileHash $exe).Hash -eq $before) "${part}: the program in Program Files is the old one, byte for byte"
    if ($version -eq '0.9.3') {
      Start-Process (Join-Path $dir 'unins000.exe') -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
      if (-not (Wait-For { -not (Test-Path $exe) } 60)) { throw 'the uninstall left audiosync.exe' }
    } else {
      [IO.File]::WriteAllBytes($exe, $untouched)
    }
  }

  # Windows approves without asking, as a person who presses Yes.
  Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0 -Type DWord
  $driver = Start-Drive 'byhand'
  Complete-Wizard $driver
  Complete-Drive $driver 'byhand'
  Remove-Item (Join-Path $Work '*.exe')
} else {
  Install-ForEveryone $Setup
  $before = (Get-FileHash $exe).Hash
  $driver = Start-Drive 'ask'
  Record (Watch-Question $driver 'ask') 'ask: Windows asks for admin rights after Install Update'
  Complete-Drive $driver 'ask'
  Record ((Get-FileHash $exe).Hash -eq $before) 'ask: the question ended without a Yes leaves the old version'

  # 0 is the runner's own setting: Windows approves without asking.
  Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0 -Type DWord
  Complete-Drive (Start-Drive 'install') 'install'
}

Remove-Item $copy
Get-Content $results
exit [int]($script:failed -gt 0)
