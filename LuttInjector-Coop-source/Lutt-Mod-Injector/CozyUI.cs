using System.Diagnostics;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Reflection;
using System.Runtime.InteropServices;
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;
using System.Drawing;

namespace LuttInjector;

// ════════════════════════════════════════════════════════════════════════════
//  Cozy UI toolkit – gives the injector the look of the Light Up The Town menu:
//  warm dark lantern-lit background, chunky pastel buttons with a cream outline,
//  handwritten lettering.  Pure presentation: nothing in here touches the installer.
//
//  All layout numbers are "logical pixels" (96 dpi); CozyCanvas scales them to the screen.
// ════════════════════════════════════════════════════════════════════════════

static class Cozy
{
    // ── palette (sampled by eye from the game's main menu) ──
    public static readonly Color BgTop    = Color.FromArgb(41, 24, 30);
    public static readonly Color BgBottom = Color.FromArgb(22, 15, 32);
    public static readonly Color Cream    = Color.FromArgb(255, 249, 238);
    public static readonly Color CreamDim = Color.FromArgb(214, 198, 180);
    public static readonly Color Muted    = Color.FromArgb(176, 160, 150);
    public static readonly Color Card     = Color.FromArgb(37, 26, 40);   // solid: sits behind native text boxes

    public static readonly Color Violet   = Color.FromArgb(143, 132, 217); // "new game"
    public static readonly Color Lavender = Color.FromArgb(178, 176, 232); // "continue"
    public static readonly Color Olive    = Color.FromArgb(190, 189, 126); // "settings"
    public static readonly Color Salmon   = Color.FromArgb(217, 152, 136); // "quit"
    public static readonly Color Tan      = Color.FromArgb(201, 184, 160); // "mods"

    /// <summary>Screen scale (1.0 = 96 dpi). Set once by the main window.</summary>
    public static float Dpi = 1f;
    public static int Dev(int logical) => (int)Math.Round(logical * Dpi);
    public static Rectangle Dev(Rectangle r) =>
        new(Dev(r.X), Dev(r.Y), Dev(r.Width), Dev(r.Height));

    // ── fonts ──
    // Handwritten face: drop "ui-font.ttf" (or .otf) next to the exe to use any font you like
    // (e.g. the game's own font). Otherwise the first installed of Ink Free / Segoe Print / Comic Sans is used.
    static PrivateFontCollection? privateFonts;
    static GCHandle handFontMemory;
    static string? handFamily;
    static readonly Dictionary<string, Font> fontCache = new();

    static string ResolveHandFamily()
    {
        // 1) external override: drop "ui-font.ttf/.otf" next to the exe to use any font you like.
        try
        {
            var dirs = new[]
            {
                Path.GetDirectoryName(Environment.ProcessPath) ?? AppContext.BaseDirectory,
                AppContext.BaseDirectory
            };
            foreach (var dir in dirs)
                foreach (var file in new[] { "ui-font.ttf", "ui-font.otf" })
                {
                    var path = Path.Combine(dir, file);
                    if (!File.Exists(path)) continue;
                    var pfc = new PrivateFontCollection();
                    pfc.AddFontFile(path);
                    if (pfc.Families.Length > 0) { privateFonts = pfc; return pfc.Families[0].Name; }
                }
        }
        catch { }

        // 2) bundled title font (Baloo 2 ExtraBold) — always available, so the title
        // and "mod injector" subtitle don't depend on what happens to be installed.
        try
        {
            using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("title-font.ttf");
            if (s != null)
            {
                using var ms = new MemoryStream();
                s.CopyTo(ms);
                var bytes = ms.ToArray();
                // Pinned for the app's lifetime: PrivateFontCollection.AddMemoryFont needs the
                // buffer to stay valid for as long as the collection (kept forever here) is used.
                handFontMemory = GCHandle.Alloc(bytes, GCHandleType.Pinned);
                var pfc = new PrivateFontCollection();
                pfc.AddMemoryFont(handFontMemory.AddrOfPinnedObject(), bytes.Length);
                if (pfc.Families.Length > 0) { privateFonts = pfc; return pfc.Families[0].Name; }
            }
        }
        catch { }

        // 3) last-resort system fallback, if the bundled font somehow failed to load.
        try
        {
            using var installed = new InstalledFontCollection();
            var names = installed.Families.Select(f => f.Name).ToHashSet(StringComparer.OrdinalIgnoreCase);
            foreach (var n in new[] { "Ink Free", "Segoe Print", "Bradley Hand ITC", "Comic Sans MS" })
                if (names.Contains(n)) return n;
        }
        catch { }
        return "Segoe UI";
    }

    static Font MakeHand(float px, FontStyle style)
    {
        handFamily ??= ResolveHandFamily();
        foreach (var st in new[] { style, FontStyle.Regular, FontStyle.Bold })
        {
            try
            {
                if (privateFonts != null && privateFonts.Families.Length > 0)
                    return new Font(privateFonts.Families[0], px, st, GraphicsUnit.Pixel);
                return new Font(handFamily, px, st, GraphicsUnit.Pixel);
            }
            catch { /* style not available in this family – try the next one */ }
        }
        return new Font("Segoe UI", px, style, GraphicsUnit.Pixel);
    }

    /// <summary>Handwritten display font, size in logical pixels.</summary>
    public static Font Hand(float px, FontStyle style = FontStyle.Regular)
    {
        var key = $"H|{px}|{(int)style}";
        if (!fontCache.TryGetValue(key, out var f)) fontCache[key] = f = MakeHand(px, style);
        return f;
    }

    /// <summary>Plain readable UI font, size in logical pixels.</summary>
    public static Font Body(float px, FontStyle style = FontStyle.Regular)
    {
        var key = $"B|{px}|{(int)style}";
        if (!fontCache.TryGetValue(key, out var f))
            fontCache[key] = f = new Font("Segoe UI", px, style, GraphicsUnit.Pixel);
        return f;
    }

    /// <summary>Largest handwritten font (not above px) whose text fits in maxWidth.</summary>
    public static Font FitHand(Graphics g, string text, float px, float maxWidth, FontStyle style = FontStyle.Regular)
    {
        for (var s = px; s > 9f; s -= 0.5f)
        {
            var f = Hand(s, style);
            if (g.MeasureString(text, f).Width <= maxWidth) return f;
        }
        return Hand(9f, style);
    }

    // ── button font ──
    // Chunky rounded "comic" face for button labels specifically (the handwritten
    // Hand() face above is for the title/subtitle/section labels and is untouched).
    // Resolution order: "button-font.ttf/.otf" next to the exe (drop in a different
    // font to override), else the bundled Fredoka SemiBold (Assets/button-font.ttf,
    // embedded as "button-font.ttf"), else fall back to the handwritten face so
    // there's always something sane on screen.
    static PrivateFontCollection? buttonFonts;
    static GCHandle buttonFontMemory;
    static string? buttonFamily;
    static bool buttonFamilyResolved;

    static string? ResolveButtonFamily()
    {
        try
        {
            var dirs = new[]
            {
                Path.GetDirectoryName(Environment.ProcessPath) ?? AppContext.BaseDirectory,
                AppContext.BaseDirectory
            };
            foreach (var dir in dirs)
                foreach (var file in new[] { "button-font.ttf", "button-font.otf" })
                {
                    var path = Path.Combine(dir, file);
                    if (!File.Exists(path)) continue;
                    var pfc = new PrivateFontCollection();
                    pfc.AddFontFile(path);
                    if (pfc.Families.Length > 0) { buttonFonts = pfc; return pfc.Families[0].Name; }
                }

            using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("button-font.ttf");
            if (s != null)
            {
                using var ms = new MemoryStream();
                s.CopyTo(ms);
                var bytes = ms.ToArray();
                // PrivateFontCollection.AddMemoryFont needs the buffer pinned for as
                // long as the collection is used, so it's kept alive for the app's lifetime.
                buttonFontMemory = GCHandle.Alloc(bytes, GCHandleType.Pinned);
                var pfc = new PrivateFontCollection();
                pfc.AddMemoryFont(buttonFontMemory.AddrOfPinnedObject(), bytes.Length);
                if (pfc.Families.Length > 0) { buttonFonts = pfc; return pfc.Families[0].Name; }
            }
        }
        catch { }
        return null;
    }

    static Font MakeButton(float px, FontStyle style)
    {
        if (!buttonFamilyResolved) { buttonFamily = ResolveButtonFamily(); buttonFamilyResolved = true; }
        if (buttonFamily != null)
        {
            foreach (var st in new[] { style, FontStyle.Regular, FontStyle.Bold })
            {
                try { return new Font(buttonFonts!.Families[0], px, st, GraphicsUnit.Pixel); }
                catch { /* style not available – try the next one */ }
            }
        }
        return MakeHand(px, style);   // sane fallback if the bundled font can't load
    }

    /// <summary>Chunky rounded button-label font, size in logical pixels.</summary>
    public static Font ButtonFace(float px, FontStyle style = FontStyle.Regular)
    {
        var key = $"K|{px}|{(int)style}";
        if (!fontCache.TryGetValue(key, out var f)) fontCache[key] = f = MakeButton(px, style);
        return f;
    }

    /// <summary>Button-face font sized in points, for native WinForms controls (TextBox etc.) that don't
    /// go through the canvas' pixel-unit scaling.</summary>
    public static Font ButtonFaceNative(float pt, FontStyle style = FontStyle.Regular)
    {
        var key = $"N|{pt}|{(int)style}";
        if (!fontCache.TryGetValue(key, out var f))
        {
            if (!buttonFamilyResolved) { buttonFamily = ResolveButtonFamily(); buttonFamilyResolved = true; }
            Font built;
            try
            {
                built = buttonFamily != null
                    ? new Font(buttonFonts!.Families[0], pt, style, GraphicsUnit.Point)
                    : new Font("Segoe UI", pt, style, GraphicsUnit.Point);
            }
            catch { built = new Font("Segoe UI", pt, style, GraphicsUnit.Point); }
            fontCache[key] = f = built;
        }
        return f;
    }

    /// <summary>Largest button-face font (not above px) whose text fits in maxWidth.</summary>
    public static Font FitButton(Graphics g, string text, float px, float maxWidth, FontStyle style = FontStyle.Regular)
    {
        for (var s = px; s > 9f; s -= 0.5f)
        {
            var f = ButtonFace(s, style);
            if (g.MeasureString(text, f).Width <= maxWidth) return f;
        }
        return ButtonFace(9f, style);
    }

    // ── string formats ──
    public static readonly StringFormat Center = new()
    {
        Alignment = StringAlignment.Center,
        LineAlignment = StringAlignment.Center,
        Trimming = StringTrimming.EllipsisCharacter,
        FormatFlags = StringFormatFlags.NoWrap
    };
    public static readonly StringFormat CenterLeft = new()
    {
        Alignment = StringAlignment.Near,
        LineAlignment = StringAlignment.Center,
        Trimming = StringTrimming.EllipsisCharacter,
        FormatFlags = StringFormatFlags.NoWrap
    };
    public static readonly StringFormat Ellipsis = new()
    {
        Trimming = StringTrimming.EllipsisCharacter,
        FormatFlags = StringFormatFlags.NoWrap
    };
    public static readonly StringFormat Typo = (StringFormat)StringFormat.GenericTypographic.Clone();

    // ── colour helpers ──
    public static Color Mix(Color a, Color b, float t) => Color.FromArgb(
        (int)(a.A + (b.A - a.A) * t), (int)(a.R + (b.R - a.R) * t),
        (int)(a.G + (b.G - a.G) * t), (int)(a.B + (b.B - a.B) * t));
    public static Color Alpha(Color c, int a) => Color.FromArgb(Math.Clamp(a, 0, 255), c);
    public static Color Darken(Color c, float f) =>
        Color.FromArgb(c.A, (int)(c.R * f), (int)(c.G * f), (int)(c.B * f));

    // ── shapes ──
    /// <summary>Rounded rectangle with an individual radius per corner (gives the slightly wonky, hand-cut look).</summary>
    public static GraphicsPath Rounded(RectangleF r, float tl, float tr, float br, float bl)
    {
        float max = Math.Max(1f, Math.Min(r.Width, r.Height) / 2f);
        tl = Math.Clamp(tl, 1f, max); tr = Math.Clamp(tr, 1f, max);
        br = Math.Clamp(br, 1f, max); bl = Math.Clamp(bl, 1f, max);
        var p = new GraphicsPath();
        p.AddArc(r.Left, r.Top, tl * 2, tl * 2, 180, 90);
        p.AddArc(r.Right - tr * 2, r.Top, tr * 2, tr * 2, 270, 90);
        p.AddArc(r.Right - br * 2, r.Bottom - br * 2, br * 2, br * 2, 0, 90);
        p.AddArc(r.Left, r.Bottom - bl * 2, bl * 2, bl * 2, 90, 90);
        p.CloseFigure();
        return p;
    }
    public static GraphicsPath Rounded(RectangleF r, float radius) => Rounded(r, radius, radius, radius, radius);

    /// <summary>Soft round glow (bokeh / lantern light).</summary>
    public static void Glow(Graphics g, float cx, float cy, float radius, Color c, int alpha)
    {
        using var path = new GraphicsPath();
        path.AddEllipse(cx - radius, cy - radius, radius * 2, radius * 2);
        using var pgb = new PathGradientBrush(path)
        {
            CenterPoint = new PointF(cx, cy),
            CenterColor = Color.FromArgb(Math.Clamp(alpha, 0, 255), c),
            SurroundColors = new[] { Color.FromArgb(0, c) }
        };
        g.FillEllipse(pgb, cx - radius, cy - radius, radius * 2, radius * 2);
    }

    /// <summary>Candle flame: round base at (cx, baseY), tip leaning by 'sway'.</summary>
    public static void Flame(Graphics g, float cx, float baseY, float w, float h, float sway, Color col)
    {
        using var p = new GraphicsPath();
        var tip = new PointF(cx + sway, baseY - h);
        p.AddBezier(new PointF(cx, baseY), new PointF(cx + w * 0.8f, baseY), new PointF(cx + w * 0.6f, baseY - h * 0.55f), tip);
        p.AddBezier(tip, new PointF(cx - w * 0.6f, baseY - h * 0.55f), new PointF(cx - w * 0.8f, baseY), new PointF(cx, baseY));
        p.CloseFigure();
        using var br = new SolidBrush(col);
        g.FillPath(br, p);
    }

    /// <summary>Dark rounded panel with a cream outline – sits behind the native text boxes.</summary>
    public static void CardPanel(Graphics g, Rectangle r, float radius, bool bright)
    {
        using var p = Rounded(r, radius);
        using (var shadow = Rounded(new RectangleF(r.X, r.Y + 4, r.Width, r.Height), radius))
        using (var sb = new SolidBrush(Color.FromArgb(60, 0, 0, 0)))
            g.FillPath(sb, shadow);
        using (var fb = new SolidBrush(Card)) g.FillPath(fb, p);
        using var pen = new Pen(bright ? Cream : Alpha(CreamDim, 170), bright ? 3f : 2.5f) { LineJoin = LineJoin.Round };
        g.DrawPath(pen, p);
    }
}

// ───────────────────────── native helpers (title bar / scrollbars) ─────────────────────────
static class Win
{
    [DllImport("dwmapi.dll")]
    static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);

    [DllImport("uxtheme.dll", CharSet = CharSet.Unicode)]
    static extern int SetWindowTheme(IntPtr hwnd, string? subAppName, string? subIdList);

    static int Colorref(Color c) => c.R | (c.G << 8) | (c.B << 16);

    /// <summary>Dark title bar tinted to match the window (Win10 dark / Win11 caption colour). Silently ignored where unsupported.</summary>
    public static void StyleTitleBar(IntPtr hwnd)
    {
        try
        {
            int on = 1;
            DwmSetWindowAttribute(hwnd, 20, ref on, 4);   // immersive dark mode (Win10 20H1+)
            DwmSetWindowAttribute(hwnd, 19, ref on, 4);   // older builds
            int cap = Colorref(Cozy.BgTop);
            DwmSetWindowAttribute(hwnd, 35, ref cap, 4);  // caption colour (Win11)
            int border = Colorref(Cozy.BgTop);
            DwmSetWindowAttribute(hwnd, 34, ref border, 4);
            int txt = Colorref(Cozy.Cream);
            DwmSetWindowAttribute(hwnd, 36, ref txt, 4);  // caption text colour (Win11)
        }
        catch { }
    }

    /// <summary>Dark scrollbars for a native control.</summary>
    public static void DarkScroll(Control c)
    {
        try { SetWindowTheme(c.Handle, "DarkMode_Explorer", null); } catch { }
    }
}

// ───────────────────────── widgets ─────────────────────────
abstract class Widget
{
    public Rectangle Bounds;                 // logical pixels
    public bool Visible = true;
    public bool Enabled { get; set; } = true;
    public bool Hot, Pressed;
    public virtual Cursor Cursor => Cursors.Default;

    public abstract void Paint(Graphics g, CozyCanvas canvas);
    public virtual void MouseDown(Point p) { }
    public virtual void MouseUp(Point p) { }
    public virtual void MouseMove(Point p) { }
    public virtual void MouseWheel(int delta) { }
    public virtual void OnLeave() { }
}

/// <summary>Chunky pastel button with a cream outline, like the main-menu buttons.</summary>
sealed class CozyButton : Widget
{
    public string Text = "";
    public Color Fill = Cozy.Violet;
    public float Tilt;                       // degrees, small, for the hand-placed look
    public float FontSize = 20f;
    public event Action? Click;

    public override Cursor Cursor => Enabled ? Cursors.Hand : Cursors.Default;

    public override void MouseUp(Point p)
    {
        if (Enabled && Bounds.Contains(p)) Click?.Invoke();
    }

    public override void Paint(Graphics g, CozyCanvas canvas)
    {
        var b = Bounds;
        float cx = b.X + b.Width / 2f, cy = b.Y + b.Height / 2f;
        float w = b.Width - 10, h = b.Height - 10;      // leave room for shadow / hover growth
        var font = Cozy.FitButton(g, Text, FontSize, w - 40);

        float scale = !Enabled ? 1f : Pressed ? 0.97f : Hot ? 1.04f : 1f;
        float tilt = Hot && Enabled ? Tilt * 0.3f : Tilt;

        // corner radii vary a little per button (stable per label)
        var rnd = new Random(Text.Sum(ch => (int)ch));
        float r1 = h * (0.30f + 0.16f * (float)rnd.NextDouble());
        float r2 = h * (0.30f + 0.16f * (float)rnd.NextDouble());
        float r3 = h * (0.30f + 0.16f * (float)rnd.NextDouble());
        float r4 = h * (0.30f + 0.16f * (float)rnd.NextDouble());

        var state = g.Save();
        g.TranslateTransform(cx, cy + (Pressed && Enabled ? 2f : 0f));
        g.RotateTransform(tilt);
        g.ScaleTransform(scale, scale);

        var rect = new RectangleF(-w / 2f, -h / 2f, w, h);

        // soft drop shadow
        using (var sh = Cozy.Rounded(new RectangleF(rect.X, rect.Y + 5, rect.Width, rect.Height), r1, r2, r3, r4))
        using (var shBrush = new SolidBrush(Color.FromArgb(Enabled ? 80 : 40, 0, 0, 0)))
            g.FillPath(shBrush, sh);

        // thick cream outline
        var outline = !Enabled ? Cozy.Mix(Cozy.Cream, Cozy.BgBottom, 0.55f) : Hot ? Color.White : Cozy.Cream;
        using (var outer = Cozy.Rounded(rect, r1, r2, r3, r4))
        using (var ob = new SolidBrush(outline))
            g.FillPath(ob, outer);

        // coloured face with a lighter top band
        const float bw = 5f;
        var inner = RectangleF.Inflate(rect, -bw, -bw);
        var face = !Enabled ? Cozy.Mix(Fill, Color.FromArgb(70, 58, 72), 0.65f)
                 : Pressed ? Cozy.Darken(Fill, 0.92f)
                 : Hot ? Cozy.Mix(Fill, Color.White, 0.10f)
                 : Fill;
        using (var ip = Cozy.Rounded(inner, r1 - bw, r2 - bw, r3 - bw, r4 - bw))
        {
            using (var fb = new SolidBrush(face)) g.FillPath(fb, ip);
            var clipState = g.Save();
            g.SetClip(ip, CombineMode.Intersect);
            using (var hl = new SolidBrush(Color.FromArgb(Enabled ? 46 : 20, 255, 255, 255)))
                g.FillRectangle(hl, inner.X, inner.Y, inner.Width, inner.Height * 0.48f);
            g.Restore(clipState);
        }

        // lettering with a soft shadow
        var shadowRect = new RectangleF(rect.X, rect.Y + 2, rect.Width, rect.Height);
        using (var tsh = new SolidBrush(Color.FromArgb(Enabled ? 120 : 60, Cozy.Darken(Fill, 0.45f))))
            g.DrawString(Text, font, tsh, shadowRect, Cozy.Center);
        using (var tb = new SolidBrush(Enabled ? Cozy.Cream : Color.FromArgb(150, Cozy.Cream)))
            g.DrawString(Text, font, tb, rect, Cozy.Center);

        g.Restore(state);
    }
}

/// <summary>Plain clickable image (no card/outline) - used for the BadSignal Software logo.</summary>
sealed class LogoIcon : Widget
{
    public string Url = "";
    static Bitmap? bmp;

    static Bitmap? Bmp
    {
        get
        {
            if (bmp != null) return bmp;
            try
            {
                using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("badsignal-logo.png");
                if (s != null) bmp = new Bitmap(s);
            }
            catch { }
            return bmp;
        }
    }

    public override Cursor Cursor => string.IsNullOrEmpty(Url) ? Cursors.Default : Cursors.Hand;

    public override void MouseUp(Point p)
    {
        if (!Bounds.Contains(p) || string.IsNullOrEmpty(Url)) return;
        try { Process.Start(new ProcessStartInfo(Url) { UseShellExecute = true }); } catch { }
    }

    public override void Paint(Graphics g, CozyCanvas canvas)
    {
        var img = Bmp;
        if (img == null) return;
        var b = Bounds;
        float scale = Pressed ? 0.95f : Hot ? 1.05f : 1f;
        float cx = b.X + b.Width / 2f, cy = b.Y + b.Height / 2f;

        var state = g.Save();
        g.TranslateTransform(cx, cy);
        g.ScaleTransform(scale, scale);
        if (Hot && !string.IsNullOrEmpty(Url))
            Cozy.Glow(g, 0, 0, b.Width * 0.9f, Color.FromArgb(255, 230, 180), 60);
        g.DrawImage(img, -b.Width / 2f, -b.Height / 2f, b.Width, b.Height);
        g.Restore(state);
    }
}

/// <summary>Scrollable list of mod "cards" with a tick-box each (replaces the plain checked list box).</summary>/// <summary>Scrollable list of mod "cards" with a tick-box each (replaces the plain checked list box).</summary>
sealed class ModList : Widget
{
    public sealed class Item
    {
        public string Name = "";
        public string Note = "";
        public string Repo = "";
        public bool Checked = true;
    }

    public readonly List<Item> Items = new();
    public int SelectedIndex = -1;
    public event Action? SelectionChanged;

    public const int RowH = 64, Gap = 8, Pad = 3;
    int scroll, hotRow = -1, dragDy;
    bool dragging;

    public override Cursor Cursor => hotRow >= 0 ? Cursors.Hand : Cursors.Default;

    int ContentH => Items.Count == 0 ? 0 : Items.Count * (RowH + Gap) - Gap + Pad * 2;
    int MaxScroll => Math.Max(0, ContentH - Bounds.Height);
    bool NeedsBar => MaxScroll > 0;

    Rectangle RowRect(int i) => new(
        Bounds.X + Pad,
        Bounds.Y + Pad + i * (RowH + Gap) - scroll,
        Bounds.Width - Pad * 2 - (NeedsBar ? 14 : 0),
        RowH);

    Rectangle Thumb()
    {
        int trackY = Bounds.Y + 4, trackH = Bounds.Height - 8;
        int thumbH = Math.Max(36, trackH * Bounds.Height / Math.Max(1, ContentH));
        int max = MaxScroll;
        int thumbY = trackY + (max == 0 ? 0 : (trackH - thumbH) * scroll / max);
        return new Rectangle(Bounds.Right - 10, thumbY, 6, thumbH);
    }

    int RowAt(Point p)
    {
        for (int i = 0; i < Items.Count; i++)
            if (RowRect(i).Contains(p)) return i;
        return -1;
    }

    public override void MouseDown(Point p)
    {
        if (NeedsBar && Rectangle.Inflate(Thumb(), 8, 4).Contains(p))
        {
            dragging = true;
            dragDy = p.Y - Thumb().Y;
            return;
        }
        int i = RowAt(p);
        if (i < 0) return;
        SelectedIndex = i;
        Items[i].Checked = !Items[i].Checked;
        SelectionChanged?.Invoke();
    }

    public override void MouseUp(Point p) => dragging = false;

    public override void MouseMove(Point p)
    {
        if (dragging)
        {
            int trackY = Bounds.Y + 4, trackH = Bounds.Height - 8;
            int span = Math.Max(1, trackH - Thumb().Height);
            int newY = p.Y - dragDy - trackY;
            scroll = Math.Clamp(newY * MaxScroll / span, 0, MaxScroll);
            return;
        }
        hotRow = RowAt(p);
    }

    public override void OnLeave() { hotRow = -1; }

    public override void MouseWheel(int delta) =>
        scroll = Math.Clamp(scroll - delta / 120 * 48, 0, MaxScroll);

    public override void Paint(Graphics g, CozyCanvas canvas)
    {
        scroll = Math.Clamp(scroll, 0, MaxScroll);
        var nameFont = Cozy.ButtonFace(19f);
        var subFont = Cozy.ButtonFace(12.5f);
        int nameH = nameFont.Height + 2;

        var state = g.Save();
        g.SetClip(Bounds, CombineMode.Intersect);

        for (int i = 0; i < Items.Count; i++)
        {
            var r = RowRect(i);
            if (r.Bottom < Bounds.Top || r.Top > Bounds.Bottom) continue;
            var it = Items[i];
            bool sel = i == SelectedIndex, hot = i == hotRow;

            var rnd = new Random(i * 31 + 7);
            float c1 = 16f + 8f * (float)rnd.NextDouble();
            float c2 = 16f + 8f * (float)rnd.NextDouble();
            float c3 = 16f + 8f * (float)rnd.NextDouble();
            float c4 = 16f + 8f * (float)rnd.NextDouble();

            using (var card = Cozy.Rounded(r, c1, c2, c3, c4))
            {
                using (var fb = new SolidBrush(hot ? Color.FromArgb(246, 58, 42, 60) : Color.FromArgb(240, 41, 29, 43)))
                    g.FillPath(fb, card);
                using var pen = new Pen(sel ? Cozy.Cream : Cozy.Alpha(Cozy.CreamDim, 110), sel ? 3f : 2f)
                { LineJoin = LineJoin.Round };
                g.DrawPath(pen, card);
            }

            // tick-box
            var box = new RectangleF(r.X + 18, r.Y + (r.Height - 30) / 2f, 30, 30);
            using (var bp = Cozy.Rounded(box, 10f))
            {
                using (var bf = new SolidBrush(it.Checked ? Cozy.Violet : Color.FromArgb(30, 21, 32)))
                    g.FillPath(bf, bp);
                using var bpen = new Pen(Cozy.Cream, 2.5f) { LineJoin = LineJoin.Round };
                g.DrawPath(bpen, bp);
            }
            if (it.Checked)
            {
                using var ck = new Pen(Color.White, 3.6f)
                { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round };
                g.DrawLines(ck, new[]
                {
                    new PointF(box.X + 7.5f, box.Y + 15.5f),
                    new PointF(box.X + 13f,  box.Y + 21f),
                    new PointF(box.X + 23f,  box.Y + 9f)
                });
            }

            // name + note (selected card also shows the repo, like the old note line)
            float tx = r.X + 66, tw = r.Right - tx - 14;
            using (var nb = new SolidBrush(Cozy.Cream))
                g.DrawString(it.Name, nameFont, nb, new RectangleF(tx, r.Y + 7, tw, nameH), Cozy.Ellipsis);

            string sub = sel && it.Repo.Length > 0
                ? (it.Note.Length > 0 ? $"{it.Repo}  –  {it.Note}" : it.Repo)
                : it.Note;
            using (var sb = new SolidBrush(sel ? Cozy.CreamDim : Cozy.Muted))
                g.DrawString(sub, subFont, sb, new RectangleF(tx, r.Y + 7 + nameH, tw, subFont.Height + 2), Cozy.Ellipsis);
        }

        if (NeedsBar)
        {
            using var tp = Cozy.Rounded(Thumb(), 3f);
            using var tb = new SolidBrush(Cozy.Alpha(Cozy.CreamDim, 150));
            g.FillPath(tb, tp);
        }

        g.Restore(state);
    }
}

// ───────────────────────── canvas ─────────────────────────
/// <summary>
/// One double-buffered surface that paints the whole cozy scene (background, lights, drifting dust,
/// title, widgets). Only real text boxes are native controls placed on top of it.
/// </summary>
sealed class CozyCanvas : Control
{
    readonly record struct Mote(float X, float Y, float R, float Speed, float Phase, int Alpha);

    public readonly List<Widget> Widgets = new();
    public Action<Graphics, CozyCanvas>? Overlay;
    public float Time;                                   // seconds since start, drives the animation

    readonly Mote[] motes;
    readonly System.Windows.Forms.Timer timer = new() { Interval = 40 };
    readonly Stopwatch clock = Stopwatch.StartNew();
    Bitmap? bg;
    Widget? hot, captured;

    public CozyCanvas()
    {
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint |
                 ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        BackColor = Cozy.BgTop;

        var rnd = new Random(11);
        motes = Enumerable.Range(0, 34).Select(_ => new Mote(
            (float)rnd.NextDouble(), (float)rnd.NextDouble(),
            1f + (float)rnd.NextDouble() * 2.2f,
            0.004f + (float)rnd.NextDouble() * 0.012f,
            (float)rnd.NextDouble() * 6.28f,
            40 + rnd.Next(90))).ToArray();

        timer.Tick += (_, _) =>
        {
            if (IsDisposed || !Visible) return;
            if (FindForm()?.WindowState == FormWindowState.Minimized) return;
            Time = (float)clock.Elapsed.TotalSeconds;
            Invalidate();
        };
        timer.Start();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            timer.Stop();
            timer.Dispose();
            bg?.Dispose();
        }
        base.Dispose(disposing);
    }

    public SizeF LogicalSize => new(ClientSize.Width / Cozy.Dpi, ClientSize.Height / Cozy.Dpi);

    protected override void OnResize(EventArgs e)
    {
        bg?.Dispose();
        bg = null;
        base.OnResize(e);
    }

    // ── scene ──
    void RenderBackground()
    {
        int pw = Math.Max(1, ClientSize.Width), ph = Math.Max(1, ClientSize.Height);
        bg?.Dispose();
        bg = new Bitmap(pw, ph, PixelFormat.Format32bppPArgb);
        using var g = Graphics.FromImage(bg);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.ScaleTransform(Cozy.Dpi, Cozy.Dpi);
        float w = pw / Cozy.Dpi, h = ph / Cozy.Dpi;
        float s = Math.Max(w, h * 1.4f);

        using (var br = new LinearGradientBrush(new RectangleF(0, 0, w, h), Cozy.BgTop, Cozy.BgBottom, 90f))
            g.FillRectangle(br, 0, 0, w, h);

        // warm window light + violet night haze
        Cozy.Glow(g, w * 0.55f, h * 0.50f, s * 0.34f, Color.FromArgb(150, 90, 50), 38);
        Cozy.Glow(g, w * 0.90f, h * 0.76f, s * 0.32f, Color.FromArgb(70, 60, 170), 90);
        Cozy.Glow(g, w * 0.78f, h * 0.10f, s * 0.20f, Color.FromArgb(90, 70, 160), 55);

        // red paper lanterns
        var red = Color.FromArgb(214, 40, 28);
        var hotRed = Color.FromArgb(255, 96, 52);
        Cozy.Glow(g, w * 0.10f, h * 0.30f, s * 0.20f, red, 150);
        Cozy.Glow(g, w * 0.10f, h * 0.30f, s * 0.10f, hotRed, 150);
        Cozy.Glow(g, w * 0.36f, h * 0.10f, s * 0.12f, red, 130);
        Cozy.Glow(g, w * 0.36f, h * 0.10f, s * 0.06f, hotRed, 120);
        Cozy.Glow(g, w * 0.80f, h * 0.36f, s * 0.11f, red, 70);

        // candle glow, bottom left
        Cozy.Glow(g, w * 0.05f, h * 0.84f, s * 0.17f, Color.FromArgb(255, 150, 40), 120);
        Cozy.Glow(g, w * 0.05f, h * 0.84f, s * 0.07f, Color.FromArgb(255, 210, 120), 110);

        // vignette
        using var vp = new GraphicsPath();
        vp.AddRectangle(new RectangleF(-2, -2, w + 4, h + 4));
        using var vb = new PathGradientBrush(vp)
        {
            CenterColor = Color.FromArgb(0, 0, 0, 0),
            SurroundColors = new[] { Color.FromArgb(150, 8, 4, 12) }
        };
        g.FillRectangle(vb, -2, -2, w + 4, h + 4);
    }

    void DrawMotes(Graphics g, float w, float h)
    {
        foreach (var m in motes)
        {
            float x = (m.X + 0.015f * MathF.Sin(Time * 0.6f + m.Phase)) * w;
            float y = (((m.Y - Time * m.Speed) % 1f) + 1f) % 1f * h;
            float tw = 0.55f + 0.45f * MathF.Sin(Time * 1.3f + m.Phase * 3f);
            int a = (int)(m.Alpha * tw);
            using (var halo = new SolidBrush(Color.FromArgb(a / 4, 255, 214, 150)))
                g.FillEllipse(halo, x - m.R * 2.2f, y - m.R * 2.2f, m.R * 4.4f, m.R * 4.4f);
            using (var dot = new SolidBrush(Color.FromArgb(a, 255, 226, 170)))
                g.FillEllipse(dot, x - m.R, y - m.R, m.R * 2, m.R * 2);
        }
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        if (bg == null || bg.Width != Math.Max(1, ClientSize.Width) || bg.Height != Math.Max(1, ClientSize.Height))
            RenderBackground();
        g.DrawImageUnscaled(bg!, 0, 0);

        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.TextRenderingHint = TextRenderingHint.AntiAlias;
        g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        g.ScaleTransform(Cozy.Dpi, Cozy.Dpi);

        var ls = LogicalSize;
        DrawMotes(g, ls.Width, ls.Height);
        Overlay?.Invoke(g, this);
        foreach (var w in Widgets)
            if (w.Visible) w.Paint(g, this);
    }

    // ── mouse → widgets ──
    static Point L(Point p) => new((int)(p.X / Cozy.Dpi), (int)(p.Y / Cozy.Dpi));

    Widget? HitTest(Point p)
    {
        for (int i = Widgets.Count - 1; i >= 0; i--)
            if (Widgets[i].Visible && Widgets[i].Bounds.Contains(p)) return Widgets[i];
        return null;
    }

    void SetHot(Widget? w)
    {
        if (ReferenceEquals(w, hot)) return;
        if (hot != null) { hot.Hot = false; hot.OnLeave(); }
        hot = w;
        if (hot != null) hot.Hot = true;
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var p = L(e.Location);
        if (captured != null) { captured.MouseMove(p); return; }
        SetHot(HitTest(p));
        hot?.MouseMove(p);
        Cursor = hot != null && hot.Enabled ? hot.Cursor : Cursors.Default;
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (captured == null) SetHot(null);
        Cursor = Cursors.Default;
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (e.Button != MouseButtons.Left) return;
        Focus();                                         // lets go of any text box
        var p = L(e.Location);
        var w = HitTest(p);
        if (w == null || !w.Enabled) return;
        captured = w;
        w.Pressed = true;
        w.MouseDown(p);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        if (captured == null) return;
        var w = captured;
        captured = null;                                 // clear first: Click may open a dialog
        w.Pressed = false;
        w.MouseUp(L(e.Location));
        SetHot(HitTest(L(e.Location)));
    }

    protected override void OnMouseWheel(MouseEventArgs e)
    {
        base.OnMouseWheel(e);
        HitTest(L(e.Location))?.MouseWheel(e.Delta);
    }
}

// ───────────────────────── dialogs (replace the grey MessageBox / prompt) ─────────────────────────
static class CozyDialog
{
    static Form NewForm(string title, int logicalW, int logicalH)
    {
        var f = new Form
        {
            Text = title,
            FormBorderStyle = FormBorderStyle.FixedDialog,
            MaximizeBox = false,
            MinimizeBox = false,
            ShowInTaskbar = false,
            StartPosition = FormStartPosition.CenterParent,
            KeyPreview = true,
            BackColor = Cozy.BgTop,
            ClientSize = new Size(Cozy.Dev(logicalW), Cozy.Dev(logicalH))
        };
        f.HandleCreated += (_, _) => Win.StyleTitleBar(f.Handle);
        return f;
    }

    public static void Info(IWin32Window? owner, string text, string title = "Light Up The Town")
    {
        const int W = 500;
        var font = Cozy.ButtonFace(15f);
        float measured;
        using (var probe = Graphics.FromHwnd(IntPtr.Zero))
            measured = probe.MeasureString(text, font, W - 80).Height;
        int textH = (int)Math.Ceiling(measured) + 4;
        int H = 30 + textH + 28 + 50 + 28;

        using var f = NewForm(title, W, H);
        var canvas = new CozyCanvas { Dock = DockStyle.Fill };
        var ok = new CozyButton
        {
            Text = "ok", Fill = Cozy.Violet, Tilt = -1.2f, FontSize = 20f,
            Bounds = new Rectangle((W - 180) / 2, 30 + textH + 28, 180, 50)
        };
        ok.Click += () => f.DialogResult = DialogResult.OK;
        canvas.Widgets.Add(ok);
        canvas.Overlay = (g, _) =>
        {
            using var b = new SolidBrush(Cozy.Cream);
            g.DrawString(text, font, b, new RectangleF(40, 30, W - 80, textH));
        };
        f.Controls.Add(canvas);
        f.KeyDown += (_, e) =>
        {
            if (e.KeyCode == Keys.Enter || e.KeyCode == Keys.Escape)
            {
                e.SuppressKeyPress = true;
                f.DialogResult = DialogResult.OK;
            }
        };
        f.ShowDialog(owner);
    }

    public static bool Confirm(IWin32Window? owner, string text, string title = "Light Up The Town",
                                string yesText = "yes", string noText = "not now")
    {
        const int W = 500;
        var font = Cozy.ButtonFace(15f);
        float measured;
        using (var probe = Graphics.FromHwnd(IntPtr.Zero))
            measured = probe.MeasureString(text, font, W - 80).Height;
        int textH = (int)Math.Ceiling(measured) + 4;
        int H = 30 + textH + 28 + 50 + 28;

        using var f = NewForm(title, W, H);
        var canvas = new CozyCanvas { Dock = DockStyle.Fill };
        int btnY = 30 + textH + 28;
        var yes = new CozyButton
        {
            Text = yesText, Fill = Cozy.Violet, Tilt = -1.2f, FontSize = 20f,
            Bounds = new Rectangle(W - 32 - 170, btnY, 170, 50)
        };
        var no = new CozyButton
        {
            Text = noText, Fill = Cozy.Tan, Tilt = 1.2f, FontSize = 20f,
            Bounds = new Rectangle(W - 32 - 170 - 14 - 150, btnY, 150, 50)
        };
        yes.Click += () => f.DialogResult = DialogResult.OK;
        no.Click += () => f.DialogResult = DialogResult.Cancel;
        canvas.Widgets.Add(no);
        canvas.Widgets.Add(yes);
        canvas.Overlay = (g, _) =>
        {
            using var b = new SolidBrush(Cozy.Cream);
            g.DrawString(text, font, b, new RectangleF(40, 30, W - 80, textH));
        };
        f.Controls.Add(canvas);
        f.KeyDown += (_, e) =>
        {
            if (e.KeyCode == Keys.Enter) { e.SuppressKeyPress = true; f.DialogResult = DialogResult.OK; }
            else if (e.KeyCode == Keys.Escape) { e.SuppressKeyPress = true; f.DialogResult = DialogResult.Cancel; }
        };
        return f.ShowDialog(owner) == DialogResult.OK;
    }

    public static string? Prompt(IWin32Window? owner, string title, string label)
    {
        const int W = 540;
        var labelFont = Cozy.ButtonFace(20f);
        int cardY = 24 + labelFont.Height + 10;
        int H = cardY + 48 + 24 + 50 + 26;

        using var f = NewForm(title, W, H);
        var canvas = new CozyCanvas { Dock = DockStyle.Fill };
        var card = new Rectangle(32, cardY, W - 64, 48);

        var tb = new TextBox
        {
            BorderStyle = BorderStyle.None,
            BackColor = Cozy.Card,
            ForeColor = Cozy.Cream,
            Font = Cozy.ButtonFaceNative(11f)
        };
        tb.Width = Cozy.Dev(card.Width - 40);
        tb.Left = Cozy.Dev(card.X + 20);
        tb.Top = Cozy.Dev(card.Y) + (Cozy.Dev(card.Height) - tb.Height) / 2;
        canvas.Controls.Add(tb);

        int btnY = card.Bottom + 24;
        var ok = new CozyButton
        {
            Text = "ok", Fill = Cozy.Violet, Tilt = -1.2f, FontSize = 20f,
            Bounds = new Rectangle(W - 32 - 170, btnY, 170, 50)
        };
        var cancel = new CozyButton
        {
            Text = "cancel", Fill = Cozy.Tan, Tilt = 1.2f, FontSize = 20f,
            Bounds = new Rectangle(W - 32 - 170 - 14 - 150, btnY, 150, 50)
        };
        ok.Click += () => f.DialogResult = DialogResult.OK;
        cancel.Click += () => f.DialogResult = DialogResult.Cancel;
        canvas.Widgets.Add(cancel);
        canvas.Widgets.Add(ok);

        canvas.Overlay = (g, _) =>
        {
            using (var b = new SolidBrush(Cozy.Cream))
                g.DrawString(label, labelFont, b, 32, 24);
            Cozy.CardPanel(g, card, 20f, tb.Focused);
        };
        f.Controls.Add(canvas);

        f.KeyDown += (_, e) =>
        {
            if (e.KeyCode == Keys.Enter) { e.SuppressKeyPress = true; f.DialogResult = DialogResult.OK; }
            else if (e.KeyCode == Keys.Escape) { e.SuppressKeyPress = true; f.DialogResult = DialogResult.Cancel; }
        };
        f.Shown += (_, _) => tb.Focus();

        return f.ShowDialog(owner) == DialogResult.OK ? tb.Text : null;
    }
}
