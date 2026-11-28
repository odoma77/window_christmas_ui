# Native snow (local fork, Christmas 2026)

Snow falls over the whole primary screen, piles up on the top edge of app windows and on the dock, and can be played
with (snowballs, snowmen, a snowplow). Reference: a macOS app shown in a reel the user shared on 2026-11-27 (mechanics
only; all drawings are our own). Winter wallpapers from that app are out of scope (user, 2026-11-27).

## Decisions

- Lives in the fork, like the clock (`widgets/native_snow`), one thread: Win32 windows + DispatcherQueue + Compositor +
  message loop.
- Settings root `snow`: `enabled` (off by default), `amount` (`Light | Normal | Heavy`), `onWindows` (piles on app
  windows; the dock always gets snow). Turned on in the settings app (dock page, next to the clock). The tray menu
  changes `amount` / `onWindows` and "끝내기" sets `enabled = false`; writes go through `FULL_STATE` + `write_settings`
  **off the snow thread** (the reconcile that follows calls `native_snow::sync()`, which joins the snow thread).
- Menu = a tray icon (our own process), shown by the top bar's tray. Korean labels (user's own fork; same as the clock).
- One overlay window: full primary monitor, topmost, click-through (`WS_EX_LAYERED |
  WS_EX_TRANSPARENT`), never
  activated, no redirection bitmap. Hidden while the foreground window is fullscreen.
- The falling flakes are in a second full-screen window at the bottom of the z-order (on the desktop, like the clock
  card; `SeelenSnowfall`), so app windows hide them (user request, confirmed 2026-11-27). Piles, balls, snowmen, falling
  clumps/powder and the plow stay on the topmost overlay, cut by the windows in front. The desktop cards hide the flakes
  too.
- Opening the app folder (its panel window `SeelenNativeAppFolderPanel` shows over the tile) takes the tile out of the
  snowy surfaces: its snow falls off and the bodies on it fall, like a closed window; the tile gets snow again from
  scratch once the folder closes (user's choice, confirmed 2026-11-27).
- Screen recorders (user report 2026-11-27, oCam): recording captured the snow, but oCam's region frame is a topmost
  layered window as big as the screen (per-pixel alpha, not click-through), so it counted as a window in front of
  everything and cut every pile and body away. A layered see-through window (per-pixel alpha, color key or partial
  opacity) covering the whole screen now neither hides snow nor counts as fullscreen (`is_see_through`). Confirmed by
  the user in an oCam recording 2026-11-27 (Final build installed 21:21).
- Falling flakes in recordings (user report 2026-11-28, oCam): the snow stuttered in recordings because oCam dropped
  frames (30 fps set, 22-23 fps recorded, a third of the frames late). Measured on the user's PC (screen drawn by the
  Radeon 610M iGPU, 2560x1600 at 60 Hz) with oCam recording: DWM used 75-85 % of a core and 54-63 % GPU with Heavy snow,
  18 % / 32 % with Light, 1 % with the snow off. The cost grew with the number of flakes (one sprite and two animations
  each); the glass cards made no difference. Since then the flakes are drawn in 4 depth layers (`flakes.rs`): one
  picture per layer, stacked twice and scrolled down by its own height forever, swaying sideways as a whole. Same sizes,
  opacities and speeds; flakes of a layer now sway together. Result with Heavy snow and the desktop fully visible: 30
  fps, no late frames, DWM 8-10 % CPU / 11 % GPU (Test build, 2026-11-28).
- "Show desktop" (Win+D) raises the desktop window (`Progman`) over the app windows, and so over the cards at the bottom
  of the z-order (app folder tile, clock) and the falling flakes. Their snow is on the topmost overlay and stayed,
  floating where the tile had been (found 2026-11-28). The desktop window now counts as a cover for the windows under it
  only: the cards' snow and bodies hide with them and come back with them. Bodies on the screen floor stand on the
  desktop and stay. The cards and the flakes themselves are still hidden by Windows while the desktop is shown.
- Falling flakes cost no CPU: compositor animations looping forever; DWM moves them (first one sprite per flake, now 4
  layer pictures, see above). Light/Normal/Heavy = 90/220/480 flakes.
- Piles are not collisions of the drawn flakes: each surface (window top edge, dock top) grows by random small lumps at
  a rate set by the amount, capped, tapered at the ends. One sprite + D2D drawing surface per pile, redrawn only when it
  grew or what covers it changed; moved with `SetOffset` when its window moves (WinEvent hooks on the snow thread, low
  latency).
- A pile is cut where a window higher in the z-order covers it (D2D geometry exclude).
- Windows that get snow: visible, not minimized/maximized/cloaked/tool windows, at least 160 DIP wide, not ours (except
  the clock and app folder cards), on the primary monitor. The visible frame comes from `DWMWA_EXTENDED_FRAME_BOUNDS`.
- When a window closes, minimizes, maximizes or gets narrower, its snow falls: the pile turns into chunks that fall with
  gravity (per-frame timer only while chunks exist) and add to the first surface below them, or leave the screen.

## Slices

1. Settings + settings UI switch; snow thread, overlay, falling flakes, tray menu (눈 멈추기 / 눈 양 / 창 위에도 쌓기 /
   쌓인 눈 치우기 / 끝내기); piles on windows and dock; snow falls when a window goes away. **Confirmed by the user on
   screen 2026-11-27** (installed as a Test build; `snow.enabled` set in settings.json, backup
   `%USERPROFILE%\seelen-backup-20261126\settings.before-snow.json`). Rounds of user feedback the same day, all applied:
   - Piles follow rounded top corners (`corner_drop`; window 8 DIP, clock 35 DIP, folder tile 22 % of its side, dock =
     half its height) and thin over them.
   - Texture instead of a flat shape (`texture.rs`): grains along the crest, grains hanging over the bottom edge (ragged
     underside), crystals/faint specks inside, a few glints, a light shadow. Shading toned down once ("too many
     shadows").
   - One grain size everywhere (`grain_dip`, 1.6–5 DIP, mostly small): falling flakes, pile grains and shed powder.
   - Moving a window sheds powder (`shed_fraction` from smoothed speed/acceleration, more at the trailing end; inertial
     `slide`; a hard stop throws snow forward). Powder keeps 80–100 % of the window's speed, then air drag.
   - Falling snow (powder and clumps) is a precomputed flight (`fly`) played as a compositor keyframe animation, landing
     worked out at launch: our thread was too busy during drags and per-frame moves froze mid-air. Lesson: WM_TIMER
     starves while a drag floods the queue. Not done: a window widened to the right keeps a step where its old end was
     (new part bare).
2. Snowballs (press on a pile: mitten cursor, scoop, roll to grow), snowman (two balls stacked, then arms, eyes, nose,
   hat one by one), 5 looks, idle animation (breathing, waving, dancing), throwing with wall bounce; menu 눈사람 만들기
   / 눈사람 모두 치우기. Decisions (user, 2026-11-27): the mitten shows over snow at least 4 DIP thick, no modifier key;
   snowmen stand on window tops, the dock or the screen floor and fall when their window goes away; nothing is saved (a
   restart clears them, like the piles). Design:
   - The overlay stays click-through. A tiny "grab" window (layered, alpha 1, so it takes the mouse but shows nothing)
     is placed exactly over the thick snow, ball or snowman under the cursor; the cursor poll (`platform/cursor`, 100
     ms) tells the snow thread when the cursor enters or leaves one of the published zones. Clicks elsewhere are never
     taken.
   - Press on snow scoops a ball (`Pile::scoop`); dragging it along snow rolls it bigger (`Pile::scoop` under its
     footprint, rotation by distance / radius). Release throws it with the mouse's speed: a precomputed flight (bounces
     off the screen sides and top) played on the compositor, landing on snow, the floor, or another ball (two balls = a
     snowman).
   - Snowman: own drawings (body, head, stick arms, coal eyes and mouth, carrot nose, hat, scarf), 5 looks; decorations
     pop in one by one; idle loop on the compositor (breathing, waving, a little dance). Drag to pick up, release to
     throw.
   - Bodies on a window move with it and fall when it goes away.
   - Pure logic in `snowman.rs` (looks, sizes, stacking, throw speed, body flight). **Confirmed by the user on screen
     2026-11-27** (Test build): menu snowmen, mitten, scooping, rolling and throwing work. Bug found on the way: the
     grab window was counted as a window covering the snow, which cut the pile away under the mitten — it is now skipped
     like the overlay and the tray window. Code: `native_snow/windows/play.rs`. Then (user report, confirmed fixed the
     same day): balls and snowmen on a window showed in front of windows above it (the overlay is topmost). Each resting
     body is now clipped to the biggest box the windows in front leave visible (`snowman::visible_part`; windows in
     front of its window, or of everything for bodies on the floor) and only that part takes the mouse. A window over
     just a corner hides a little more than it covers.
3. Snowplow over the dock (menu 제설차 부르기) and 사용법. **Confirmed by the user on screen 2026-11-27.** The truck
   (own drawing) drives left to right on the compositor; the snow is pushed on the frame timer (`Pile::plow`: everything
   behind the blade gathers in a wedge ahead of it, the rest falls off the far end); balls and snowmen on the dock are
   flung off. The menu item was always greyed at first: with hide mode `Always` the dock is hidden whenever the tray
   menu (top of the screen) is open. Now it only needs the native dock to run: calling the plow holds the dock up
   (`native_weg::hold_open`, a new override in its auto-hide), the truck starts once the dock shows, and the hold ends
   with the drive (or after 3 s if the dock never shows). 사용법 = Seelen's own dialog widget, Korean text. Code:
   `native_snow/windows/plow.rs`, `show_help` in `native_snow/windows.rs`.

## Code

- `src/background/widgets/native_snow/mod.rs`: settings sync, amount parameters, settings writes.
- `native_snow/pile.rs`: pure pile model (growth, taper, resize, fall-off chunks), unit-tested.
- `native_snow/windows.rs`: thread, overlay, tray + menu, hooks, flakes, piles, chunks.
- `native_weg::shown_dock_rect()`: the dock capsule while it is shown, for the dock pile.
