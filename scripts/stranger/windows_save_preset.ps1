# Saves the speakers as they are as a preset in AudioSync's main window, for
# system_volume_proof.py on a CI runner: the phone page has no way to save one.
# The buttons are pressed through UI Automation and the name is typed. With
# -Update the preset of that name takes them instead, from its own menu.
#
#   pwsh scripts/stranger/windows_save_preset.ps1 <process id> <name, a to z> [-Update]
param(
  [Parameter(Mandatory)] [int] $AppId,
  [Parameter(Mandatory)] [ValidatePattern('^[a-z]+$')] [string] $Name,
  [switch] $Update
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI runners only' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$source = (Get-Content -Raw (Join-Path $PSScriptRoot 'windows_keys.ps1')) -replace "`r`n", "`n"
if ($source -notmatch '(?s)public static class Keys \{.*?\n\}\n') { throw 'no Keys class in windows_keys.ps1' }
Add-Type -TypeDefinition "using System;`nusing System.Runtime.InteropServices;`n$($Matches[0])"
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$Invoke = [System.Windows.Automation.InvokePattern]::Pattern
$mine = New-Object System.Windows.Automation.PropertyCondition($A::ProcessIdProperty, $AppId)
$window = $A::RootElement.FindAll($Scope::Children, $mine) | Where-Object { $_.Current.Name -eq 'AudioSync' } | Select-Object -First 1
if (-not $window) { throw 'no main window' }
function Find-Control([string] $Label, [int] $Seconds, [switch] $Button) {
  $named = New-Object System.Windows.Automation.PropertyCondition($A::NameProperty, $Label)
  $clock = [System.Diagnostics.Stopwatch]::StartNew()
  do {
    foreach ($found in $window.FindAll($Scope::Descendants, $named)) {
      $pattern = $null
      if (-not $Button -or $found.TryGetCurrentPattern($Invoke, [ref]$pattern)) { return $found }
    }
    Start-Sleep -Milliseconds 250
  } while ($clock.Elapsed.TotalSeconds -lt $Seconds)
}
function Invoke-Control([string] $Label) {
  $control = Find-Control $Label 15 -Button
  if (-not $control) { throw "no $Label button" }
  $control.GetCurrentPattern($Invoke).Invoke()
}
$handle = [IntPtr]$window.Current.NativeWindowHandle
[void][Keys]::Front($handle)
if ($Update) {
  if (-not (Find-Control "Options for $Name" 1 -Button)) { Invoke-Control 'Presets' }
  Invoke-Control "Options for $Name"
  Invoke-Control 'Update to Current Settings'
  "preset: $Name updated"
  return
}
$save = "Save as Preset$([char]0x2026)"
if (-not (Find-Control $save 1 -Button)) { Invoke-Control 'Presets' }
Invoke-Control $save
if (-not (Find-Control 'Preset name' 15)) { throw 'no name field' }
Start-Sleep -Milliseconds 500
# In another window the keys would mean something else.
if ([Keys]::GetForegroundWindow() -ne $handle) { throw 'the main window is not in front' }
# A letter's key is its capital's code; 0x0D is Return.
foreach ($key in @([int[]][char[]]$Name.ToUpperInvariant()) + 0x0D) {
  [void][Keys]::Press([uint16[]]@(), [uint16]$key)
  Start-Sleep -Milliseconds 80
}
"preset: $Name typed"
