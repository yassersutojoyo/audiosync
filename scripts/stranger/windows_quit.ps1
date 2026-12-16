# Quits AudioSync with Ctrl+Q in its main window, as a person does, for
# system_volume_proof.py on a CI runner. Says whether the window was in front
# and had the keyboard before the key. When the app still runs 10 s later it
# says whether the window answers, saves a picture of the screen and a dump
# with every thread's stack in <folder>, and presses the key once more.
#
#   pwsh scripts/stranger/windows_quit.ps1 <process id> <folder> [-OldFront]
param(
  [Parameter(Mandatory)] [int] $AppId,
  [Parameter(Mandatory)] [string] $Work,
  # The first try takes the front as the script did on 16 Dec 2026, when one quit failed.
  [switch] $OldFront
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI runners only' }
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Win {
  delegate bool Each(IntPtr hwnd, IntPtr data);
  [StructLayout(LayoutKind.Sequential)] struct GUITHREADINFO {
    public int cbSize, flags; public IntPtr active, focus, capture, menuOwner, moveSize, caret; public int left, top, right, bottom; }
  [StructLayout(LayoutKind.Sequential)] struct KEYBDINPUT { public ushort wVk, wScan; public uint dwFlags, time; public IntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] struct MOUSEINPUT { public int dx, dy; public uint data, dwFlags, time; public IntPtr extra; }
  [StructLayout(LayoutKind.Explicit)] struct UNION { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
  [StructLayout(LayoutKind.Sequential)] struct INPUT { public uint type; public UNION u; }
  [DllImport("user32.dll")] static extern bool EnumWindows(Each each, IntPtr data);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int size);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool IsHungAppWindow(IntPtr hwnd);
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr hwnd, int how);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
  [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref GUITHREADINFO info);
  [DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint n, INPUT[] inputs, int size);
  [DllImport("user32.dll", SetLastError = true)] static extern IntPtr SendMessageTimeout(IntPtr hwnd, uint message, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  [DllImport("dbghelp.dll", SetLastError = true)] static extern bool MiniDumpWriteDump(IntPtr process, int pid, IntPtr file, int type, IntPtr a, IntPtr b, IntPtr c);

  // Asks the window nothing, so a stuck one is found too.
  public static IntPtr Find(int app) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((hwnd, data) => {
      uint pid; GetWindowThreadProcessId(hwnd, out pid);
      var text = new StringBuilder(64);
      if (pid == app && IsWindowVisible(hwnd) && GetWindowText(hwnd, text, 64) > 0 && text.ToString() == "AudioSync") found = hwnd;
      return found == IntPtr.Zero;
    }, IntPtr.Zero);
    return found;
  }

  // Windows lets a background process take the foreground only through the input queue that has it.
  public static void Take(IntPtr hwnd, bool old) {
    uint pid, them = GetWindowThreadProcessId(GetForegroundWindow(), out pid), me = GetCurrentThreadId();
    if (them != me) AttachThreadInput(me, them, true);
    if (!old) { ShowWindow(hwnd, 9); BringWindowToTop(hwnd); }
    SetForegroundWindow(hwnd);
    if (them != me) AttachThreadInput(me, them, false);
  }

  static string Name(IntPtr hwnd) {
    uint pid; GetWindowThreadProcessId(hwnd, out pid);
    try { return System.Diagnostics.Process.GetProcessById((int)pid).ProcessName; } catch (ArgumentException) { return "none"; }
  }

  public static bool InFront(IntPtr hwnd) { return GetForegroundWindow() == hwnd; }
  public static string FrontName() { return Name(GetForegroundWindow()); }

  public static bool HasKeyboard(IntPtr hwnd) {
    uint pid; var info = new GUITHREADINFO(); info.cbSize = Marshal.SizeOf(info);
    return GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, out pid), ref info) && info.focus == hwnd;
  }

  static INPUT Key(ushort vk, bool up) {
    var i = new INPUT(); i.type = 1; i.u.ki.wVk = vk; i.u.ki.dwFlags = up ? 2u : 0u; return i;
  }

  public static uint CtrlQ() {
    var keys = new[] { Key(0x11, false), Key(0x51, false), Key(0x51, true), Key(0x11, true) };
    return SendInput(4, keys, Marshal.SizeOf(typeof(INPUT)));
  }

  public static string Answers(IntPtr hwnd) {
    IntPtr result; var clock = System.Diagnostics.Stopwatch.StartNew();
    bool ok = SendMessageTimeout(hwnd, 0, IntPtr.Zero, IntPtr.Zero, 0, 5000, out result) != IntPtr.Zero;
    return "answers=" + ok + " answer_ms=" + clock.ElapsedMilliseconds + " windows_says_hung=" + IsHungAppWindow(hwnd);
  }

  // Stacks, modules and thread times; no heap, since the artifact is public.
  public static string Dump(System.Diagnostics.Process app, string path) {
    using (var file = System.IO.File.Create(path))
      return MiniDumpWriteDump(app.Handle, app.Id, file.SafeFileHandle.DangerousGetHandle(), 0x1020, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero)
        ? "saved" : "failed " + Marshal.GetLastWin32Error();
  }
}
'@
$app = Get-Process -Id $AppId
$null = $app.Handle
for ($try = 1; $try -le 2; $try++) {
  $old = $OldFront -and $try -eq 1
  $window = [Win]::Find($AppId)
  $front = $keyboard = $false
  $sent = 0
  if ($window -ne [IntPtr]::Zero) {
    [Win]::Take($window, $old)
    Start-Sleep -Milliseconds 500
    $front = [Win]::InFront($window)
    $keyboard = [Win]::HasKeyboard($window)
  }
  $said = "QUIT try=$try way=$(if ($old) { 'old' } else { 'new' }) window=$($window -ne [IntPtr]::Zero) front=$front keyboard=$keyboard in_front=$([Win]::FrontName())"
  $clock = [System.Diagnostics.Stopwatch]::StartNew()
  # In another window the key would mean something else.
  if ($front) { $sent = [Win]::CtrlQ() }
  $gone = $app.WaitForExit(10000)
  "$said keys_sent=$sent quit=$gone after_ms=$($clock.ElapsedMilliseconds)"
  if ($gone) { exit 0 }
  if ($try -eq 1) {
    "QUIT still running: $(if ($window -ne [IntPtr]::Zero) { [Win]::Answers($window) } else { 'no window to ask' })"
    $name = Join-Path $Work "quit-$AppId"
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
    $draw = [System.Drawing.Graphics]::FromImage($picture)
    try { $draw.CopyFromScreen(0, 0, 0, 0, $picture.Size); $picture.Save("$name.png") } catch { "QUIT no picture: $($_.Exception.Message)" }
    "QUIT dump: $([Win]::Dump($app, "$name.dmp"))"
    $cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
    if (Test-Path $cdb) { & $cdb -z "$name.dmp" -c '~*kn 40;q' > "$name-stacks.txt" } else { 'QUIT no cdb on this runner' }
  }
}
'QUIT failed: still running after the second key'
exit 1
