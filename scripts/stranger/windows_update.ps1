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
#   pwsh scripts/stranger/windows_update.ps1 -Setup <AudioSync-Setup.exe> -Work <folder>
param(
  [Parameter(Mandatory, ParameterSetName = 'Run')] [string] $Setup,
  # The part the new account runs, started by the rest of this script.
  [Parameter(Mandatory, ParameterSetName = 'Drive')] [ValidateSet('ask', 'install')] [string] $Drive,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$results = Join-Path $Work 'results.txt'
$dir = Join-Path $env:ProgramFiles 'AudioSync'
$exe = Join-Path $dir 'audiosync.exe'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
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
  $A = [System.Windows.Automation.AutomationElement]
  $Scope = [System.Windows.Automation.TreeScope]
  $Invoke = [System.Windows.Automation.InvokePattern]::Pattern
  $log = Join-Path $env:TEMP 'audiosync-debug.log'
  $swapEnded = 'updater: the elevated swap ended'

  function Get-Elements {
    $mine = New-Object System.Windows.Automation.PropertyCondition($A::ProcessIdProperty, $script:app.Id)
    foreach ($window in $A::RootElement.FindAll($Scope::Children, $mine)) {
      if ([Native.Window]::IsWindowVisible([IntPtr]$window.Current.NativeWindowHandle)) {
        $window.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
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

  Start-Transcript (Join-Path $Work "drive-$Drive.txt") | Out-Null
  try {
    "account $env:USERNAME, its data in $env:LOCALAPPDATA"
    $me = New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())
    Record (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) "${Drive}: the app starts without admin rights"
    # A stored check would put the next one off for a day.
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue (Join-Path $env:LOCALAPPDATA 'AudioSync'), $log
    $env:AUDIOSYNC_DEBUG = '1'
    $script:app = Start-Process -FilePath $exe -WorkingDirectory $dir -PassThru

    $offer = 'AudioSync (\S+) is available\. You have (\S+)\.'
    $notice = Wait-For { Get-Elements | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match $offer } | Select-Object -First 1 } 120
    if (-not ($notice -match $offer)) { throw 'the app offers no update' }
    $new, $old = $Matches[1], $Matches[2]
    Record ((Get-Item $exe).VersionInfo.ProductVersion -eq $old) "${Drive}: $old is installed and the app offers $new"
    Save-Screen "$Drive-1-offer"
    Press 'Install Update'
    # Longer than the 2 minutes Windows' question stays open.
    $ended = Wait-For {
      (Select-String -Path $log -SimpleMatch $swapEnded | Select-Object -Last 1).Line
      if (Find-Button 'Open Release Page') { 'the app only offers the release page' }
    } 300 | Select-Object -First 1
    Start-Sleep -Seconds 2
    Save-Screen "$Drive-2-after-install-update"
    Add-Content $results "note | ${Drive}: after Install Update: $ended"

    if ($Drive -eq 'install') {
      Record ($ended -like "*$swapEnded (Ok(*") 'install: the app ran its copy with admin rights'
      Press 'Restart Now'
      $next = Wait-For { if ($script:app.HasExited) { Get-Process audiosync | Sort-Object StartTime | Select-Object -First 1 } } 60
      if (-not $next) { throw 'no new copy runs after Restart Now' }
      Start-Sleep -Seconds 10
      Save-Screen 'install-3-restarted'
      $runs = if ($next.HasExited) { 'nothing' } else { $next.MainModule.FileVersionInfo.ProductVersion }
      Record ($runs -eq $new) "install: after Restart Now $runs runs, $new was offered"
    }
  } catch {
    Record $false "${Drive}: $($_.Exception.Message)"
    Save-Screen "$Drive-failed"
  }
  if (Test-Path $log) { Copy-Item $log (Join-Path $Work "audiosync-debug-$Drive.log") }
  Get-Process audiosync -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  exit $script:failed
}

if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this adds an account and changes how Windows asks: GitHub runners only' }
$policy = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
if ((Get-ItemProperty $policy).EnableLUA -ne 1) { throw 'not measured: this runner has UAC off, so Windows asks nobody' }

$install = Start-Process -FilePath $Setup -Wait -PassThru `
  -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', "/LOG=`"$Work\install.log`""
if ($install.ExitCode -ne 0 -or -not (Test-Path $exe)) { throw "install failed (exit $($install.ExitCode))" }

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

# 5 is a home PC's setting: ask before any program that isn't Windows' own.
# Off the secure desktop, so a picture shows the question.
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 5 -Type DWord
Set-ItemProperty $policy PromptOnSecureDesktop 0 -Type DWord
$before = (Get-FileHash $exe).Hash
$driver = Start-Drive 'ask'
[void](Wait-For { $driver.HasExited -or (Get-Process consent -ErrorAction SilentlyContinue) } 540)
$asks = [bool](Get-Process consent -ErrorAction SilentlyContinue)
Record $asks 'ask: Windows asks for admin rights after Install Update'
if ($asks) {
  Start-Sleep -Seconds 3
  Save-Screen 'ask-question'
  taskkill /F /IM consent.exe | Out-Null
}
Complete-Drive $driver 'ask'
Record ((Get-FileHash $exe).Hash -eq $before) 'ask: the question ended without a Yes leaves the old version'

# 0 is the runner's own setting: Windows approves without asking.
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0 -Type DWord
Complete-Drive (Start-Drive 'install') 'install'

Remove-Item $copy
Get-Content $results
exit [int]($script:failed -gt 0)
