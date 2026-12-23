# Runs the desktop tests of an earlier build in a process with the rights an
# ordinary start has on a PC whose account is an administrator: administrators
# disabled in its token, medium integrity. Nothing is installed.
#   pwsh scripts/stranger/ordinary_tests.ps1 -Tests <test exe> -Filter <names>
param([Parameter(Mandatory)] [string] $Tests, [Parameter(Mandatory)] [string[]] $Filter)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'GitHub runners only' }
. (Join-Path $PSScriptRoot 'ordinary.ps1')
$folder = "$env:SystemDrive\ordinary"
$deps = (New-Item -ItemType Directory -Force "$folder\deps").FullName
icacls $folder /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
Copy-Item (Resolve-Path $Tests).Path "$deps\tests.exe"
Set-Content -Encoding ascii "$folder\run.cmd" '@echo off', "whoami /groups > $folder\out.txt", "$deps\tests.exe $($Filter -join ' ') >> $folder\out.txt 2>&1"
$code = [Ordinary]::Wait([Ordinary]::Start("cmd /c $folder\run.cmd", $folder), 300000)
$said = Get-Content "$folder\out.txt"
$said | Select-String 'Mandatory Label', 'BUILTIN\\Administrators', '^test ', 'panicked', 'left:', 'right:'
if (-not ($said -match 'S-1-16-8192')) { '::error::the tests did not run at medium integrity'; exit 1 }
exit $code
