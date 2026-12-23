# Whether a program without admin rights can put variables into what the
# elevated uninstaller starts. A new administrator account, without admin
# rights as on a home PC, writes a .NET profiler that doesn't exist into its
# own HKCU\Environment and starts the uninstaller; Windows elevates it. The
# .NET Runtime events tell which program looked for the profiler, and the
# process audit tells whether that program was elevated and who started it.
param(
  [Parameter(Mandatory, ParameterSetName = 'Run')] [string] $Setup,
  [Parameter(Mandatory, ParameterSetName = 'Drive')] [string] $Profiler,
  [Parameter(Mandatory)] [string] $Work
)
$ErrorActionPreference = 'Stop'
$Work = (New-Item -ItemType Directory -Force -Path $Work).FullName
$dir = Join-Path $env:ProgramFiles 'AudioSync'
$uninstaller = Join-Path $dir 'unins000.exe'

if ($Profiler) {
  Start-Transcript (Join-Path $Work 'account.txt') | Out-Null
  $me = New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())
  "account $env:USERNAME, admin rights: $($me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))"
  [Environment]::SetEnvironmentVariable('COR_ENABLE_PROFILING', '1', 'User')
  [Environment]::SetEnvironmentVariable('COR_PROFILER', $Profiler, 'User')
  [Environment]::SetEnvironmentVariable('COR_PROFILER_PATH', 'C:\audiosync-marker\not-there.dll', 'User')
  "in HKCU\Environment: $((Get-ItemProperty HKCU:\Environment).COR_PROFILER); in this process: '$env:COR_PROFILER'"
  Start-Process -FilePath $uninstaller -Wait -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
  "after the uninstall, the app's file is there: $(Test-Path (Join-Path $dir 'audiosync.exe'))"
  exit 0
}

if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this adds an account and changes how Windows asks: GitHub runners only' }
$policy = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
if ((Get-ItemProperty $policy).EnableLUA -ne 1) { throw 'not measured: this runner has UAC off' }
# Windows approves without asking, since no script can press Yes.
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0 -Type DWord
auditpol /set /subcategory:"{0CCE922B-69AE-11D9-BED3-505054503030}" /success:enable
$audit = New-Item -Force "$policy\Audit"
Set-ItemProperty $audit.PSPath ProcessCreationIncludeCmdLine_Enabled 1 -Type DWord

$install = Start-Process -FilePath $Setup -Wait -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS'
if ($install.ExitCode -ne 0 -or -not (Test-Path $uninstaller)) { throw "install failed (exit $($install.ExitCode))" }

$account = 'env-check'
$password = "Aa1!$([guid]::NewGuid().ToString('N').Substring(0, 10))"
net user $account $password /add | Out-Null
net localgroup Administrators $account /add | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'the test account is no administrator' }
icacls $Work /grant "${account}:(OI)(CI)M" | Out-Null
$copy = Join-Path $Work 'uninstall_env.ps1'
Copy-Item $PSCommandPath $copy
$marker = "{$([guid]::NewGuid())}"
$start = New-Object System.Diagnostics.ProcessStartInfo (Get-Process -Id $PID).Path
$start.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$copy`" -Profiler $marker -Work `"$Work`""
$start.UserName = $account
$start.Domain = $env:COMPUTERNAME
$start.Password = ConvertTo-SecureString $password -AsPlainText -Force
$start.LoadUserProfile = $true
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.WorkingDirectory = $Work
$from = Get-Date
$driver = [System.Diagnostics.Process]::Start($start)
if (-not $driver.WaitForExit(300000)) { $driver.Kill(); throw 'the uninstall ran for over 5 minutes' }
for ($i = 0; $i -lt 60 -and (Test-Path $uninstaller); $i++) { Start-Sleep -Seconds 1 }
Start-Sleep -Seconds 5
Get-Content (Join-Path $Work 'account.txt') | Where-Object { $_ -match '^(account|in HKCU|after)' }

# %%1937 is a full (elevated) token of UAC, S-1-16-12288 high integrity.
$started = @(Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Security'; Id = 4688; StartTime = $from } |
    ForEach-Object {
      $data = @{}
      foreach ($field in ([xml]$_.ToXml()).Event.EventData.Data) { $data[$field.Name] = $field.'#text' }
      [pscustomobject]@{
        Id = [Convert]::ToInt32($data.NewProcessId, 16); Program = $data.NewProcessName; By = $data.ParentProcessName
        Token = $data.TokenElevationType; Integrity = $data.MandatoryLabel; Command = $data.CommandLine
      }
    })
'--- what the uninstall started'
$started | Where-Object { $_.By -like '*unins*' -or $_.By -like '*_iu*' -or $_.By -like '*AudioSync*' } |
  Format-List | Out-String -Width 400

$loaders = @(Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable @{ LogName = 'Application'; ProviderName = '.NET Runtime'; StartTime = $from } |
    Where-Object { $_.Message -like "*$marker*" })
'--- who looked for the profiler named in HKCU\Environment'
$elevated = 0
foreach ($loader in $loaders) {
  $loader.Message
  $id = [int]([regex]::Match($loader.Message, 'Process ID \(decimal\): (\d+)').Groups[1].Value)
  $program = $started | Where-Object Id -EQ $id | Select-Object -First 1
  "it is $($program.Program), token $($program.Token), integrity $($program.Integrity), started by $($program.By)"
  if ($program.Integrity -eq 'S-1-16-12288') { $elevated++ }
}
"RESULT: $($loaders.Count) programs looked for it, $elevated of them elevated"
if (Test-Path (Join-Path $dir 'audiosync.exe')) { 'FAIL: the app is still installed'; exit 1 }
exit [int]($loaders.Count -gt 0)
