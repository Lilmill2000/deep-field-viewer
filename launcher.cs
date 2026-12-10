// Deep Field Viewer.exe: a tiny launcher so Windows "Open with" has a real
// program to point at. It starts deep_field_viewer.py (next to this exe) with the
// tool's own Python, passing along whatever files it was given.
//
// Rebuild:
//   C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe /nologo /target:winexe
//     /win32icon:icon.ico /r:System.Windows.Forms.dll "/out:Deep Field Viewer.exe" launcher.cs

using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text;
using System.Windows.Forms;

[assembly: AssemblyTitle("Deep Field Viewer")]
[assembly: AssemblyProduct("Deep Field Viewer")]
[assembly: AssemblyDescription("Fast viewer for huge images, with print and wallpaper cropping")]
[assembly: AssemblyVersion("1.0.0.0")]

static class Launcher
{
    [STAThread]
    static int Main(string[] args)
    {
        string dir = Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
        string python = Path.Combine(dir, ".venv", "Scripts", "pythonw.exe");
        string script = Path.Combine(dir, "deep_field_viewer.py");
        foreach (string needed in new[] { python, script })
        {
            if (!File.Exists(needed))
            {
                MessageBox.Show("Can't find " + needed + "\n\nThis launcher has to stay in the Deep Field Viewer folder, and setup.ps1 must have been run there.",
                                "Deep Field Viewer", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return 1;
            }
        }
        var line = new StringBuilder("\"" + script + "\"");
        foreach (string arg in args)
            line.Append(" \"").Append(arg).Append('"');
        Process.Start(new ProcessStartInfo(python, line.ToString())
        {
            UseShellExecute = false,
            WorkingDirectory = dir,
        });
        return 0;
    }
}
