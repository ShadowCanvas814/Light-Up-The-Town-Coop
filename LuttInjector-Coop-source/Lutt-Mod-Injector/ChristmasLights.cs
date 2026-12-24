using System;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Windows.Forms;

namespace LuttInjector;

// Both executables read the same RGB triples. byte[] would serialize as base64.
sealed class ChristmasLights
{
    // Data is attached to the executable without modifying its program bytes.
    const string StreamName = ":LuttLights";
    static readonly string FileName = (Environment.ProcessPath ?? Path.Combine(AppContext.BaseDirectory, "LuttInjector.exe")) + StreamName;
    public long saved_ms { get; set; }
    static readonly int[][][] Presets =
    [
        [[255,86,83],[255,207,104],[77,213,146],[117,168,255]],
        [[255,206,120],[255,236,190],[255,185,92],[255,229,167]],
        [[114,175,255],[204,246,255],[160,142,255],[110,221,230]]
    ];

    public bool enabled { get; set; } = true;
    public int palette { get; set; }
    public int motion { get; set; }
    public int style { get; set; }
    public int[][] colors { get; set; } = Presets[0].ToArray();

    public static ChristmasLights Load()
    {
        var own = Read(FileName);
        var rust = Read(Path.Combine(AppContext.BaseDirectory, "LuttInjectorRust.exe") + StreamName);
        if (rust != null && (own == null || rust.saved_ms > own.saved_ms)) return rust;
        return own ?? Read(Path.Combine(AppContext.BaseDirectory, "lights.json")) ?? new();
    }

    static ChristmasLights? Read(string path)
    {
        try
        {
            var json=File.ReadAllText(path);
            var l = JsonSerializer.Deserialize<ChristmasLights>(json);
            if (l != null && l.style is >= 0 and <= 2 && l.colors is {Length:4} &&
                l.colors.All(c => c is {Length:3} && c.All(x => x is >= 0 and <= 255))) {
                using var doc=JsonDocument.Parse(json);
                if (!doc.RootElement.TryGetProperty("palette",out _) || l.palette is <0 or >3)
                {
                    int found=Array.FindIndex(Presets,p=>p.SelectMany(c=>c).SequenceEqual(l.colors.SelectMany(c=>c)));
                    l.palette=found<0 ? 3 : found;
                }
                return l;
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException) { }
        return null;
    }

    Color Bulb(int i){
        var rgb = (palette==3 ? colors : Presets[palette])[i];
        return Color.FromArgb(rgb[0],rgb[1],rgb[2]);
    }

    // One full hue cycle every 12 seconds, offset along the wire.
    static Color Rainbow(int index, float time)
    {
        float phase = (index/24f - time/12f) * MathF.Tau;
        int Channel(float offset) => (int)(158f + 97f*MathF.Cos(phase-offset));
        return Color.FromArgb(Channel(0),Channel(MathF.Tau/3),Channel(2*MathF.Tau/3));
    }

    public void Paint(Graphics g, SizeF size)
    {
        if (!enabled || size.Width < 40 || size.Height < 40) return;
        using var wire = new Pen(Color.FromArgb(54,74,63), 1.4f);
        using var socket = new Pen(Color.FromArgb(94,103,82), 3.5f);
        using var face = new SolidBrush(Color.White);
        using var halo = new SolidBrush(Color.White);
        float time=(Environment.TickCount64%86400000)/1000f;
        int index = 0;
        for (int edge = 0; edge < 4; edge++)
        {
            var state = g.Save();
            g.TranslateTransform(edge is 1 or 2 ? size.Width - 4 : 4, edge >= 2 ? size.Height - 4 : 4);
            g.RotateTransform(90 * edge);
            float length = (edge % 2 == 0 ? size.Width : size.Height) - 8;
            g.DrawLine(wire, 0, 0, length, 0);
            int n = Math.Max(1, (int)MathF.Round(length / 36));
            for (int j = 0; j < n; j++, index++)
            {
                float x = (j + 0.5f) * length / n;
                var rgb=motion==3 ? Rainbow(index,time) : Bulb(index%4);
                float amount=motion switch {
                    1 => 0.68f+0.32f*MathF.Sin(time*2.1f+index*2.4f),
                    2 when ((int)(time/0.8f)+index)%2==0 => 0.22f,
                    _ => 1f
                };
                face.Color=Color.FromArgb((int)(rgb.R*amount),(int)(rgb.G*amount),(int)(rgb.B*amount));
                g.DrawLine(socket, x, 0, x, 3);
                halo.Color = Color.FromArgb(12, face.Color);
                g.FillEllipse(halo, x-10, -5, 20, 20);
                halo.Color = Color.FromArgb(24, face.Color);
                g.FillEllipse(halo, x-7, -2, 14, 14);
                if (style == 1) g.FillEllipse(face, x-3.5f, 1.5f, 7, 7);
                else if (style == 2)
                    g.FillPolygon(face, new PointF[]{new(x-2.6f,3),new(x+2.6f,3),new(x,index%2==0 ? 10 : 8)});
                else g.FillEllipse(face, x-2.5f, 1, 5, 8);
                halo.Color=Color.FromArgb((int)(255*amount), Color.White);
                g.FillEllipse(halo, x-1.55f, 4.15f, 1.7f, 1.7f);
            }
            g.Restore(state);
        }
    }

    public bool Edit(Form owner, Control canvas, bool canSwitch)
    {
        using var dialog = new Form
        {
            Text = "Settings", StartPosition = FormStartPosition.CenterParent,
            FormBorderStyle = FormBorderStyle.FixedDialog, MinimizeBox = false, MaximizeBox = false,
            BackColor = Cozy.BgTop, ClientSize = new Size(Cozy.Dev(536), Cozy.Dev(484)), KeyPreview=true
        };
        dialog.HandleCreated += (_,_) => Win.StyleTitleBar(dialog.Handle);
        dialog.KeyDown += (_,e) => { if (e.KeyCode == Keys.Escape) dialog.Close(); };
        var panel = new CozyCanvas { Dock=DockStyle.Fill };
        dialog.Controls.Add(panel);
        CozyButton Button(string title, int x, int y, int width, Color fill, int size=15)
        {
            var button = new CozyButton { Text=title, Bounds=new Rectangle(x,y,width,46),
                Fill=fill, FontSize=size, Tilt=(panel.Widgets.Count%2==0 ? -0.8f : 0.8f) };
            panel.Widgets.Add(button);
            return button;
        }
        var toggle = Button("",314,14,198,Cozy.Violet,16);
        CozyButton[] Row(string[] text,int y,Action<int> select)
        {
            var buttons = new CozyButton[text.Length];
            int width=488/text.Length;
            for(int i=0;i<text.Length;i++)
            {
                int slot=i;
                buttons[i]=Button(text[i],24+i*width,y,width,Cozy.Tan);
                buttons[i].Click += () => { select(slot); canvas.Invalidate(); };
            }
            return buttons;
        }
        var styles=Row(["Classic","Round","Icicle"],90,i=>style=i);
        var effects=Row(["Steady","Twinkle","Flash","Rainbow"],166,i=>motion=i);
        var palettes=Row(["Festive","Warm white","Frost","Custom"],242,i=>palette=i);
        var swatches=Row(["","","",""],298,i=>{
            using var picker=new ColorDialog { Color=Bulb(i),FullOpen=true };
            if (picker.ShowDialog(dialog)==DialogResult.OK)
                colors[i]=[picker.Color.R,picker.Color.G,picker.Color.B];
        });
        toggle.Click += () => { enabled=!enabled; canvas.Invalidate(); };
        var change=Button("switch to Rust",24,410,244,Cozy.Olive,17);
        change.Enabled=canSwitch;
        change.Click += () => dialog.DialogResult=DialogResult.Yes;
        Button("stay on C#",268,410,244,Cozy.Violet,17).Click += () => dialog.DialogResult=DialogResult.OK;
        static void Highlight(CozyButton[] row,int selected)
        {
            for(int i=0;i<row.Length;i++) row[i].Fill=i==selected ? Cozy.Violet : Cozy.Tan;
        }
        panel.Overlay=(g,_)=>{
            using var ink=new SolidBrush(Cozy.Cream);
            void Label(string text,int y,int size=16) => g.DrawString(text,Cozy.ButtonFace(size),ink,30,y);
            Label("Christmas lights",22,21);
            toggle.Text=enabled ? "lights on" : "lights off";
            toggle.Fill=enabled ? Cozy.Violet : Cozy.Tan;
            Label("Bulb style",64);
            Label("Light effect",140);
            Label("Palette",216);
            Highlight(styles,style);
            Highlight(effects,motion);
            Highlight(palettes,palette);
            for(int i=0;i<4;i++){
                swatches[i].Visible=palette==3;
                swatches[i].Fill=Bulb(i);
                if(palette!=3){
                    using var dot=new SolidBrush(Bulb(i));
                    g.FillEllipse(dot,32+30*i,310,19,19);
                }
            }
            if(palette!=3) g.DrawString("Choose Custom to edit colours", Cozy.ButtonFace(15f), ink, 166, 308);
            Label(canSwitch ? "Running C#" : "Rust must be beside this app. Finish any active job first.",374,14);
        };
        bool switchNow=dialog.ShowDialog(owner)==DialogResult.Yes;
        try
        {
            saved_ms = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
            File.WriteAllText(FileName,JsonSerializer.Serialize(this));
            if (Read(FileName)?.saved_ms != saved_ms)
                throw new IOException("Lighting settings require a writable NTFS drive.");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        { CozyDialog.Info(owner, "Could not save lights. " + e.Message); return false; }
        return switchNow;
    }
}