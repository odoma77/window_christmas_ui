# Native app folder widget (local fork)

Goal: replace the user's WPF desktop widget `DesktopGlassBox` (`..\DesktopGlassBox\Program.cs`, autostarted from
`HKCU\...\Run`) with an iOS-style app folder drawn natively by Seelen, with the same glass as the native dock
(`NATIVE_DOCK_PLAN.md`): acrylic by default, clear glass optional.

## Decisions

- Lives in the Seelen fork (`src/background/widgets/native_folder/`), sharing the dock's glass, icon and launch code
  (`src/background/widgets/native_glass/`).
- Same item store as the WPF widget: the files in `~/.desktop-box/default` (shortcuts moved there from the desktop), so
  existing items carry over.
- Settings `appFolder { enabled (default false), glassMode, title }` on the Seelen settings root; tile position kept in
  `~/.desktop-box/native.json` (changes on every drag, so not in `settings.json`).
- Look (revised 2026-11-26 at the user's request): collapsed = rounded glass tile (corner ~22 %) with a 4x4 grid of 16
  mini icons; expanded = the same square layout magnified (440 DIP), no title, app names fading in, more than 16 apps on
  further pages (dots, wheel, swipe on empty space). The zoom maps the panel exactly onto the tile at its small end
  (fixed point C = T / (1 - s)), on the compositor (no window resizing per frame: that was the WPF widget's stutter).
- Order: by usage (launch from the folder = 5 points, a minute as the foreground app = 1, half-life 7 days,
  `~/.desktop-box/usage.json`, `native_folder/order.rs`); apps of one brand stay together (maker from the exe version
  info, else the first word of the name), brands ordered by their best app. Held while the folder is open, applied after
  it closes.
- The window sits on the desktop layer (always at the bottom of the z-order).

## Slices

1. Settings; shared glass module; collapsed tile with mini icons at the saved position; vault folder watching. **Done
   2026-11-26** — seen on screen: 160 DIP acrylic tile at the WPF widget's position (639,60 px at 150 %), rim and sheen,
   the vault's 2 apps as mini icons. The dock now uses the shared `widgets/native_glass` (glass panel, icons, clear
   glass) and still starts fine. Enabled through `settings.json` only (no settings UI yet); the WPF widget still runs on
   top of it at the same place until slice 4 retires it.
2. Expanded panel: title, icon grid with labels (DirectWrite), zoom open/close, click to launch, close on outside click
   / Esc. **Done 2026-11-26** — verified on screen: the tile opens into a 420 DIP glass panel ("Apps" title, 4-column
   grid, Korean names, ellipsis), zooming out of the tile; hover highlight; a click outside (focus leaves) zooms it back
   and the window returns to the tile size at the bottom of the z-order; clicking an item launched it (checked with a
   marker-writing test shortcut, removed afterwards); a shortcut dropped in the vault appeared at once with its
   extracted icon. The window is resized only twice per open/close. Esc not tried yet. Text: `IconCache::text`
   (DirectWrite, grayscale AA, soft shadow, ellipsis trimming).
3. Drag & drop: desktop icons into the folder (OLE drop target, elevated move for the public desktop), items out to the
   desktop, drag the tile with grid snap. **Done 2026-11-26** — verified with real mouse input: dragging the tile moves
   it and snaps it to the 84x102 DIP desktop grid on release (saved to `~/.desktop-box/native.json`); an OLE file drag
   dropped on the tile brightens it and moves the file into the vault (result `Move`); an app dragged out of the opened
   folder is handed to the shell, which moved it where it was dropped. Code: `native_folder/windows_dnd.rs`
   (`IDropTarget`, `IDropSource`, shell data object), `move_into` / `save_tile_position` in `mod.rs` (snap and rename
   logic unit-tested). Not tried: the elevated move of public-desktop shortcuts. Testing note: the tile sits at the
   bottom of the z-order, so test clicks must land where no window covers it.
4. Context menus (item: launch, open location, move back to desktop; folder: icon size, open vault, quit), settings UI,
   retire the WPF widget autostart. **Mostly done 2026-11-26** — verified: item menu (Open / Open file location / Move
   to desktop) with the folder staying open while it is up; folder menu (Show folder in Explorer — clicked, opened the
   vault —, Acrylic/Clear glass with a check mark, Turn off app folder); Esc closes the opened folder. Settings UI: Dock
   page > "App Folder (native)" (show, glass, folder name). Menus run off the folder thread and are watched until their
   window hides (the menu widget doesn't report dismissals). Not done: the WPF widget was only stopped; its autostart
   (`HKCU\...\Run\DesktopGlassBox` = `"%USERPROFILE%\.desktop-box\DesktopGlassBox.exe"`) is kept until the fork runs on
   its own after a reboot (today it runs from `npx tauri dev`), or the folder would vanish after a restart. Icon size
   presets of the WPF menu not ported. Security: the elevated move no longer builds a `cmd /c move` line from file
   names; it uses `IFileOperation` (`windows_dnd::shell_move`). 4b. 4x4 redesign, pages, usage order. **Built
   2026-11-26** — clippy clean, 7 unit tests (ordering, brand key, decay, snap, rename) pass, the dev build runs it with
   no folder errors in the log. Not seen on screen yet (screen control was declined): check the tile, the zoom, names
   fading in, paging by dots / wheel / swipe, and that the order changes only after closing. For that, 20 test shortcuts
   `zz test 01..20.lnk` were put in the vault; remove them afterwards. Code: `order.rs`, `Grid` / `PanelLayout` in
   `mod.rs`, strip + dots + `slide_to` / `follow_swipe` / `on_wheel` / `on_usage_tick` and `company_name` in
   `windows.rs`. Touchpad (2026-11-26, user request): a two-finger sideways swipe arrives as small horizontal wheel
   steps; the pages follow the fingers and, 140 ms after the steps stop, settle on the next page (travel >= 28 % of a
   page, 1300 wheel units per page, at most one page per swipe) or back (`native_folder/paging.rs`, unit-tested). Whole
   120-unit notches (mouse wheel, tilt wheel) and vertical two-finger scrolls turn one page per notch/flick. Touchpad
   tap = click and press-and-drag on empty space = swipe already worked. Not yet tried on the real touchpad. 4c.
   Smoother closing, vault on the desktop (2026-11-26, user request).
   - Closing stuttered: the one window had to shrink back to the tile while the tile visual moved back to (0,0); a
     window resize and a visual change can't land in the same frame, so the tile jumped/blinked for a frame (opening had
     the same race). Now the opened folder is a second window (`SeelenNativeAppFolderPanel`, same compositor): the tile
     window never moves or resizes; the panel window is shown (still transparent) on open and hidden after the close
     animation. The tile and panel cross-fade only near the small end, where they lie on each other, the lower one
     first; closing uses an ease-in-out curve (230 ms). Built and running; not seen on screen.
   - The apps now live in `Desktop\<folder name>` (`Desktop\Apps`; the settings' "Folder name"), hidden while the widget
     runs and shown again when it stops, when Seelen exits (`on_app_exit`) and on Windows shutdown (`WM_ENDSESSION`). A
     crash or a killed process leaves it hidden until the next start. On first run `~/.desktop-box/default` moved there
     (done: 22 items, `Hidden` set); the vault path is recorded in `~/.desktop-box/vault.txt`. Renaming never takes over
     a folder the user already has (the vault keeps its name). Side effect: the WPF widget, still autostarted, reads the
     old store, which is now gone.
   - Opening looked jumpy (user, 2026-11-26), closing fine. Causes found: the opening curve (0.2,0.9,0.25,1) did about a
     quarter of the growth in the first frame and half by the second; and the panel (22 icons + names) was built at the
     moment of opening, which can delay the first frame while the time-based animation runs on. Now: curve
     (0.3,0.55,0.2,1) over 280 ms, a one-frame start delay holding the start values, and the panel built ahead of time
     while closed (resting small and transparent in the hidden window; rebuilt when the folder changes; clear glass
     still builds on open because its capture would run all the time). Opening time is logged at trace level ("opening
     took"). Not seen on screen.
   - WPF widget autostart removed at the user's request (value backed up in the session scratchpad:
     `"%USERPROFILE%\.desktop-box\DesktopGlassBox.exe"`).
   - Blank icons (Claude, Adobe 2027 apps, Android Studio, spacedesk, Figma): their shortcuts point to shell items, not
     files, so the extractor's `resolve_lnk_target` gave an empty path ("File not found: "). `icon_extractor/windows.rs`
     now falls back to the shell icon of the shortcut itself. The old failures were cached in
     `%LOCALAPPDATA%\com.seelen.seelen-ui\icon_failures3.yml` (never retried) and were removed; all ten then extracted
     (236-256 px; Claude only 72 px, the shell's size for that packaged app).
   - Tile placed under the top bar on first start: the folder started before the top bar reserved its space. The tile
     window now re-lays out on `WM_SETTINGCHANGE(SPI_SETWORKAREA)`, `WM_DISPLAYCHANGE`, `WM_DPICHANGED`, and once 4 s
     after start.
5. Desktop around the folder (2026-11-26, user request), `native_folder/desktop.rs` + `windows_desktop.rs` (a "Desktop
   Keeper" thread living with the folder):
   - Desktop icon positions are remembered: every 15 s the positions of the desktop view (Explorer's `IFolderView` via
     `IShellWindows`, by shell parsing name) are saved to `~/.desktop-box/desktop-layout.json`; at start, once the work
     area has been stable for 3 s (the top bar reserves its band after sign-in and Explorer pushes icons out of it),
     saved positions are put back ONCE, at start (also restoring on later work area changes undid the user's own moves
     whenever the smart dock widget showed or hid the dock). Saved every 1 s while running (`SelectAndPositionItems` to
     restore). First run: the layout at that moment became the reference.
   - White minimal folder icon (`folder-white.ico`, embedded, written to `~/.desktop-box`) on every desktop folder while
     Seelen runs: `IconResource` in each folder's `desktop.ini` + read-only folder; originals (exact ini bytes,
     attributes) in `folder-icons.json`, put back on Seelen exit, on `WM_ENDSESSION` and when the folder is turned off.
     UTF-16/UTF-8 ini are edited (other sections kept); ANSI ones (취업, 프리랜서: localized names) get our section
     appended. Verified: 7 folders got the icon, 9 positions saved. Not seen on screen. Not covered: folder shortcuts
     (`linux.lnk`), the public desktop.
   - Dock preview sometimes far from its icon: the autosizer placed each new size relative to the "current" frame, which
     async moved/resized events can roll back to the previous anchor when hovering quickly.
     `libs/core/.../3_autosize.ts` now places an anchored popup (trigger with `desiredPosition`) from the anchor on
     every resize.
   - The old WPF widget came back after the reboot: its HKCU Run value had survived (the earlier removal ran inside the
     tool sandbox); verified gone outside the sandbox on 2026-11-26.
   - White folders, the hard way (2026-11-26). Three separate reasons kept folders yellow:
     1. Windows ignores the icon of an ANSI `desktop.ini` (취업/프리랜서 had Korean ANSI ones with localized names): it
        is always written as UTF-16 now (text decoded with the system code page, other sections kept; exact original
        bytes still restored).
     2. Explorer keeps each folder's desktop.ini in memory and a file write doesn't make it re-read: the icon is also
        set through `SHGetSetFolderCustomSettings` (FCSM_ICONFILE), and removed through it first on restore.
     3. The desktop keeps the pictures it drew: `SHCNE_ASSOCCHANGED` (flush) after changes, plus a second date touch 2 s
        later. A desktop refresh (F5 / IShellView::Refresh) made it worse (redrawn from Explorer's stale memory) and is
        not used. Folder shortcuts (`linux.lnk` to `\wsl.localhost\...`) are recognised by the target attributes stored
        in the .lnk (no access to the target) and get the icon via IShellLink; restored on exit. Folder dates are
        restored on exit (`modified_ms`). Verified with shell renders (IShellItemImageFactory, 32-256 px): white after
        start, the exact originals after quit, white again after a new start (sign-in case).
   - Desktop icons "resetting" while arranging (2026-11-26): it was always this code, never Explorer. v1 put the saved
     layout back on every work area change (the smart dock widget toggles the dock); a later "Explorer revert" detector
     mistook the user's multi-icon drags back onto old grid places for reverts and fought them (3 rounds until its cap).
     A 100 ms monitor of Explorer's own list view (scratchpad `icon_monitor.ps1`, LVM_GETITEMPOSITION) showed Explorer
     moving nothing by itself. Final rule: restore once at start, then only save (every 1 s); icons are never moved
     while Seelen runs.
