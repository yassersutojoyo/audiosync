# Quits AudioSync with Ctrl+Q in its main window, as a person does, for
# system_volume_proof.py on a CI runner.
#
#   pwsh scripts/stranger/windows_quit.ps1 <process id>
param([Parameter(Mandatory)] [int] $AppId)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI runners only' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Front {
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr hwnd, int how);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, IntPtr pid);
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();

  // Windows lets a background process take the foreground only through the input queue that has it.
  public static void Take(IntPtr hwnd) {
    uint them = GetWindowThreadProcessId(GetForegroundWindow(), IntPtr.Zero), me = GetCurrentThreadId();
    if (them != me) AttachThreadInput(me, them, true);
    ShowWindow(hwnd, 9);
    BringWindowToTop(hwnd);
    SetForegroundWindow(hwnd);
    if (them != me) AttachThreadInput(me, them, false);
  }
}
'@
$A = [System.Windows.Automation.AutomationElement]
$mine = New-Object System.Windows.Automation.AndCondition(
  (New-Object System.Windows.Automation.PropertyCondition($A::ProcessIdProperty, $AppId)),
  (New-Object System.Windows.Automation.PropertyCondition($A::NameProperty, 'AudioSync')))
$app = Get-Process -Id $AppId
for ($i = 0; $i -lt 3; $i++) {
  $window = $A::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children, $mine)
  if ($window) {
    $handle = [IntPtr]$window.Current.NativeWindowHandle
    [Front]::Take($handle)
    Start-Sleep -Milliseconds 500
    $front = [Front]::GetForegroundWindow() -eq $handle
    "quit: try $($i + 1), the window is in front: $front"
    if ($front) { [System.Windows.Forms.SendKeys]::SendWait('^q') }
  } else { "quit: try $($i + 1), no window" }
  if ($app.WaitForExit(10000)) { 'quit: by Ctrl+Q'; exit 0 }
}
'quit: not by Ctrl+Q'
exit 1
