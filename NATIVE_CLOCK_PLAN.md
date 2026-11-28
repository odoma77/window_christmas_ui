# Native clock and weather widget (local fork)

A glass card on the desktop, next to the app folder: the time and date on top, the weather in two rows below. Same
window technique as the app folder tile (`DesktopWindowTarget`, glass from `widgets/native_glass`, bottom of the
z-order, never activated).

## Decisions

- Size 456 x 320 DIP: twice the app folder tile's height; the width fits 8 forecast cells. Corner 35 DIP like the tile.
  Default place (258, 40) DIP, right of the app folder.
- Top: "오후 10:47" (12-hour, Korean) and "11월 27일 금요일"; the weather now on the right (emoji, temperature,
  description).
- Row 1: today in 3-hour steps, 8 cells (0, 3, ..., 21 h). Past slots dimmed, the current one highlighted and labelled
  "지금".
- Row 2: today and the next 6 days, "max°/min°".
- Location: Windows location service (`Windows.Devices.Geolocation`), so it needs "Let desktop apps access your
  location" on. Only the position rounded to 2 decimals (about 1 km) is sent.
- Weather: Open-Meteo (no key), every 30 minutes, 5 minutes after a failure. The last forecast is kept in
  `~/.desktop-box/weather.json` and shown offline; a forecast of another day is not shown as today's (its future days
  still are) and asks for an update at once.
- Drawn again every minute, on the minute; the text cache is cleared each time so it doesn't grow. Dragging moves the
  card; the drop is snapped to the desktop icon grid and saved in `~/.desktop-box/clock.json`.
- Settings (root `clockWidget`): `enabled` (off by default), `glassMode`, `weather`. In the settings app under the dock
  page, next to the app folder group.

## Code

- `src/background/widgets/native_clock/mod.rs`: settings sync, geometry, position, time/date text.
- `native_clock/weather.rs`: worker thread, Open-Meteo request and parsing, WMO code to emoji.
- `native_clock/windows.rs`: window, glass, minute timer, drag, drawing, `location()`.
- `native_glass/windows_icons.rs`: `IconCache::clear_texts`.
