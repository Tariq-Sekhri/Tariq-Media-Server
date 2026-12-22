param([string]$ResultPath)
$ErrorActionPreference = 'Stop'
trap {
    [System.IO.File]::WriteAllText(($ResultPath + '.error'), ($_ | Out-String), [System.Text.Encoding]::UTF8)
    exit 1
}
[System.IO.File]::WriteAllText(($ResultPath + '.started'), 'started', [System.Text.Encoding]::UTF8)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class TmsModernFolderPicker {
    [Flags]
    private enum FOS : uint {
        PICKFOLDERS = 0x00000020,
        FORCEFILESYSTEM = 0x00000040,
        PATHMUSTEXIST = 0x00000800,
        NOCHANGEDIR = 0x00000008
    }
    private enum SIGDN : uint { FILESYSPATH = 0x80058000 }

    private static readonly IntPtr HWND_TOPMOST = new IntPtr(-1);
    private const uint SWP_NOMOVE = 0x0002;
    private const uint SWP_NOSIZE = 0x0001;
    private const uint SWP_SHOWWINDOW = 0x0040;

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindow(string className, string windowName);
    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, IntPtr processId);
    [DllImport("kernel32.dll")]
    private static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")]
    private static extern bool AttachThreadInput(uint attach, uint attachTo, bool value);
    [DllImport("user32.dll")]
    private static extern bool BringWindowToTop(IntPtr window);
    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")]
    private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);

    public static void FocusWhenShown(string title) {
        Thread focusThread = new Thread(() => {
            for (int attempt = 0; attempt < 100; attempt++) {
                IntPtr picker = FindWindow(null, title);
                if (picker != IntPtr.Zero) {
                    IntPtr foreground = GetForegroundWindow();
                    uint foregroundThread = GetWindowThreadProcessId(foreground, IntPtr.Zero);
                    uint currentThread = GetCurrentThreadId();
                    bool attached = foregroundThread != 0 && AttachThreadInput(currentThread, foregroundThread, true);
                    try {
                        SetWindowPos(picker, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
                        BringWindowToTop(picker);
                        SetForegroundWindow(picker);
                    } finally {
                        if (attached) AttachThreadInput(currentThread, foregroundThread, false);
                    }
                    return;
                }
                Thread.Sleep(50);
            }
        });
        focusThread.IsBackground = true;
        focusThread.Start();
    }

    [ComImport, Guid("DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7")]
    private class FileOpenDialog { }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("42f85136-db7e-439c-85f1-e4075d135fc8")]
    private interface IFileDialog {
        [PreserveSig] int Show(IntPtr parent);
        void SetFileTypes(uint count, IntPtr filters);
        void SetFileTypeIndex(uint index);
        void GetFileTypeIndex(out uint index);
        void Advise(IntPtr events, out uint cookie);
        void Unadvise(uint cookie);
        void SetOptions(FOS options);
        void GetOptions(out FOS options);
        void SetDefaultFolder(IShellItem folder);
        void SetFolder(IShellItem folder);
        void GetFolder(out IShellItem folder);
        void GetCurrentSelection(out IShellItem item);
        void SetFileName([MarshalAs(UnmanagedType.LPWStr)] string name);
        void GetFileName([MarshalAs(UnmanagedType.LPWStr)] out string name);
        void SetTitle([MarshalAs(UnmanagedType.LPWStr)] string title);
        void SetOkButtonLabel([MarshalAs(UnmanagedType.LPWStr)] string text);
        void SetFileNameLabel([MarshalAs(UnmanagedType.LPWStr)] string label);
        void GetResult(out IShellItem item);
        void AddPlace(IShellItem item, int alignment);
        void SetDefaultExtension([MarshalAs(UnmanagedType.LPWStr)] string extension);
        void Close(int error);
        void SetClientGuid(ref Guid guid);
        void ClearClientData();
        void SetFilter(IntPtr filter);
    }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE")]
    private interface IShellItem {
        void BindToHandler(IntPtr context, ref Guid handler, ref Guid iid, out IntPtr result);
        void GetParent(out IShellItem parent);
        void GetDisplayName(SIGDN sigdn, out IntPtr name);
        void GetAttributes(uint mask, out uint attributes);
        void Compare(IShellItem other, uint hint, out int order);
    }

    public static string Pick(IntPtr owner) {
        IFileDialog dialog = (IFileDialog)new FileOpenDialog();
        try {
            dialog.SetOptions(FOS.PICKFOLDERS | FOS.FORCEFILESYSTEM | FOS.PATHMUSTEXIST | FOS.NOCHANGEDIR);
            dialog.SetTitle("Choose a folder for TMS");
            dialog.SetOkButtonLabel("Select folder");
            if (dialog.Show(owner) != 0) return "";
            IShellItem item;
            dialog.GetResult(out item);
            IntPtr path;
            item.GetDisplayName(SIGDN.FILESYSPATH, out path);
            try { return Marshal.PtrToStringUni(path) ?? ""; }
            finally { Marshal.FreeCoTaskMem(path); Marshal.ReleaseComObject(item); }
        } finally {
            Marshal.ReleaseComObject(dialog);
        }
    }
}
'@
$owner = New-Object System.Windows.Forms.Form
$owner.Text = 'TMS Folder Picker'
$owner.TopMost = $true
$owner.ShowInTaskbar = $false
$owner.StartPosition = 'CenterScreen'
$owner.Size = New-Object System.Drawing.Size(1, 1)
$owner.Show()
$owner.Activate()
[TmsModernFolderPicker]::FocusWhenShown('Choose a folder for TMS')
$selected = [TmsModernFolderPicker]::Pick($owner.Handle)
$owner.Close()
[System.IO.File]::WriteAllText($ResultPath, $selected, [System.Text.Encoding]::UTF8)
