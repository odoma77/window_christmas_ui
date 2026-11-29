# Native glass dock (local fork)

Goal: replace the WebView dock (`@seelen/weg`) with a dock rendered by the Rust backend through Windows.UI.Composition,
for the lowest CPU/GPU cost and a real glass material. Seelen's backend (windows tracking, dock items, icons, preview
and context-menu widgets) is reused.

Prototype and measurements: `..\glass-dock-proto` (`RESULTS.md`).

## Decisions

- Two glass modes, switchable: **Acrylic** (default; DWM host backdrop, ~0 cost, system blur strength) and **Clear**
  (Graphics Capture + Direct2D light blur + edge refraction; DWM GPU ~4-18 %, so capture runs only while the dock is
  visible).
- New settings on `SeelenWegSettings` (backward compatible, struct-level `serde(default)`): `renderer: Webview | Native`
  (default `Webview` until the native dock reaches parity) and `glassMode: Acrylic | Clear` (default `Acrylic`).
- With `renderer = Native`, `WIDGET_MANAGER.reconcile()` does not deploy the `@seelen/weg` webview and syncs the native
  dock instead. The native taskbar stays hidden (weg is enabled).
- The native dock owns one thread: Win32 window(s) + DispatcherQueue + Compositor + message loop. Other threads talk to
  it through a channel and a `WM_APP` wake-up message.

## Known issues

- Unrelated to the native dock: for ~10 min after every start, one thread of `seelen-ui.exe` burns a full core (580 s
  CPU in 11 min, measured 2026-11-26). Cause (stack sampled): `system_modules/user_folders/application/windows.rs:78`
  watches Desktop/Downloads/Documents/... recursively with `notify-debouncer-full`'s `FileIdMap` cache, whose `add_path`
  opens every file of the whole tree (no depth limit, no ignore list; this machine has build/`node_modules` trees under
  Desktop). Same code in Store 2.8.11, so not debug-only. **Fixed in this fork 2026-11-26:** `NoCache` via
  `new_debouncer_opt` (the handler never uses file ids) + events deeper than `max_scan_depth` or under
  `is_ignored_entry` dirs are ignored (`domain::is_relevant_change`, unit-tested). After restart: 1.7 % CPU at 1 min
  uptime instead of a full core for ~10 min. Worth reporting upstream.
- `settings.json` is not watched; edits to the file apply only on restart. Use the settings UI (`state_write_settings`)
  for live changes.
- Clear glass hides the dock from screenshots/recordings (`WDA_EXCLUDEFROMCAPTURE`).

## Slices

1. Settings fields; native dock thread and window; glass capsule (both modes) at the dock position of the primary
   monitor; live switch on settings change; selectors in the settings UI (Dock > Dock Renderer / Glass Material). **Done
   2026-11-26** — verified by restarting with each mode (acrylic seen on screen; clear: no draw errors, DWM GPU ~8.7 %).
   The live switch from the settings UI was not clicked through yet. Code: `src/background/widgets/native_weg/`.
2. Items: pinned items (`WEG_ITEMS_MANAGER`) + open windows (`UserAppsManager`), matching rules of
   `widgets/weg/cli.rs::get_windows_for_item`, icons (icon packs -> WebP decode -> composition surfaces), capsule width
   from item count, running/focused indicators. **Done 2026-11-26** — seen on screen: 11 app icons, running dots, focus
   pill following focus live. The dock thread rebuilds its model on `request_refresh()` (windows, focus, icon packs,
   settings), bursts coalesced. Not yet: plugin items (start menu, show desktop, trash), media item, icon packs other
   than the system pack, SVG icons (placeholder square), per-monitor docks. Pins made from other UIs while the native
   dock runs are not persisted (the webview dock used to save them).
3. Input: hover highlight, click (launch / toggle / preview when several windows), middle click, preview via
   `Handlers::trigger_widget`, context menu (needs a native owner path). **Done 2026-11-26** — verified on screen: hover
   highlight, hover preview after 350 ms, preview on click for multi-window apps, single-window toggle (restore + focus,
   then minimize), context menu (pin/unpin, run, open location, run as admin, close, end task) and its callbacks
   (`listen_any` on `native-weg::app-menu`). Middle click not tried yet. Also: icons drawn at 80 % of the slot, ends
   padded by `padding + 35 % of the slot`, shadow moved to a click-through window behind the dock (drawn once by
   Direct2D with the capsule cut out, so the glass doesn't see it). Lessons: dock actions run off the dock thread
   (widget webview creation waits on the owner thread: deadlock otherwise), and the menu has no owner window (Windows
   activates the owner when the menu closes). Not yet: drag to reorder, tooltips, "edit app icon" / "copy handles" menu
   entries; menu labels are English only (repo rule: only `en.yml` is edited by hand).
4. Auto-hide (`hideMode` logic ported from `weg/state/hidden.svelte.ts`), app-bar registration for `Never`, hide on
   fullscreen, reveal on attention. **Done 2026-11-26** — verified with hide mode `Always` (set by the user's own
   `@local/desktop-box` widget while windows are open): hidden with the mouse away, slides in at the bottom edge, stays
   while the mouse is on it, slides out after `delayToHide`. Mouse trigger hooked into the existing 100 ms cursor poll
   (`platform/cursor/windows.rs` -> `native_weg::on_cursor_moved`), waking the dock only on zone enter/leave. Hidden =
   windows hidden and clear-glass capture stopped. Also verified (smart widget paused for the test): `OnOverlap` hides
   behind an app window and shows on the bare desktop; `Never` keeps it shown and reserves the band (work area bottom
   1600 -> 1492, released again when leaving `Never`); a fullscreen window hides it at once, even in `Never`. Not tried:
   attention reveal. Icons now 64 % of the slot (user asked). The popups the dock opens (window preview, context menu)
   count as part of the dock while visible under the mouse (`track_popup` remembers their HWND once; the cursor poll
   checks visibility and rect with plain Win32) — verified: the dock stays up with the mouse on the preview or the menu,
   and slides out once the mouse leaves both.
5. Clear glass hardening: sturdier own-redraw echo rule, capture only while visible.
6. Compositor animations: show/hide slide, item add/remove, hover magnification.
7. Per-monitor docks, badges, instance counter, media and plugin items, settings UI polish.

## Top bar (2026-11-26, user request)

- Layout lives in `%APPDATA%\com.seelen.seelen-ui\data\seelen-fancy-toolbar\state.yml` (read only when Seelen starts):
  left = an inline item showing "user" (opens the user menu), center = `@default/focused-app` (icon + app name only),
  right = tray ... quick settings, then `@seelen/tb-calendar-popup` last. Keyboard/IME selector removed.
- Date format setting: `YYYY년 M월 D일 A hh:mm` ("2026년 11월 26일 오후 07:47").
- Fork change: the toolbar reserves 12 DIP more than its height (`DESKTOP_GAP_DIP`, `withDesktopGap` in
  `src/ui/svelte/fancy-toolbar/state/settings.svelte.ts`), so desktop icons and the native widgets sit lower; the
  widgets follow the work area.
- The original `state.yml` was backed up in the session scratchpad (`toolbar-backup`), which a reboot may clear.
- Maximized windows covering the top bar (user report 2026-11-28, Premiere and every other app): Explorer had crashed
  (21:58, executing code in an unloaded module, like the 2026-11-26 crash in `sluhk.dll_unloaded`) and restarted. The
  shell forgets every app bar when it restarts, so the work area was the whole screen again, and Seelen never registered
  the toolbar again (`REGISTERED_BARS` still listed it). Now an "App Bar Guard" thread keeps a hidden top-level window
  that listens for `TaskbarCreated` and registers the known app bars again with their last areas (`start_app_bar_guard`
  in `widgets/webview/windows.rs`). Checked by removing the toolbar's app bar from outside (work area back to the whole
  screen) and broadcasting `TaskbarCreated`: the work area came back at once. The native dock's own app bar (hide mode
  `Never` only) is not covered. The Explorer crash itself: see the next section.

## Explorer crashes after Seelen restarts (2026-11-28, fixed)

- Explorer crashed 2026-11-26 17:07 and 2026-11-28 21:58 (access violation, execute, in unloaded code). Both dumps
  (`%LOCALAPPDATA%\CrashDumps\explorer.exe.*.dmp`, read with a small minidump parser and dbghelp + `sluhk.pdb`): the
  crashing thread ran in an unloaded copy of `sluhk.dll`, the tray hook DLL Seelen loads into Explorer. The 11-28 dump
  had 5 threads in sluhk code (3 in the first unloaded copy, 1 in the second, 1 in the loaded one); the loaded one was
  `interprocess::os::windows::linger_pool::persistent_thread_main`.
- Cause: the hook sent its notifications with `AppIpc::send_sync`, i.e. the `interprocess` named-pipe client with a
  per-call watchdog thread (`with_io_timeout`). When a send times out (Seelen quitting or restarting), the stream is
  left unflushed and `interprocess` hands it to its linger pool, a thread that lives forever, inside Explorer. Seelen
  quits, the hook is removed, Explorer unloads the DLL, the thread stays; when it wakes up, Explorer crashes. Every
  Seelen restart could plant one.
- Fix: the hook DLL now does the exchange itself (`pipe_exchange` in `src/hook_dll/src/lib.rs`): `CreateFileW` on the
  app's pipe, overlapped `WriteFile` / `ReadFile` up to the end-of-transmission byte, `WaitForSingleObject` with the
  same 3 s deadline, `CancelIoEx` on timeout. No threads are created in Explorer. Checked: 107 tray events reached
  Seelen in the first 2 minutes, and a live dump of Explorer afterwards showed no thread in the loaded `sluhk.dll` (only
  the 2 left by the previous copies, which need one Explorer restart to go). After that restart (2026-11-29): no sluhk
  copy left in Explorer; quitting Seelen with the hook loaded and busy left the unloaded copy with 0 threads.
- Found on that restart: the tray hook is installed on the thread of `Shell_TrayWnd` only once, at start, so it died
  with Explorer and was never installed again (same upstream): the tray stopped getting new icons until Seelen
  restarted. Now `TrayHookLoader` keeps the DLL loaded and `rehook`s when a new `Shell_TrayWnd` is created (hook manager
  `Created` event), before Explorer broadcasts `TaskbarCreated`; 3 s later it asks the apps for their icons again in
  case the broadcast came first. A second `Created` for the same window and thread does nothing, so Seelen's own
  `TaskbarCreated` broadcast can't loop.

## Installed build (2026-11-26)

The fork now runs on its own after a reboot, without `npx tauri dev`:

- Built with `npx tauri build --no-bundle` (13m44s, LTO) plus `cargo build --release -p sluhk` (tray hook DLL, built
  separately like the official CI does).
- Installed by copying into `%LOCALAPPDATA%\Programs\SeelenUI-fork`: `seelen-ui.exe`, `slu-service.exe`, `slu.exe`,
  `sluhk.dll`, `SHA256SUMS`, `SHA256SUMS.sig`, `static\`.
- Startup: the existing Task Scheduler task `\Seelen\Seelen UI Service` (logon, highest) was re-registered by running
  the installed `slu-service.exe` once elevated (UAC); it now runs `...\SeelenUI-fork\slu-service.exe --startup`, which
  starts the sibling `seelen-ui.exe`. Checked by quitting and starting that task: app from the install folder, integrity
  check passed, dock and app folder up.
- `utils::LOCAL_FORK`: no official update check (the official installer would replace the fork and take the task), and
  release builds are not signed with the release key (build.rs writes a placeholder signature; the app skips the
  signature check, still checks checksums).
- To update the install: rebuild, `slu.exe quit`, copy the files again, start the task.
  `scripts\local-fork-build.ps1 -Mode Test|Final` does all of it (2026-11-27, user rule): **Test** for trying a change
  (release profile overridden by env vars: no LTO, 16 codegen units, incremental), **Final** only for changes the user
  confirmed (full profile from Cargo.toml). The installed mode is in `build-mode.txt` in the install folder. Switching
  modes rebuilds every crate once.
- The Store Seelen 2.8.11 is still installed but not started; running it would take the task.

## Seelen restarting by itself (2026-11-27, open)

- Seen 23:30:58 and 00:24:55 / 00:25:29: the app stopped answering its IPC pipe (no log, no crash dump though WER
  LocalDumps is on, so a hang, not a crash) and the service killed and relaunched it at the first failed check; a third
  relaunch then quit by itself because the startup "webview optimal state" check timed out (6.8 s) on the busy system.
  Both hangs came shortly after dock-preview window captures, the first did not: cause unknown.
- Changed: the service waits `HANG_GRACE` (10 s) before restarting an app that was answering (logs "answered again after
  Ns" when it recovers); before killing a still-alive app it writes a minidump (`logs\seelen-ui-hang-<time>-<pid>.dmp`,
  stacks + referenced memory, 5 kept) to find where it hangs (`seelen_ui.pdb` in target\release matches the installed
  build; analysis needs a debugger, e.g. WinDbg). The app no longer exits on a failed/timed-out webview check
  (`LOCAL_FORK`).
