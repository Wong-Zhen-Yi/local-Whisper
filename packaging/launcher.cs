// "Whisper flow.exe": starts Local Dictation from the repository's current source, so pulling new commits
// updates the app without rebuilding the exe. build_exe.cmd compiles it into the repository root.
using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Windows.Forms;

static class Launcher
{
    const string Starter = "Start Local Dictation.cmd";

    [STAThread]
    static int Main()
    {
        string repo = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\');
        if (!File.Exists(Path.Combine(repo, Starter)))
        {
            MessageBox.Show("Keep Whisper flow.exe in the Local Dictation repository folder, next to " + Starter + ".",
                            "Whisper flow", MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }

        string pythonw = Path.Combine(repo, @".venv\Scripts\pythonw.exe");
        ProcessStartInfo start;
        if (IsReady(repo, pythonw))
        {
            // A running session with older code closes itself and this launch takes over.
            start = new ProcessStartInfo(pythonw, "-m local_dictation") { UseShellExecute = false };
        }
        else
        {
            // New or changed dependencies: the source launcher installs them in a visible console, then starts.
            string cmd = Environment.GetEnvironmentVariable("ComSpec") ?? "cmd.exe";
            start = new ProcessStartInfo(cmd, "/c \"\"" + Path.Combine(repo, Starter) + "\"\"") { UseShellExecute = true };
        }
        start.WorkingDirectory = repo;
        try
        {
            Process.Start(start);
        }
        catch (Exception error)
        {
            MessageBox.Show("Couldn't start Local Dictation.\n\n" + error.Message, "Whisper flow",
                            MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
        return 0;
    }

    // Same check as the source launcher: the ready marker holds a copy of the uv.lock it was installed from.
    static bool IsReady(string repo, string pythonw)
    {
        string marker = Path.Combine(repo, @".venv\.local-dictation-ready");
        string lockFile = Path.Combine(repo, "uv.lock");
        try
        {
            return File.Exists(pythonw) && File.ReadAllBytes(marker).SequenceEqual(File.ReadAllBytes(lockFile));
        }
        catch (IOException)
        {
            return false;
        }
        catch (UnauthorizedAccessException)
        {
            return false;
        }
    }
}
