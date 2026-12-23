# Starts a program as an ordinary start does on a PC whose account is an
# administrator: administrators disabled in its token, medium integrity.
Add-Type -IgnoreWarnings -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class Ordinary {
  [StructLayout(LayoutKind.Sequential)] struct Label { public IntPtr Sid; public uint Attributes; }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Startup {
    public int cb; public string reserved, desktop, title;
    public int x, y, width, height, columns, rows, fill, flags; public short show, reserved2;
    public IntPtr reserved3, input, output, error;
  }
  [StructLayout(LayoutKind.Sequential)] struct Started { public IntPtr process, thread; public int pid, tid; }

  [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool CreateRestrictedToken(IntPtr token, uint flags, uint a, IntPtr b, uint c, IntPtr d, uint e, IntPtr f, out IntPtr lowered);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool ConvertStringSidToSidW([MarshalAs(UnmanagedType.LPWStr)] string text, out IntPtr sid);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool SetTokenInformation(IntPtr token, int what, ref Label label, int size);
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessAsUserW(IntPtr token, string app, string line, IntPtr a, IntPtr b, bool inherit, uint flags, IntPtr environment, string folder, ref Startup startup, out Started started);
  [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr handle, uint ms);
  [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr process, out int code);

  [DllImport("advapi32.dll", SetLastError = true)] static extern bool SetTokenInformation(IntPtr token, int what, ref IntPtr value, int size);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW([MarshalAs(UnmanagedType.LPWStr)] string text, uint revision, out IntPtr descriptor, IntPtr size);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool GetSecurityDescriptorDacl(IntPtr descriptor, out bool present, out IntPtr dacl, out bool defaulted);

  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr window);
  // The window a control stands in, with 2 for how.
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr control, uint how);
  [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr window, uint message, IntPtr what, IntPtr more);
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr control);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);

  delegate bool Each(IntPtr window, IntPtr more);
  [DllImport("user32.dll")] static extern bool EnumWindows(Each each, IntPtr more);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string kind, string text);

  // The Yes, or the only OK, of a message box that process shows; zero for none.
  public static IntPtr Answer(int pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((window, more) => {
      int owner;
      GetWindowThreadProcessId(window, out owner);
      if (owner != pid) return true;
      found = FindWindowExW(window, IntPtr.Zero, "Button", "&Yes");
      if (found == IntPtr.Zero) found = FindWindowExW(window, IntPtr.Zero, "Button", "OK");
      return found == IntPtr.Zero;
    }, IntPtr.Zero);
    return found;
  }

  // Tells the window its button was pressed, the way the button itself does.
  public static void Press(IntPtr window, IntPtr button) {
    PostMessageW(window, 0x111, (IntPtr)GetDlgCtrlID(button), button);
  }
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, IntPtr more);

  // Answers from the keyboard with the window in front: Alt+Y, or Return for a
  // lone OK. False when the window did not come to the front.
  public static bool Keys(IntPtr window, IntPtr button) {
    const byte alt = 0x12;
    byte key = GetDlgCtrlID(button) == 6 ? (byte)0x59 : (byte)0x0D;
    if (GetForegroundWindow() != window) {
      // Windows lets a program change the front window only after input of its own.
      keybd_event(alt, 0, 0, IntPtr.Zero);
      keybd_event(alt, 0, 2, IntPtr.Zero);
      SetForegroundWindow(window);
      System.Threading.Thread.Sleep(500);
    }
    if (GetForegroundWindow() != window) return false;
    if (key == 0x59) keybd_event(alt, 0, 0, IntPtr.Zero);
    keybd_event(key, 0, 0, IntPtr.Zero);
    keybd_event(key, 0, 2, IntPtr.Zero);
    if (key == 0x59) keybd_event(alt, 0, 2, IntPtr.Zero);
    return true;
  }

  static void Must(bool ok) { if (!ok) throw new Win32Exception(); }

  // Starts a command line with administrators disabled and at medium integrity;
  // returns the process handle.
  public static IntPtr Start(string line, string folder) {
    IntPtr own, lowered, medium;
    Must(OpenProcessToken(GetCurrentProcess(), 0x8B, out own));
    Must(CreateRestrictedToken(own, 4, 0, IntPtr.Zero, 0, IntPtr.Zero, 0, IntPtr.Zero, out lowered));
    Must(ConvertStringSidToSidW("S-1-16-8192", out medium));
    var label = new Label { Sid = medium, Attributes = 0x20 };
    Must(SetTokenInformation(lowered, 25, ref label, Marshal.SizeOf(label)));
    // What an ordinary start makes belongs to the account and is open to it.
    string account = System.Security.Principal.WindowsIdentity.GetCurrent().User.Value;
    IntPtr owner, descriptor, dacl;
    bool present, defaulted;
    Must(ConvertStringSidToSidW(account, out owner));
    Must(SetTokenInformation(lowered, 4, ref owner, IntPtr.Size));
    Must(ConvertStringSecurityDescriptorToSecurityDescriptorW("D:(A;;GA;;;" + account + ")(A;;GA;;;SY)", 1, out descriptor, IntPtr.Zero));
    Must(GetSecurityDescriptorDacl(descriptor, out present, out dacl, out defaulted));
    Must(SetTokenInformation(lowered, 6, ref dacl, IntPtr.Size));
    var startup = new Startup();
    startup.cb = Marshal.SizeOf(startup);
    Started started;
    Must(CreateProcessAsUserW(lowered, null, line, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, folder, ref startup, out started));
    Pid = started.pid;
    return started.process;
  }

  // The last start's process ID.
  public static int Pid;

  // The exit code, or -1 when it still runs after that time.
  public static int Wait(IntPtr process, uint ms) {
    int code;
    return WaitForSingleObject(process, ms) == 0 && GetExitCodeProcess(process, out code) ? code : -1;
  }
}
'@
