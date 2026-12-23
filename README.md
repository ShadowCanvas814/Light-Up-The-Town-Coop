<p align="center">
  <img src="docs/media/header_christmas_lights.gif" alt="Light Up The Town Co-op and Controls Mod (v1.1.0)" width="100%">
</p>

<p align="center">
  <strong>Decorate Bellflower together!</strong><br>
  A native <strong>2-8 player Steam &amp; LAN co-op mod</strong>, <strong>Pause Sandbox</strong>, and <strong>Controls Remapper</strong> for <em>Light Up The Town</em>.<br>
  Packaged as a single Rust <code>winhttp.dll</code> with separate co-op saves so your single-player town stays untouched.
</p>

<p align="center">
  <a href="#quick-install"><strong>Install</strong></a> &bull;
  <a href="#hosting-joining-and-in-game-menus"><strong>Hosting &amp; Menus</strong></a> &bull;
  <a href="#pause-sandbox-and-time-of-day"><strong>Sandbox &amp; Time of Day</strong></a> &bull;
  <a href="#how-co-op-saves-work"><strong>Co-op Saves</strong></a> &bull;
  <a href="#whats-synced-in-co-op"><strong>What's Synced</strong></a> &bull;
  <a href="#controls-remapper-and-accessibility"><strong>Controls Remapper</strong></a> &bull;
  <a href="#display-and-hidpi-support"><strong>4K &amp; Ultrawide</strong></a> &bull;
  <a href="#troubleshooting-and-faq"><strong>FAQ</strong></a> &bull;
  <a href="#building-from-source"><strong>Build</strong></a> &bull;
  <a href="#license"><strong>License</strong></a>
</p>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Cozy Holiday Decorating With Friends

**LUTT-Coop (`v1.1.0`)** adds 2-8 player online and LAN co-op (default 4 players), a Host &amp; Moderator Sandbox menu, optional per-player Starlight Flight, and a full in-game Controls Remapper to *Light Up The Town* (`v1.2.1`, Steam AppID `3419910`, BuildID `27616768`, compatible with `v1.2.0` BuildID `27239059`, Unreal Engine `5.4.4-35576357`).

Drop in `winhttp.dll` (or run the small Windows installer), invite friends through Steam or over LAN, and start stringing lights around Bellflower together. You can watch friends throw light strands across roofs with synced cable physics, arc props and ornaments through the air, hold glowing off-hand bulbs while stringing lights, hang out in the same neighborhood or split up across all 21 town areas, change outfits and custom colors, switch the town's time of day between Day, Evening, Night, and Snowy, vote to skip cutscenes, fly with your own optional Gold, Silver, or RGB sparkle trail, and rebind all 134 game actions right inside the Options menu.

<p align="center">
  <img src="docs/media/showcase_coop_gameplay.webp" alt="Four friends decorating Bellflower Elementary School at night under the Aurora Borealis with multicolor, neon, icy blue, and warm white string lights" width="960">
  <br>
  <sub><em>Four friends decorating Bellflower Elementary School at night under the Aurora Borealis: synced string-light throws, hanging tethers, glowing held coils, outfits, and player nametags.</em></sub>
</p>

<p align="center">
  <a href="docs/media/screen_8p_lit_town.png">
    <img src="docs/media/screen_8p_lit_town.png" alt="8-player holiday decorating lineup on a lit-up Bellflower street (click for full 1080p)" width="960">
  </a>
  <br>
  <sub><em>An 8-player decorating session on a lit-up Bellflower street (click for full 1080p).</em></sub>
</p>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Quick Install

Grab the latest files from the [**v1.1.0 Release**](https://github.com/the-pravus/Light-Up-The-Town-Coop/releases/tag/v1.1.0) page. `v1.1.0` uses co-op protocol `v2`, so everyone in your lobby needs to update to `v1.1.0` to play together.

### Option 1: Windows Installer (`LUTT-Coop-Setup.exe`)

1. Download **`LUTT-Coop-Setup.exe`** from Releases.
2. Close **Light Up The Town** if it's running.
3. Run **`LUTT-Coop-Setup.exe`** (runs offline without needing admin elevation; `winhttp.dll` is bundled inside).
4. Click **Install Co-op Mod** (or **Update**). The installer will:
   - Locate your Steam install via Registry, `libraryfolders.vdf`, and `appmanifest_3419910.acf` (with a **Browse...** button and drag-and-drop fallback if needed).
   - Check the stock `LightUpTheTown-Win64-Shipping.exe` SHA-256 hash before making changes.
   - Save a read-only ZIP backup of your solo `*.sav` files to `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\Backups\`.
   - Optionally move any older conflicting mod loaders into `<game_dir>\_disabled_mods\` instead of deleting them.
   - Copy `winhttp.dll` into place and verify its SHA-256 hash.
5. Click **Launch Light Up The Town** or start the game through Steam.

<details>
<summary><strong>Command-line flags for LUTT-Coop-Setup.exe</strong></summary>

```powershell
# Check current install status as JSON
LUTT-Coop-Setup.exe --status --json

# Silent install and move older conflicting loaders to _disabled_mods/
LUTT-Coop-Setup.exe --install --silent --disable-legacy

# Install to a custom Steam library path
LUTT-Coop-Setup.exe --install --path "D:\SteamLibrary\steamapps\common\Light Up The Town"

# Silent uninstall (removes winhttp.dll)
LUTT-Coop-Setup.exe --uninstall --silent
```

</details>

### Option 2: Drag-and-Drop ZIP (`LUTT-Coop-v1.1.0.zip`)

1. Close **Light Up The Town**.
2. Open your Steam install folder (usually `C:\Program Files (x86)\Steam\steamapps\common\Light Up The Town\`).
3. Extract `LUTT-Coop-v1.1.0.zip` into that folder so `winhttp.dll` sits right next to `LightUpTheTown-Win64-Shipping.exe`:
   ```text
   Light Up The Town\
     └── LightUpTheTown\
           └── Binaries\
                 └── Win64\
                       ├── LightUpTheTown-Win64-Shipping.exe
                       └── winhttp.dll
   ```
4. Launch **Light Up The Town** through Steam.

### Option 3: Steam Deck &amp; Linux (Proton)

1. Extract `LUTT-Coop-v1.1.0.zip` into your **Light Up The Town** install directory using the same folder layout (`LightUpTheTown/Binaries/Win64/winhttp.dll`).
2. In Steam, open **Light Up The Town &rarr; Properties &rarr; General &rarr; Launch Options** and add:
   ```bash
   WINEDLLOVERRIDES="winhttp=n,b" %COMMAND%
   ```
3. Launch the game normally. Steam P2P, Pause Sandbox, the Controls Remapper, and 16:10 Steam Deck scaling all work out of the box.

### Uninstalling

- **With the installer:** Run `LUTT-Coop-Setup.exe` and click **Uninstall** (or pass `--uninstall`).
- **Manually:** Close the game and delete `LightUpTheTown\Binaries\Win64\winhttp.dll` (on Steam Deck/Linux, also clear the `WINEDLLOVERRIDES` launch option).
- Your original game files and single-player saves stay untouched, and your co-op worlds remain archived in `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\Coop\`.

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Hosting, Joining, and In-Game Menus

Click **Multiplayer** right from the **Title Screen** (styled to match the game's alternating button layout) to host or join a session, or open **Pause &rarr; Co-op** at any time while playing. Player nametags automatically tuck away whenever pause or modal menus are open so nothing overlaps the UI.

<p align="center">
  <a href="docs/media/screen_main_menu_coop.png">
    <img src="docs/media/screen_main_menu_coop.png" alt="Title Screen with Multiplayer button integrated into the menu layout (click to zoom)" width="960">
  </a>
  <br>
  <sub><em>Title Screen with the Multiplayer button built into the existing menu layout (click to zoom).</em></sub>
</p>

<p align="center">
  <img src="docs/media/showcase_coop_lobby.webp" alt="Walkthrough of the Title Screen, Night-Sky Multiplayer Lobby, and Pause Co-op menu" width="960">
  <br>
  <sub><em>Quick tour of the Title Screen, Night-Sky Multiplayer Lobby (Steam Room Codes, 2-8 player host setup, LAN), and Pause Co-op menu.</em></sub>
</p>

### Two Ways to Connect

| Mode | How It Works | Good For |
|---|---|---|
| **Steam P2P (Valve SDR)** | Uses the game's existing Steamworks v157 runtime for relay connections, NAT traversal, **Friends-Only / Private / Public** rooms, **Steam Friends &amp; Overlay Invites**, Steam Rich Presence, and shareable **6-character Room Codes** (like `936QKJ`). | Playing online with friends without touching router settings. Just invite through Steam or share the 6-character code. |
| **Encrypted LAN &amp; Direct-IP UDP** | Custom reliable UDP transport encrypted with **`X25519`** + **`ChaCha20-Poly1305`** on port **`27777`** (configurable), with automatic **`UDP 27778`** local discovery. | Home LAN sessions, Steam Deck-to-PC play, or direct IP joins without Steam lobbies. |

### Pause Menu Co-op Hub

Open **Pause &rarr; Co-op** while in-game to manage your room without dropping back to the title screen:

- **`SESSION`:** View or copy the 6-character Room Code or LAN address, open the Steam Invite Overlay, check connection status, or leave the session.
- **`SETTINGS`:** Change live room options on the fly: **Max Players (`2-8`, default `4`)**, **Travel Mode (`Free Roam` / `Follow Host`)**, **Cutscene Skip Mode (`Unanimous` / `Majority` / `Host Only` / `Anyone`)**, **Head-Bounce (`On`/`Off`)**, **Nametags (`On`/`Off`, local)**, **Starlight Flight (`OFF` / `GOLD` / `SILVER` / `RGB` / `PLAIN`, local)**, and **Allow Drop-In (`On`/`Off`)**.
- **`PLAYERS`:** See which neighborhood each friend is decorating, **Warp to Player** in one click, and grant or revoke co-op moderator access per player (**`MOD: OFF` / `MOD: ON`**).
- **`SANDBOX`:** Visible to the Host (and anyone granted **`MOD: ON`**) for creative co-op tools and Time of Day controls, plus a quick mirror of your personal **Starlight Flight** toggle.

<table>
  <tr>
    <td align="center" width="50%">
      <a href="docs/media/screen_coop_lobby.png">
        <img src="docs/media/screen_coop_lobby.png" alt="Night-Sky Steam Co-op Lobby screenshot (click to zoom)" width="100%">
      </a>
      <br>
      <sub><em>Night-Sky Steam Co-op Lobby with live Room Code and campaign list (click to zoom).</em></sub>
    </td>
    <td align="center" width="50%">
      <a href="docs/media/screen_pause_coop.png">
        <img src="docs/media/screen_pause_coop.png" alt="Pause Co-op Settings Menu screenshot (click to zoom)" width="100%">
      </a>
      <br>
      <sub><em>In-game Pause Co-op menu with live room settings and Warp to Player (click to zoom).</em></sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Pause Sandbox and Time of Day

If your group wants to jump straight into a creative decorating hangout without unlocking neighborhoods or grinding coins first, open **Pause &rarr; Co-op &rarr; `SANDBOX`**.

- **Host &amp; Moderator Access:** Only the Host sees the `SANDBOX` tab by default. From the **`PLAYERS`** tab, the Host can toggle **`MOD: OFF` / `MOD: ON`** for any friend to share sandbox permissions. Every sandbox action is checked by the Host and synced to the rest of the room.
- **Co-op Only:** Live sandbox rules and custom Time of Day presets reset back to defaults when you leave co-op, and your single-player saves are never touched.

<p align="center">
  <a href="docs/media/screen_pause_sandbox.png">
    <img src="docs/media/screen_pause_sandbox.png" alt="Pause Sandbox tab showing Coins, Cheer, Summon, Catalog Unlocks, Live Sandbox Rules, and synced Time of Day presets (click to zoom)" width="960">
  </a>
  <br>
  <sub><em>Pause &rarr; Co-op &rarr; <code>SANDBOX</code>: coins, zone cheer, group summon, instant unlocks, sandbox rules, and Time of Day (<code>AUTO / DAY / EVENING / NIGHT / SNOWY</code>).</em></sub>
</p>

| Category | Controls | Effect Across the Room |
|---|---|---|
| **Wallet &amp; Zone Cheer** | **`+100 Coins`**, **`+1,000 Coins`**, **`Fill Zone Cheer (100%)`** | Adds coins to the shared co-op wallet or fills the current neighborhood's `CheerMeter`. |
| **Group Teleport** | **`Summon All Players`** | Brings every connected player straight to your current neighborhood and position. |
| **Catalog Unlocks** | **`Unlock All 66 Decorations`**, **`Unlock All 36 Outfits`**, **`Unlock All Towns`** | Unlocks every decoration style (including `v1.2.1` Gold Tinsel and seasonal `ValentinesLunar` items), all 36 wearable outfits, or all 21 town areas for the whole party and refreshes palettes in place. |
| **Sandbox Rules** | **`Free Shopping` (`ON`/`OFF`)**, **`Unlimited Lights` (`ON`/`OFF`)**, **`Walk Speed` (`1.0x` / `1.5x` / `2.0x`)** | Synced room rules: free shop items, extended throw range and unlimited light placement, and party walk speed presets. |
| **Starlight Flight (Personal)** | **`Flight: OFF / GOLD / SILVER / RGB / PLAIN`** (in `SETTINGS` and `SANDBOX`) | Personal per-player toggle saved to `config.toml` so Hosts, Guests, and solo players can each choose their own trail independently. Double-tap `Space` or press `F` on KB+M (`Shift` to boost, `Space` up, `Ctrl`/`C` down), or double-tap `A` on controller (`L3` to boost, `A` up, `B`/`R3` down). `GOLD`, `SILVER`, and `RGB` add soft 4-point star sparkles that sync to other players; `PLAIN` flies with no trail. |
| **Time of Day** | **`AUTO`**, **`DAY`**, **`EVENING`**, **`NIGHT`**, **`SNOWY`** | Swaps the town's native sky and lighting sublevels for everyone without losing placed decorations, carries across neighborhood travel (and applies for late-joiners), and returns to default lighting (`Auto`) when leaving co-op. |

<p align="center">
  <img src="docs/media/showcase_starlight_flight.webp" alt="Three players hovering and gliding past Bellflower Elementary School at night with Gold, Silver, and RGB star trails and glowing light strings" width="960">
  <br>
  <sub><em>Starlight Flight over Bellflower Elementary School at night: one player hovers in place while two friends curve across the aurora sky with Gold, Silver, and RGB star trails and pull glowing light strings below them.</em></sub>
</p>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## How Co-op Saves Work

Co-op worlds are kept completely separate from your single-player saves inside `winhttp.dll`:

1. **Single-Player Saves Stay Separate:** Your regular saves in `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\` (`MasterSaveData.sav`, `user_0.sav`, `Tutorial_Home_0.sav`, etc.) are never written to while you're in a co-op session. `LUTT-Coop-Setup.exe` also saves a read-only ZIP backup of them in `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\Backups\`.
2. **Multiple Co-op Campaigns:** Each hosted co-op world gets its own folder under `SaveGames\Coop\<CampaignName>\`. You can keep separate towns for different friend groups, start fresh, or make a read-only copy of your solo town to decorate together.
3. **Guests Keep Their Own Settings:** When you join a friend's session (even if you accept a Steam invite while already playing solo), your save path redirects into `SaveGames\Coop\_guest_cache\...`, downloads the Host's compressed campaign bundle, and patches your own local `UserOptions` (graphics quality, resolution, audio volume, camera sensitivity) into the cached save. Your keybinds and accessibility settings live in `Saved\CoopMod\controls.toml`.
4. **Steam Host Migration:** If the Host disconnects during a Steam session, the next player automatically takes over as Host and promotes their `_guest_cache` into a full Host campaign folder, keeping all placed lights, coins, and unlocks.
5. **Clean Return to Solo:** Leaving co-op clears the session state and turns off save redirection so single-player loads your normal solo saves just as you left them.

| Folder / File | What Lives There | Modified by Co-op? |
|---|---|---|
| `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\` | Your regular single-player saves | No (read-only during co-op) |
| `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\Coop\<CampaignName>\` | Hosted co-op campaign worlds | Host saves only |
| `%LOCALAPPDATA%\LightUpTheTown\Saved\SaveGames\Coop\_guest_cache\` | Guest join cache (with your own local `UserOptions` grafted in) | Guest sessions (promoted on Host Migration) |
| `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\controls.toml` | Personal keybinds, glyph pack, Look Invert, and accessibility settings | Local only |
| `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\config.toml` | Co-op preferences and LAN ports | Local only |
| `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\Backups\` | Read-only ZIP backups of solo saves made by the installer | Backup archive |

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## What's Synced in Co-op

Gameplay synchronization runs directly inside `winhttp.dll` with weak-pointer guards so remote players never interfere with your camera, physics, or UI:

| System | Details |
|---|---|
| **Remote Players &amp; Animations** | Up to **8 players** with smooth movement interpolation (30-240 Hz), all **10 `AnimBP_Holiday`** animation montages (including throwing animations), personal Starlight Flight banking tilt and soft `Gold`, `Silver`, or `RGB` sparkle trails, and DPI-scaled colored nametags that hide behind pause and modal screens. |
| **Multiplayer Cable Physics** | Synced UE5 Verlet cable physics for all 2-8 players: watch friends throw light strands, carry live sagging and swaying glowing tethers, snap second-throw whips, and let cables swing and settle naturally after landing. |
| **All 36 Outfits &amp; Custom Colors** | Full sync of all **36 outfits** across **Body, Neck, and Head** slots along with custom **RGB color palettes** and automatic held-item re-attachment after changing coats. |
| **Held Items, Bikes &amp; Bounce Pads** | All **66 held items** render on remote players with matching hand scale, material overrides, off-hand bulb previews when holding string lights or neon ropes, and dynamic snow-illuminating `PointLight` glow on emissive lights and props, plus rideable **`BP_Bike2`** bikes, shared **Bounce Pads**, and toggleable **Head-Bounce** off friends. |
| **All 66 Decorations + Safe Undo** | Every **`DS_*` decoration** (22 cables/string lights/neon ropes/tinsel/gold tinsel/garland, 8 ornaments, and 36 props including `ValentinesLunar` items) syncs with exact scale, variant, mid-air prop and ornament throw arcs, and attachment hierarchy. Cross-player Undo protection prevents one player's Undo from removing someone else's decorations. |
| **Shared Economy, 5 Shops &amp; CheerMeter** | Conflict-free shared coin ledger, Host-synced unlocks across all **5 shops** (*Antiques*, *Bakery*, *Bellflower Hardware*, *Clothing*, *Flowers*) with live palette refresh and unlock notifications, Host-synced **`CheerMeter`** progress, Pause Sandbox controls, and synced **Time of Day**. |
| **21-Area Split-Map Exploration** | Explore and decorate all **21 locations** independently in **`Free Roam`** or move together in **`Follow Host`**, warp straight to friends or summon the whole group, receive compressed zone snapshots when arriving or reconnecting, plus synced **`TutHome` / Chuck / Garage** progression and spatial NPC dialogue relay. |
| **Story Cutscenes &amp; Vote-to-Skip** | Synced story sequences and Bink movies with a Night-Sky **Vote-to-Skip** pill supporting **`Unanimous`**, **`Majority`**, **`Host Only`**, and **`Anyone`** modes, mid-cutscene skip support, and disconnect-safe vote updates so nobody gets stuck. |

<p align="center">
  <a href="docs/media/screen_all_65_decorations.png">
    <img src="docs/media/screen_all_65_decorations.png" alt="All 65 synchronized holiday decoration styles glowing on Bellflower Elementary School at night (click for full 1080p)" width="960">
  </a>
  <br>
  <sub><em>All 65 decoration styles (string lights, neon rope, garland, tinsel, ornaments, and holiday props) synced together at Bellflower Elementary School at night (click for full 1080p).</em></sub>
</p>

<p align="center">
  <img src="docs/media/showcase_cutscene_vote.webp" alt="Synchronized story cutscene LS_01a_ArrivingHome with Night-Sky Vote-to-Skip pill" width="960">
  <br>
  <sub><em>Synchronized story cutscene (<code>LS_01a_ArrivingHome</code>): Night-Sky Vote-to-Skip pill counting <code>0/2 &rarr; 1/2 &rarr; 2/2 Cutscene skip approved!</code> and jumping straight into gameplay.</em></sub>
</p>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Controls Remapper and Accessibility

Even if you're playing solo, the mod adds an in-game **Night-Sky Constellation Controls Remapper** inside the Options menu so you can rebind keys and tweak accessibility options without editing config files by hand.

<p align="center">
  <img src="docs/media/showcase_controls_remapper.webp" alt="Night-Sky Constellation Controls Remapper cycling KB+M, Xbox, PS5, Switch Pro diagrams, conflict swap, and Look Invert" width="960">
  <br>
  <sub><em>Night-Sky Constellation Controls Remapper: click-to-rebind, conflict swap, 4 interactive hardware diagrams, and Look Invert / Accessibility toggles.</em></sub>
</p>

### What You Can Customize

- **All 134 Enhanced Input Mappings:** Rebind gameplay, decorating, camera, bike, and menu actions across all **4 Input Mapping Contexts (IMCs)**.
- **4 Interactive Hardware Diagrams:** Click either an action row or a glowing key/button hotspot directly on:
  1. **104-Key ANSI Keyboard (including Numpad) + Mouse**
  2. **Xbox Series Controller**
  3. **PlayStation 5 DualSense**
  4. **Nintendo Switch Pro Controller**
- **Conflict Detection &amp; Swap:** Binding a key already used in the same context highlights the overlap and offers a one-click **Swap** (or turn on **Auto-Swap Conflicts**). Hold `Esc` / Menu for `0.6s` while listening to cancel.
- **5 Prompt Icon Packs + Nintendo A/B Confirm Swap:** Auto-detect or force on-screen prompts (**`Auto`**, **`KB+M`**, **`Xbox`**, **`PlayStation`**, **`Nintendo`**) across HUD prompts, menus, and tooltips, plus an optional **Nintendo A/B Confirm Swap**.
- **4-Way Independent Look Invert:** Separately invert **Mouse X**, **Mouse Y**, **Controller X**, **Controller Y**, and the **2.5D Stick Cursor** without affecting menus.
- **Accessibility Options:**
  - **Sprint Mode:** `Hold`, `Toggle`, or `Toggle Auto-Stop`
  - **Aim Mode:** `Hold` or `Toggle`
  - **Tips Overlay:** `Hold` or `Toggle`
  - **Throw Adjust Toggle:** `Off` or `On`
  - **Cutscene Skip Input:** `Hold` or **`Single-Press`**
  - **Scissor Hold Duration:** Adjustable from **`0.15s` to `1.00s`** (default `0.50s`)
- **Saved Locally:** All bindings and toggles save atomically to `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\controls.toml`.

<table>
  <tr>
    <td align="center" width="50%">
      <a href="docs/media/screen_remapper_kbm.png">
        <img src="docs/media/screen_remapper_kbm.png" alt="104-key Keyboard and Mouse Constellation Remapper (click to zoom)" width="100%">
      </a>
      <br>
      <sub><em>104-Key ANSI Keyboard + Numpad &amp; Mouse view (click to zoom).</em></sub>
    </td>
    <td align="center" width="50%">
      <a href="docs/media/screen_remapper_controllers.png">
        <img src="docs/media/screen_remapper_controllers.png" alt="Xbox, PS5 DualSense, Switch Pro diagrams and Look Invert controls (click to zoom)" width="100%">
      </a>
      <br>
      <sub><em>Xbox Series, PS5 DualSense &amp; Switch Pro views with 4-Way Look Invert and Accessibility (click to zoom).</em></sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Display and HiDPI Support

All mod menus, controller diagrams, Pause tabs, Vote-to-Skip overlays, and nametags compute DPI-aware virtual coordinates so layouts stay clean across different resolutions:

| Aspect / Display | Layout Behavior |
|---|---|
| **16:9 Standard &amp; HiDPI** (`1080p`, `1440p`, `4K UHD`) | Native scaling with balanced proportions, crisp fonts, and sharp hardware diagrams. |
| **16:10 Handheld &amp; Laptop** (Steam Deck `1280x800`, `1920x1200`, `2560x1600`) | Extra vertical breathing room so bottom buttons and badges never clip. |
| **21:9 Ultrawide** (`2560x1080`, `3440x1440`) | Full-bleed dark side framing around a centered workspace so diagrams stay unstretched. |

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Troubleshooting and FAQ

- **Which game version is supported?**
  Built and tested against **Light Up The Town** `v1.2.1` (Steam AppID `3419910`, BuildID `27616768`, compatible with `v1.2.0` BuildID `27239059`, identical engine binary, `UE 5.4.4-35576357`), `LightUpTheTown-Win64-Shipping.exe` SHA-256 `961dc5b66f0c727fc080dc4c24acbe4e25ea232e184aa45d4fd08f9e70a1029c`. If the game updates later, `LUTT-Coop-Setup.exe` will warn you before installing (you can pass `--force` if the AOB signatures still match).
- **How can I verify my download?**
  Check your files against `SHA256SUMS.txt` from the release page:
  ```powershell
  Get-FileHash LUTT-Coop-Setup.exe, LUTT-Coop-v1.1.0.zip -Algorithm SHA256
  ```
- **Why did Windows Defender or my antivirus flag `LUTT-Coop-Setup.exe` or `winhttp.dll`?**
  This is a common false positive for new source-available game mods. Neither file is signed with a paid Windows code-signing certificate, and the mod uses a `winhttp.dll` proxy that hooks into Unreal Engine in memory (the same method used by mods like UE4SS and ReShade). Antivirus heuristics often flag brand-new unsigned DLL proxies and self-extracting installers until they build up reputation.
  - **Use the manual zip if the installer triggers SmartScreen:** `LUTT-Coop-v1.1.0.zip` only contains `winhttp.dll` and `README.txt`, with no `.exe` installer involved.
  - **Check the public GitHub Actions builds:** Every push to `main` is compiled and tested automatically on GitHub's public Windows runners under the [**Actions**](https://github.com/the-pravus/Light-Up-The-Town-Coop/actions/workflows/build.yml) tab, with GitHub build provenance attestations attached to the build artifacts.
  - **Inspect or compile it yourself:** All source code is right here in this repository and builds locally with `cargo build --release` (see [Building from Source](#building-from-source)).
  - **Verify file hashes:** Compare your download against `SHA256SUMS.txt` on the release page.
- **Do I need to forward ports?**
  - **Steam P2P:** No, Steam relays traffic automatically through Valve SDR.
  - **LAN / Direct-IP:** Allow **UDP `27777`** (gameplay) and **UDP `27778`** (local LAN discovery) in Windows Firewall when hosting over LAN or Direct-IP.
- **Can I change the LAN port from `27777`?**
  Yes. Open **Multiplayer &rarr; Host** and type any port from `1` to `65535` into the **`LAN PORT (UDP)`** box before clicking **Create Lobby** (it saves automatically to `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\config.toml`). You can also edit `lan_port` (and optionally `lan_beacon_port` for local LAN discovery, default `27778`) directly in `config.toml` and restart the game. Friends joining by Direct IP just enter `ip:port` in the join box, or pick the room from the LAN list.
- **Will older mod loaders conflict?**
  If you had older mod loaders installed, check the legacy cleanup option in `LUTT-Coop-Setup.exe` (or run with `--disable-legacy`) to move those files into `<game_dir>\_disabled_mods\` without deleting them.
- **Where are the logs if I run into a bug?**
  Logs are written to `%LOCALAPPDATA%\LightUpTheTown\Saved\CoopMod\lutt_coop.log`.
- **Can I still play solo with the mod installed?**
  Yep! Just play single-player as usual. You still get the Controls Remapper, Look Invert, and Accessibility options while your solo saves stay separate and untouched.

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Building from Source

LUTT-Coop is written in pure **Rust** targeting Win64 MSVC, with no Unreal Engine SDK installation needed. Engine offsets, AOB patterns, and UE 5.4.4 struct layouts are documented in [`docs/VERIFIED_OFFSETS.md`](docs/VERIFIED_OFFSETS.md).

### Workspace Layout (7 Crates)

| Crate | What It Does |
|---|---|
| [`crates/lutt-protocol`](crates/lutt-protocol) | Wire packet schema, Coin CRDT ledger, per-zone decoration dependency graph, Host/Moderator Sandbox actions, input conflict solver, Cutscene Vote-to-Skip state machine, and TOML config schemas |
| [`crates/lutt-gvas`](crates/lutt-gvas) | Pure-Rust UE 5.4.4 GVAS `.sav` binary reader/writer and local `UserOptions` grafting |
| [`crates/lutt-transport`](crates/lutt-transport) | Dynamic Steamworks v157 P2P SDR bridge + `X25519`/`ChaCha20-Poly1305` encrypted LAN/Direct-IP UDP ARQ transport and discovery beacon |
| [`crates/lutt-ue5`](crates/lutt-ue5) | UE 5.4.4 AOB scanner, reflection helpers, `FNamePool` / `GUObjectArray` / `ProcessEvent` bindings, and hook wrappers |
| [`crates/lutt-assets`](crates/lutt-assets) | Embedded Night-Sky UI art, 4 controller/keyboard diagrams, and 137 platform prompt glyphs |
| [`crates/lutt-coop-dll`](crates/lutt-coop-dll) | Single-DLL `winhttp.dll` proxy (matching all 70 System32 named exports and ordinals), Controls Remapper, Night-Sky Co-op &amp; Sandbox UI, save isolation, and gameplay sync |
| [`crates/lutt-installer`](crates/lutt-installer) | Standalone Win32 GUI + CLI installer (`LUTT-Coop-Setup.exe`) with embedded `winhttp.dll` |

### Prerequisites

- **Windows 10/11 (x64)** with **Rust** (`stable-x86_64-pc-windows-msvc`) and **MSVC Build Tools**
- **PowerShell 7+** (`pwsh`) or Windows PowerShell 5.1
- **Python 3.10+** (standard library only, used by `scripts/audit_pe.py` to check the Win64 PE export table and imports)

### Build, Test &amp; Package

```powershell
# 1. Run the workspace release test suite (warnings denied)
$env:RUSTFLAGS = "-D warnings"
cargo test --workspace --release --all-targets

# 2. Build winhttp.dll, verify the 70 System32 PE exports and imports,
#    embed it into LUTT-Coop-Setup.exe, and write dist/ artifacts
powershell -ExecutionPolicy Bypass -File scripts/package_release.ps1

# 3. Run the standalone PE export/import check directly
python scripts/audit_pe.py --dll target/release/winhttp.dll

# 4. (Optional) Copy your local build straight to your Steam install
powershell -ExecutionPolicy Bypass -File scripts/deploy_dev.ps1
```

`scripts/package_release.ps1` outputs three files into `dist/`:
- `dist/LUTT-Coop-Setup.exe`: offline GUI + CLI installer with `winhttp.dll` embedded
- `dist/LUTT-Coop-v1.1.0.zip`: drag-and-drop archive (`LightUpTheTown/Binaries/Win64/winhttp.dll` + `README.txt`)
- `dist/SHA256SUMS.txt`: lowercase SHA-256 checksums for `LUTT-Coop-v1.1.0.zip`, `LUTT-Coop-Setup.exe`, and `winhttp.dll`

<p align="center">
  <img src="docs/media/divider_lights.gif" alt="" width="100%">
</p>

## Credits &amp; Disclaimer

LUTT-Coop is an unofficial, fan-made community mod and is not affiliated with or endorsed by **Meadow Studios**. Huge thanks to **Meadow Studios** for creating *Light Up The Town*. Please support the game on Steam!

> [!NOTE]
> ### Community Shout-Out: BadSignal Software
>
> A huge thank you to [**ShadowCanvas815**](https://github.com/ShadowCanvas814) and [**Ctr1_sOftw4re**](https://github.com/Ctr1s0ftw4re) ([**BadSignal Software**](https://github.com/BadSignal-Software)) for all the heart and work they put into *Light Up The Town* modding! Their [**Lutt-Net**](https://github.com/BadSignal-Software/Light-Up-The-Town-Multiplayer-Mod) project sparked the idea to add flying here and helped highlight several polish details along the way (held light sizing, off-hand bulbs, mid-air throws, and the main menu fade-out). Be sure to check out their work and keep an eye out for their upcoming mods:
>
> [![BadSignal Software](https://img.shields.io/badge/GitHub-BadSignal%20Software-181717?style=flat-square&logo=github)](https://github.com/BadSignal-Software)
> [![Lutt-Net](https://img.shields.io/badge/Project-Lutt--Net-6f42c1?style=flat-square&logo=github)](https://github.com/BadSignal-Software/Light-Up-The-Town-Multiplayer-Mod)
> [![Mod Manager](https://img.shields.io/badge/Tool-Mod%20Manager-2ea44f?style=flat-square&logo=github)](https://github.com/BadSignal-Software/Light-Up-The-Town-Mod-Manager)
> [![Save Manager](https://img.shields.io/badge/Tool-Save%20Manager-0969da?style=flat-square&logo=github)](https://github.com/BadSignal-Software/Light-Up-The-Town-Save-Manager)

## License

LUTT-Coop is source-available: you are welcome to read the code, check it for security, and compile personal builds locally, while redistribution, re-uploads, and modified forks require permission. See [LICENSE](LICENSE) for the full terms.

<p align="center">
  <sub>Happy decorating!</sub>
</p>
