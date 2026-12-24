using System.Diagnostics;
using System.Reflection;
using System.Text.Json;
using System.Text.RegularExpressions;
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;
using System.Drawing;
using System.Windows.Forms.Integration;
using WpfMediaElement = System.Windows.Controls.MediaElement;

namespace LuttInjector;

// ───────────────────────── UI ─────────────────────────
// Front end only. All install / uninstall work is still done by Installer (Program.cs), unchanged.
class MainForm : Form
{
    readonly Config cfg;
    readonly ChristmasLights lights = ChristmasLights.Load();
    readonly CozyButton settingsBtn = new() { Text = "settings", Fill = Cozy.Lavender, Tilt = 0f, FontSize = 15f };

    readonly CozyCanvas canvas = new() { Dock = DockStyle.Fill };

    // native text controls (opaque, sit on top of the painted cards)
    readonly TextBox pathBox = new()
    {
        BorderStyle = BorderStyle.None,
        BackColor = Cozy.Card,
        ForeColor = Cozy.Cream,
        Font = Cozy.ButtonFaceNative(10.5f),
        PlaceholderText = "…\\Binaries\\Win64"
    };
    readonly RichTextBox logBox = new()
    {
        BorderStyle = BorderStyle.None,
        BackColor = Cozy.Card,
        ForeColor = Color.FromArgb(231, 221, 209),
        Font = Cozy.ButtonFaceNative(9.5f),
        ReadOnly = true,
        DetectUrls = false,
        HideSelection = false,
        ScrollBars = RichTextBoxScrollBars.Vertical
    };

    // painted widgets
    readonly ModList list = new();
    readonly CozyButton browseBtn  = new() { Text = "browse…",               Fill = Cozy.Tan,      Tilt = 1.6f,  FontSize = 19f };
    readonly CozyButton installBtn = new() { Text = "install / update",      Fill = Cozy.Violet,   Tilt = -1.4f, FontSize = 21f };
    readonly CozyButton uninstallBtn = new() { Text = "uninstall",           Fill = Cozy.Salmon,   Tilt = 1.2f,  FontSize = 21f };
    readonly CozyButton ue4ssBtn   = new() { Text = "install / repair ue4ss", Fill = Cozy.Olive,    Tilt = -1.0f, FontSize = 21f };
    readonly CozyButton addBtn     = new() { Text = "add repo…",             Fill = Cozy.Tan,      Tilt = 1.6f,  FontSize = 21f };
    readonly CozyButton launchBtn  = new() { Text = "launch game",           Fill = Cozy.Lavender, Tilt = -1.2f, FontSize = 21f };
    readonly CozyButton copyBtn    = new() { Text = "copy log",              Fill = Cozy.Tan,      Tilt = 1.0f,  FontSize = 21f };
    readonly LogoIcon logoIcon = new() { Url = "https://github.com/BadSignal-Software" };
    readonly CozyButton githubBtn = new() { Text = "GitHub", Fill = Cozy.Tan, Tilt = 0f, FontSize = 15f };

    const string TitleText = "L\u0131ght Up The Town"; // dotless \u0131: the candle flame is the dot of the "i"

    // layout (logical pixels) shared with the painter
    PointF titlePos;
    float subY, folderLabelY, modsLabelY, logLabelY;
    Rectangle pathCard, logCard;
    bool busy;
    readonly string versionText;

    public MainForm()
    {
        Text = "Light Up The Town – Mod Injector";
        try
        {
            using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("app-icon.ico");
            if (s != null) Icon = new Icon(s);
        }
        catch { }
        Cozy.Dpi = DeviceDpi / 96f;
        BackColor = Cozy.BgTop;
        DoubleBuffered = true;
        StartPosition = FormStartPosition.CenterScreen;
        ClientSize = new Size(Cozy.Dev(940), Cozy.Dev(740));
        MinimumSize = SizeFromClientSize(new Size(Cozy.Dev(860), Cozy.Dev(660)));

        var ver = Assembly.GetExecutingAssembly().GetName().Version;
        versionText = ver == null ? "" : $"v{ver.Major}.{ver.Minor}.{ver.Build}";

        cfg = LoadConfig();

        canvas.Controls.Add(pathBox);
        canvas.Controls.Add(logBox);
        foreach (var w in new Widget[] { list, browseBtn, installBtn, uninstallBtn, ue4ssBtn, addBtn, launchBtn, copyBtn, logoIcon, githubBtn, settingsBtn })
            canvas.Widgets.Add(w);
        Controls.Add(canvas);

        canvas.Overlay = DrawScene;
        canvas.Resize += (_, _) => DoLayout();
        logBox.HandleCreated += (_, _) => Win.DarkScroll(logBox);

        settingsBtn.Click += () => {
            var rust=Path.Combine(AppContext.BaseDirectory,"LuttInjectorRust.exe");
            if (lights.Edit(this,canvas,!busy && File.Exists(rust)) && !busy) SwitchToRust(rust);
        };
        browseBtn.Click += () =>
        {
            using var d = new FolderBrowserDialog { Description = "Select the Win64 folder of Light Up The Town" };
            if (d.ShowDialog(this) == DialogResult.OK) pathBox.Text = d.SelectedPath;
        };
        installBtn.Click += async () => await Run(install: true);
        uninstallBtn.Click += async () => await Run(install: false);
        ue4ssBtn.Click += async () => await RunUE4SS();
        addBtn.Click += () => AddRepo();
        launchBtn.Click += () =>
            Process.Start(new ProcessStartInfo($"steam://rungameid/{cfg.steamAppId}") { UseShellExecute = true });
        githubBtn.Click += () =>
            Process.Start(new ProcessStartInfo("https://github.com/BadSignal-Software/Lutt-Mod-Injector") { UseShellExecute = true });
        copyBtn.Click += async () =>
        {
            if (logBox.TextLength == 0) return;
            Clipboard.SetText(logBox.Text);
            copyBtn.Text = "copied!";
            await Task.Delay(1400);
            copyBtn.Text = "copy log";
        };

        RefreshList();
        var found = GameLocator.FindWin64(cfg.gameFolderName);
        if (found != null) { pathBox.Text = found; Log("Found game: " + found); }
        else Log("Could not auto-detect the game. Use Browse… to pick the Win64 folder.");
        Log("Tip: run the game once after installing the loader so UE4SS generates its folders.");

        StartIntro();   // overlays the clip on top of the (already-built) menu, then removes itself

        // update check removed: it would replace this build with the stock injector   // silent background check; only interrupts the user if one is found
    }

    // ── auto-update ──
    async Task CheckForUpdatesAsync()
    {
        UpdateInfo? info;
        try
        {
            var ver = Assembly.GetExecutingAssembly().GetName().Version ?? new Version(0, 0, 0);
            info = await Updater.CheckAsync(ver);
        }
        catch (Exception e) { Log("Update check failed: " + e.Message); return; }
        if (info == null) return;

        if (InvokeRequired) { BeginInvoke(() => OfferUpdate(info)); return; }
        OfferUpdate(info);
    }

    void OfferUpdate(UpdateInfo info)
    {
        Log($"Update available: v{info.Version} (you have {versionText}).");
        var notes = string.IsNullOrWhiteSpace(info.Notes) ? "" : "\n\n" + Truncate(info.Notes!.Trim(), 240);
        bool yes = CozyDialog.Confirm(this,
            $"A new version (v{info.Version}) is available.{notes}\n\nDownload and install it now? " +
            "The app will close and reopen on the new version.",
            "Update available");
        if (!yes) { Log("Update postponed."); return; }
        _ = DoUpdateAsync(info);
    }

    static string Truncate(string s, int max) => s.Length <= max ? s : s[..max].TrimEnd() + "…";

    async Task DoUpdateAsync(UpdateInfo info)
    {
        SetBusy(true);
        try
        {
            Log($"=== Updating to v{info.Version} ===");
            await Updater.DownloadAndInstallAsync(info.DownloadUrl, Log);
            Log("Restarting...");
            Application.Exit();
        }
        catch (Exception e)
        {
            Log("ERROR (update): " + e.Message);
            CozyDialog.Info(this, "Update failed:\n\n" + e.Message, "Update failed");
        }
        finally { SetBusy(false); }
    }

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        Win.StyleTitleBar(Handle);
    }

    // ── intro clip: plays inline in this same window, then reveals the menu already built underneath ──
    ElementHost? introHost;
    WpfMediaElement? introMedia;
    System.Windows.Forms.Timer? introFailSafe;
    string? introTempFile;
    bool introEnded;

    void StartIntro()
    {
        try
        {
            using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("intro.mp4");
            if (s == null) return;                      // nothing embedded - show the menu immediately
            introTempFile = Path.Combine(Path.GetTempPath(), "LuttInjector_intro.mp4");
            using (var fs = File.Create(introTempFile)) s.CopyTo(fs);
        }
        catch { return; }

        introMedia = new WpfMediaElement
        {
            LoadedBehavior = System.Windows.Controls.MediaState.Manual,
            UnloadedBehavior = System.Windows.Controls.MediaState.Manual,
            Stretch = System.Windows.Media.Stretch.Uniform,
            Focusable = true,
        };
        introMedia.MediaEnded += (_, _) => EndIntro();
        introMedia.MediaFailed += (_, e) => { Log("Intro clip failed to play: " + (e.ErrorException?.Message ?? "unknown error")); EndIntro(); };
        introMedia.MouseDown += (_, _) => EndIntro();    // click to skip
        introMedia.KeyDown += (_, _) => EndIntro();      // any key to skip

        introHost = new ElementHost { Dock = DockStyle.Fill, BackColor = Color.Black, Child = introMedia };
        Controls.Add(introHost);
        introHost.BringToFront();

        introFailSafe = new System.Windows.Forms.Timer { Interval = 20_000 }; // never hang on a bad clip
        introFailSafe.Tick += (_, _) => EndIntro();

        // Don't call Play() yet: the ElementHost has no window handle until this Form is actually shown,
        // and starting playback before that exists is silently ignored. Defer it to Load.
        Load += PlayIntroOnLoad;
    }

    void PlayIntroOnLoad(object? sender, EventArgs e)
    {
        Load -= PlayIntroOnLoad;
        if (introMedia == null || introTempFile == null) return;
        try
        {
            introMedia.Source = new Uri(introTempFile);
            introMedia.Play();
            introFailSafe?.Start();
            BeginInvoke(() => introMedia?.Focus());      // so a key-press skip works once it's realized
        }
        catch (Exception ex) { Log("Intro clip failed to start: " + ex.Message); EndIntro(); }
    }

    void EndIntro()
    {
        if (introEnded) return;
        introEnded = true;
        if (InvokeRequired) { BeginInvoke(EndIntro); return; }

        introFailSafe?.Stop(); introFailSafe?.Dispose(); introFailSafe = null;
        if (introMedia != null) { try { introMedia.Stop(); introMedia.Close(); } catch { } introMedia = null; }
        if (introHost != null) { Controls.Remove(introHost); introHost.Dispose(); introHost = null; }
        if (introTempFile != null) { try { File.Delete(introTempFile); } catch { } introTempFile = null; }

    }

    void SwitchToRust(string rustExe)
    {
        var exeDir=AppContext.BaseDirectory;
        try
        {
            Process.Start(new ProcessStartInfo(rustExe) { UseShellExecute = true, WorkingDirectory = exeDir });
            Application.Exit();
        }
        catch (Exception ex)
        {
            Log("Could not launch the Rust version: " + ex.Message);
            CozyDialog.Info(this, "Could not launch the Rust version:\n\n" + ex.Message, "Launch failed");
        }
    }

    protected override void OnFormClosed(FormClosedEventArgs e)
    {
        EndIntro();   // clean up the temp file / WPF content if the window is closed mid-clip
        base.OnFormClosed(e);
    }

    // ── layout ──
    void DoLayout()
    {
        float k = Cozy.Dpi;
        int W = (int)(canvas.ClientSize.Width / k), H = (int)(canvas.ClientSize.Height / k);
        if (W < 100 || H < 100) return;
        const int M = 32;

        var titleFont = Cozy.Hand(44f, FontStyle.Bold);
        var subFont = Cozy.Hand(20f);

        // Measure the title's actual height instead of guessing an offset: that
        // way the subtitle always clears its descenders, whichever font is loaded.
        float titleH;
        using (var probe = Graphics.FromHwnd(IntPtr.Zero))
            titleH = probe.MeasureString(TitleText, titleFont, int.MaxValue, Cozy.Typo).Height;

        titlePos = new PointF(M, 14);
        subY = titlePos.Y + titleH + 2;
        int y = (int)(subY + subFont.Height) + 4;

        folderLabelY = y;
        y += 26;

        // game folder row
        const int browseW = 160, rowH = 48;
        pathCard = new Rectangle(M, y, W - M * 2 - browseW - 14, rowH);
        browseBtn.Bounds = new Rectangle(W - M - browseW, y - 3, browseW, rowH + 6);
        y += rowH + 24;

        int bodyTop = y, bodyBottom = H - 28;

        // right column: the staggered menu buttons
        const int rightW = 320;
        int colX = W - M - rightW;
        var menu = new[] { installBtn, uninstallBtn, ue4ssBtn, addBtn, launchBtn, copyBtn };
        int[] stagger = { 12, 42, 0, 34, 14, 44 };
        int gap = 12;
        const int badgeClearance = 58;   // keep the menu column clear of the GitHub badge, bottom-right
        int menuBottom = bodyBottom - badgeClearance;
        int bh = Math.Clamp((menuBottom - bodyTop - gap * 5) / 6, 42, 58);
        for (int i = 0; i < menu.Length; i++)
            menu[i].Bounds = new Rectangle(colX + stagger[i], bodyTop + i * (bh + gap), rightW - 52, bh);

        // left column: mods + log
        int lx = M, lw = colX - 26 - M;
        modsLabelY = bodyTop;
        int listTop = bodyTop + 32;
        int ideal = Math.Max(110, list.Items.Count * (ModList.RowH + ModList.Gap) - ModList.Gap + ModList.Pad * 2);
        int cap = (int)((bodyBottom - listTop) * 0.55);
        int listH = Math.Max(110, Math.Min(ideal, cap));
        list.Bounds = new Rectangle(lx, listTop, lw, listH);

        logLabelY = listTop + listH + 12;
        int logTop = (int)logLabelY + 32;
        logCard = new Rectangle(lx, logTop, lw, Math.Max(80, bodyBottom - logTop));

        // Bottom-right footer, left to right: logo, settings, GitHub.
        const int badgeH = 34, iconW = 34, btnW = 92, gapX = 10, settingsW = 108;
        int footerY = H - 16 - badgeH;
        githubBtn.Bounds = new Rectangle(W - M - btnW, footerY, btnW, badgeH);
        settingsBtn.Bounds = new Rectangle(githubBtn.Bounds.Left - gapX - settingsW, footerY, settingsW, badgeH);
        logoIcon.Bounds = new Rectangle(settingsBtn.Bounds.Left - gapX - iconW, footerY, iconW, badgeH);

        // native controls (device pixels)
        var pr = Cozy.Dev(pathCard);
        pathBox.Width = pr.Width - Cozy.Dev(44);
        pathBox.Left = pr.Left + Cozy.Dev(22);
        pathBox.Top = pr.Top + (pr.Height - pathBox.Height) / 2;

        logBox.Bounds = Cozy.Dev(new Rectangle(logCard.X + 18, logCard.Y + 14, logCard.Width - 36, logCard.Height - 28));
        canvas.Invalidate();
    }

    // ── painting of everything that isn't a widget ──
    void DrawScene(Graphics g, CozyCanvas c)
    {
        lights.Paint(g, c.LogicalSize);
        float t = c.Time;
        var titleFont = Cozy.Hand(44f, FontStyle.Bold);
        var subFont = Cozy.Hand(20f);
        var labelFont = Cozy.ButtonFace(19f);

        // title (soft shadow + white), with a candle flame flickering above the "i" of "Light"
        using (var sh = new SolidBrush(Color.FromArgb(110, 0, 0, 0)))
            g.DrawString(TitleText, titleFont, sh, titlePos.X + 3, titlePos.Y + 4, Cozy.Typo);
        using (var wh = new SolidBrush(Color.White))
            g.DrawString(TitleText, titleFont, wh, titlePos.X, titlePos.Y, Cozy.Typo);

        float lineH = titleFont.Height;
        float wL = g.MeasureString("L", titleFont, PointF.Empty, Cozy.Typo).Width;
        float wLi = g.MeasureString("L\u0131", titleFont, PointF.Empty, Cozy.Typo).Width;
        float fx = titlePos.X + (wL + wLi) / 2f;
        float fh = lineH * 0.30f * (1f + 0.07f * MathF.Sin(t * 9f) + 0.04f * MathF.Sin(t * 23f + 1f));
        float fw = lineH * 0.30f * 0.42f;
        float fBase = titlePos.Y + lineH * 0.31f; // sits where the i's dot would be
        float sway = 1.6f * MathF.Sin(t * 5f);
        Cozy.Glow(g, fx, fBase - fh * 0.4f, fh * 1.7f, Color.FromArgb(255, 160, 50), 85);
        Cozy.Flame(g, fx, fBase, fw, fh, sway, Color.FromArgb(255, 176, 56));
        Cozy.Flame(g, fx, fBase - 1f, fw * 0.5f, fh * 0.55f, sway * 0.5f, Color.FromArgb(255, 236, 170));

        // subtitle
        using (var sb = new SolidBrush(Color.FromArgb(205, 198, 244)))
            g.DrawString(busy ? "mod injector  ·  tidying up your mods…" : "mod injector", subFont, sb, titlePos.X + 4, subY);

        // version, top right
        if (versionText.Length > 0)
        {
            var vf = Cozy.ButtonFace(13f, FontStyle.Bold);
            using var vb = new SolidBrush(Cozy.Muted);
            var size = g.MeasureString(versionText, vf);
            g.DrawString(versionText, vf, vb, c.LogicalSize.Width - 32 - size.Width, 14);
        }

        // section labels
        using (var lb = new SolidBrush(Cozy.CreamDim))
        {
            g.DrawString("game folder  (…\\Binaries\\Win64)", labelFont, lb, pathCard.X + 6, folderLabelY);
            g.DrawString("mods", labelFont, lb, list.Bounds.X + 6, modsLabelY);
            g.DrawString("log", labelFont, lb, logCard.X + 6, logLabelY);
        }

        // cards behind the native text boxes
        Cozy.CardPanel(g, pathCard, 22f, pathBox.Focused);
        Cozy.CardPanel(g, logCard, 22f, false);
    }

    // ── config / list ──
    static Config LoadConfig()
    {
        var opts = new JsonSerializerOptions { PropertyNameCaseInsensitive = true };
        // External mods.json next to the exe overrides the embedded one.
        var ext = Path.Combine(AppContext.BaseDirectory, "mods.json");
        string json;
        if (File.Exists(ext)) json = File.ReadAllText(ext);
        else
        {
            using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("mods.json")!;
            using var r = new StreamReader(s);
            json = r.ReadToEnd();
        }
        return JsonSerializer.Deserialize<Config>(json, opts)!;
    }

    void RefreshList()
    {
        var old = list.Items.Select(i => i.Checked).ToList();
        list.Items.Clear();
        for (int i = 0; i < cfg.mods.Count; i++)
        {
            var m = cfg.mods[i];
            list.Items.Add(new ModList.Item
            {
                Name = m.name,
                Note = m.note ?? "",
                Repo = m.repo,
                Checked = i < old.Count ? old[i] : m.repo != "bundled/legacy"
            });
        }
        if (list.SelectedIndex >= list.Items.Count) list.SelectedIndex = -1;
        DoLayout();
    }

    static Color LogColor(string s)
    {
        if (s.StartsWith("===")) return Color.FromArgb(190, 186, 245);                       // section headers
        if (s.Contains("ERROR") || s.StartsWith("FAILED")) return Color.FromArgb(240, 160, 140);
        if (s.Contains("WARNING") || s.StartsWith("NOTE")) return Color.FromArgb(226, 214, 140);
        if (s.StartsWith("OK:") || s.StartsWith("Done") || s.StartsWith("Installed") || s.StartsWith("Found game"))
            return Color.FromArgb(172, 214, 156);
        return Color.FromArgb(231, 221, 209);
    }

    void Log(string s)
    {
        if (InvokeRequired) { Invoke(() => Log(s)); return; }
        logBox.SelectionStart = logBox.TextLength;
        logBox.SelectionLength = 0;
        logBox.SelectionColor = LogColor(s);
        logBox.AppendText(s + Environment.NewLine);
        logBox.SelectionColor = logBox.ForeColor;
        logBox.SelectionStart = logBox.TextLength;
        logBox.ScrollToCaret();
    }

    void AddRepo()
    {
        var url = CozyDialog.Prompt(this, "Add repo", "GitHub repo (owner/repo or full URL):");
        if (string.IsNullOrWhiteSpace(url)) return;
        var m = Regex.Match(url, @"(?:github\.com/)?([\w.\-]+/[\w.\-]+?)(?:\.git)?/?$");
        if (!m.Success) { CozyDialog.Info(this, "Couldn't parse that repo."); return; }
        var repo = m.Groups[1].Value;
        cfg.mods.Add(new ModDef(repo.Split('/')[1].Replace('-', ' '), repo, "Custom repo"));
        RefreshList();
    }

    // ── actions ──
    async Task Run(bool install)
    {
        var win64 = pathBox.Text.Trim();
        if (!Directory.Exists(win64)) { CozyDialog.Info(this, "Pick a valid game Win64 folder first."); return; }
        if (Process.GetProcessesByName("LightUpTheTown-Win64-Shipping").Length > 0)
        { CozyDialog.Info(this, "Close the game before installing or removing mods."); return; }

        var selected = list.Items.Select((it, i) => (it, i)).Where(x => x.it.Checked)
                           .Select(x => cfg.mods[x.i]).ToList();
        var legacy = selected.RemoveAll(m => m.repo == "bundled/legacy") > 0;
        if (selected.Count == 0) { CozyDialog.Info(this, "Tick at least one mod."); return; }

        SetBusy(true);
        try
        {
            var inst = new Installer(win64, Log) { DisableLegacy = legacy };
            if (install && selected.Any(m => m.repo != "bundled/coop"))
            {
                try { await inst.EnsureUE4SSAsync(force: false); }
                catch (Exception e) { Log($"ERROR (UE4SS): {e.Message}"); }
            }
            var ok = new List<string>(); var failed = new List<string>();
            foreach (var mod in selected)
            {
                try
                {
                    if (install) await inst.InstallAsync(mod, cfg.branch);
                    else if (mod.repo == "bundled/coop") await inst.RemoveCoopAsync();
                    else inst.Uninstall(mod);
                    ok.Add(mod.name);
                }
                catch (Exception e) { Log($"ERROR ({mod.name}): {e.Message}"); failed.Add(mod.name); }
            }
            Log("----- Summary -----");
            foreach (var n in ok) Log("OK:     " + n);
            foreach (var n in failed) Log("FAILED: " + n);
            if (failed.Count > 0)
                CozyDialog.Info(this, "These did NOT install:\n\n" + string.Join("\n", failed) +
                                "\n\nSee the log window for the reason.", "Some mods failed");
        }
        finally { SetBusy(false); }
    }

    async Task RunUE4SS()
    {
        var win64 = pathBox.Text.Trim();
        if (!Directory.Exists(win64)) { CozyDialog.Info(this, "Pick a valid game Win64 folder first."); return; }
        if (Process.GetProcessesByName("LightUpTheTown-Win64-Shipping").Length > 0)
        { CozyDialog.Info(this, "Close the game first."); return; }
        SetBusy(true);
        try { await new Installer(win64, Log).EnsureUE4SSAsync(force: true); }
        catch (Exception e) { Log($"ERROR (UE4SS): {e.Message}"); }
        finally { SetBusy(false); }
    }

    void SetBusy(bool b)
    {
        busy = b;
        installBtn.Enabled = uninstallBtn.Enabled = ue4ssBtn.Enabled = addBtn.Enabled = !b;
        UseWaitCursor = b;
        canvas.Invalidate();
    }
}
