# Light Up The Town – Mod Injector

One-click installer for the BadSignal-Software UE4SS mods (Multiplayer, Mod Manager, Save Manager, or any repo with the same layout).

## What it does
1. Finds the game (Steam registry + `libraryfolders.vdf`), or you browse to `...\Binaries\Win64`.
2. Downloads each repo from GitHub (`archive/refs/heads/main.zip`).
3. Installs `dwmapi.dll` (the UE4SS loader) if it isn't already there.
4. Unpacks any `.zip` in the repo (e.g. `MultiplayerMod9.zip`, `ModManager.zip`) and auto-detects the layout:
   `ue4ss/` folder, `Mods/` folder, or a bare mod folder (has `Scripts/`, `enabled.txt` or `modmanager.json`).
5. Enables new mods that ship a `modmanager.json` by writing `enabled.txt` (existing mods keep their on/off state).
6. Records every file it wrote in `Win64\luttinjector.json`, so **Uninstall** removes exactly those files.
   Existing `.ini`, `mods.txt` and `mods.json` are never overwritten.

## Look & feel
The window is styled after the game's main menu: lantern-lit background with drifting dust and a flickering candle, chunky pastel buttons with a cream outline, and mod "cards" instead of a plain list.
- Files: `CozyUI.cs` (theme, buttons, cards, dialogs) and `MainForm.cs` (layout + button wiring). `Program.cs` (game finder + installer) is the untouched backend.
- Lettering uses the first installed font of *Ink Free / Segoe Print / Comic Sans MS*. To use any other font (e.g. the game's own), drop it next to the exe as `ui-font.ttf` (or `ui-font.otf`).
- Colours live at the top of the `Cozy` class in `CozyUI.cs`.

## Build the exe (from source)
- **Local:** install the .NET 8 SDK, then run `build.bat` → `dist\LuttInjector.exe` (single self-contained file).
- **GitHub:** push this folder to a repo; the *Build exe* workflow produces `LuttInjector.exe` as a downloadable artifact.

## Adding mods
Edit `mods.json` (embedded at build time), or drop a `mods.json` next to the exe to override it. The **Add repo…** button also adds one for the session.

## Notes
- The Multiplayer mod needs Python 3 on PATH (the tool warns if missing).
- Run the game once after installing the loader so UE4SS creates its folders.
- Close the game before installing/uninstalling.
