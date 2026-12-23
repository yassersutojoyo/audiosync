# Turns AudioSync's Streaming switch on or off through UI Automation, for
# system_volume_proof.py on a CI runner. No mouse or key is used.
#
#   pwsh scripts/stranger/windows_streaming_switch.ps1 <process id> on|off
param(
  [Parameter(Mandatory)] [int] $AppId,
  [Parameter(Mandatory)] [ValidateSet('on', 'off')] [string] $To
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI runners only' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$Toggle = [System.Windows.Automation.TogglePattern]::Pattern
$mine = New-Object System.Windows.Automation.PropertyCondition($A::ProcessIdProperty, $AppId)
$named = New-Object System.Windows.Automation.AndCondition(
  (New-Object System.Windows.Automation.PropertyCondition($A::NameProperty, 'Streaming')),
  (New-Object System.Windows.Automation.PropertyCondition($A::IsTogglePatternAvailableProperty, $true)))
for ($i = 0; $i -lt 60; $i++) {
  foreach ($window in $A::RootElement.FindAll($Scope::Children, $mine)) {
    $switch = $window.FindFirst($Scope::Descendants, $named)
    if (-not $switch) { continue }
    $pattern = $switch.GetCurrentPattern($Toggle)
    $was = $pattern.Current.ToggleState
    if (($was -eq 'On') -ne ($To -eq 'on')) { $pattern.Toggle() }
    "streaming: was $was, asked $To"
    exit 0
  }
  Start-Sleep -Milliseconds 500
}
throw 'no Streaming switch in the windows of AudioSync within 30 s'
