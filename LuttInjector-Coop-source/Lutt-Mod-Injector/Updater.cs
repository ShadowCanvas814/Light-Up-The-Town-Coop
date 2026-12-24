using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Text.Json;
using System.Text.RegularExpressions;
using System.Threading.Tasks;

namespace LuttInjector;

record UpdateInfo(Version Version, string TagName, string DownloadUrl, string? Notes);

// Checks GitHub Releases for a newer build of this app and, if the user agrees, downloads and
// installs it. A running .exe can't overwrite its own file on Windows, so the install step
// drops the new build next to the current one and hands off to a tiny batch script that waits
// for this process to exit, swaps the files, and relaunches.
static class Updater
{
    const string Repo = "BadSignal-Software/Lutt-Mod-Injector";
    static readonly HttpClient http = new();

    static Updater()
    {
        http.DefaultRequestHeaders.UserAgent.ParseAdd("LuttInjector-Updater/1.0");
        http.DefaultRequestHeaders.Accept.ParseAdd("application/vnd.github+json");
        http.Timeout = TimeSpan.FromSeconds(15);
    }

    // Compare only Major.Minor.Build so a missing/odd Revision component never confuses the check
    // (release tags like "v4.1.0" parse with Revision = -1, assembly versions carry Revision = 0).
    static Version Normalize(Version v) => new(Math.Max(v.Major, 0), Math.Max(v.Minor, 0), Math.Max(v.Build, 0));

    public static async Task<UpdateInfo?> CheckAsync(Version currentVersion)
    {
        using var resp = await http.GetAsync($"https://api.github.com/repos/{Repo}/releases/latest");
        if (!resp.IsSuccessStatusCode) return null;   // no releases published yet, rate-limited, offline, etc.

        using var doc = JsonDocument.Parse(await resp.Content.ReadAsStringAsync());
        var root = doc.RootElement;
        var tag = root.TryGetProperty("tag_name", out var t) ? (t.GetString() ?? "") : "";

        var m = Regex.Match(tag, @"\d+(?:\.\d+){0,3}");
        if (!m.Success || !Version.TryParse(PadVersion(m.Value), out var remoteVersion)) return null;
        if (Normalize(remoteVersion).CompareTo(Normalize(currentVersion)) <= 0) return null;   // up to date

        // Releases now ship two .exe assets side by side (this C# build and the Rust build) - make
        // sure we only ever offer to replace *this* exe with another C# build, never with the Rust
        // one, however the assets happen to be ordered in the release.
        string? url = null;
        if (root.TryGetProperty("assets", out var assets))
        {
            var exeAssets = assets.EnumerateArray()
                .Select(a => (
                    Name: a.TryGetProperty("name", out var n) ? (n.GetString() ?? "") : "",
                    Url: a.TryGetProperty("browser_download_url", out var u) ? u.GetString() : null))
                .Where(a => a.Url != null && a.Name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
                .ToList();

            url = exeAssets.FirstOrDefault(a => !a.Name.Contains("rust", StringComparison.OrdinalIgnoreCase)).Url
                  ?? exeAssets.FirstOrDefault().Url;
        }
        if (url == null) return null;   // release exists but has no matching .exe asset to download yet

        var notes = root.TryGetProperty("body", out var b) ? b.GetString() : null;
        return new UpdateInfo(remoteVersion, tag, url, notes);
    }

    static string PadVersion(string v)
    {
        var parts = v.Split('.');
        return parts.Length >= 3 ? v : string.Join('.', parts.Concat(Enumerable.Repeat("0", 3 - parts.Length)));
    }

    public static async Task DownloadAndInstallAsync(string downloadUrl, Action<string> log)
    {
        var exePath = Environment.ProcessPath;
        if (string.IsNullOrEmpty(exePath)) throw new Exception("Could not determine the running exe's path.");
        var dir = Path.GetDirectoryName(exePath) ?? AppContext.BaseDirectory;
        var newExe = Path.Combine(dir, "LuttInjector.update.exe");

        log($"Downloading {downloadUrl}");
        using (var resp = await http.GetAsync(downloadUrl, HttpCompletionOption.ResponseHeadersRead))
        {
            resp.EnsureSuccessStatusCode();
            await using var fs = File.Create(newExe);
            await resp.Content.CopyToAsync(fs);
        }

        using (var f = File.OpenRead(newExe))
        {
            var header = new byte[2];
            if (f.Read(header, 0, 2) != 2 || header[0] != 'M' || header[1] != 'Z')
            {
                try { File.Delete(newExe); } catch { }
                throw new Exception("Downloaded file doesn't look like a valid .exe.");
            }
        }
        log("Download verified. Handing off to the updater...");

        var script = Path.Combine(Path.GetTempPath(), "LuttInjector_update_" + Guid.NewGuid().ToString("N") + ".bat");
        var pid = Environment.ProcessId;
        File.WriteAllText(script,
            "@echo off\r\n" +
            "set tries=0\r\n" +
            ":wait\r\n" +
            $"tasklist /fi \"PID eq {pid}\" | find \"{pid}\" >nul\r\n" +
            "if not errorlevel 1 (\r\n" +
            "  set /a tries+=1\r\n" +
            "  if %tries% GEQ 30 goto giveup\r\n" +
            "  timeout /t 1 /nobreak >nul\r\n" +
            "  goto wait\r\n" +
            ")\r\n" +
            "set tries=0\r\n" +
            ":replace\r\n" +
            $"move /y \"{newExe}\" \"{exePath}\" >nul 2>&1\r\n" +
            "if errorlevel 1 (\r\n" +
            "  set /a tries+=1\r\n" +
            "  if %tries% GEQ 30 goto giveup\r\n" +
            "  timeout /t 1 /nobreak >nul\r\n" +
            "  goto replace\r\n" +
            ")\r\n" +
            $"start \"\" \"{exePath}\"\r\n" +
            "goto cleanup\r\n" +
            ":giveup\r\n" +
            $"start \"\" \"{exePath}\"\r\n" +
            ":cleanup\r\n" +
            "del \"%~f0\"\r\n");

        Process.Start(new ProcessStartInfo("cmd.exe", $"/c \"{script}\"")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            WindowStyle = ProcessWindowStyle.Hidden,
        });
    }
}
