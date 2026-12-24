# LuttInjector (co-op build)

Builds standalone out of the box: with the .NET 8 SDK on Windows, `dotnet publish Lutt-Mod-Injector -c Release`
(or `build.bat`) just works, no extra files needed.

coop.exe (the-pravus's original LUTT-Coop-Setup.exe) is not included in this repo — it belongs to
the-pravus, and a build that bundles it should ask before being distributed. Without it, the
Multiplayer Mod entry shows "not included in this build" and is unchecked by default; everything
else (UE4SS install, the other mods, uninstall) works normally.

To bundle it anyway:
1. Copy the-pravus's original LUTT-Coop-Setup.exe (v1.1.0) into Lutt-Mod-Injector/ and rename it coop.exe.
2. Build as above — the .csproj picks it up automatically when the file is present.

The auto-update check is turned off in MainForm.cs.
