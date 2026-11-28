# AI_SETUP.md: install this fork on the user's PC

Instructions for an AI coding agent (Claude Code, Codex, or similar) that a user asked to install, update or remove
**window_christmas_ui**, an unofficial fork of Seelen UI with a native glass dock, an app folder, a clock and weather
card, and Christmas snow. The feature list and caveats are at the top of [README.md](README.md).

This file is about installing. [AGENTS.md](AGENTS.md) is about changing the code. Its rule "do not use
`cargo build --release`" is for development iterations and does not apply here: installing needs a release build.

## Ground rules

- Talk to the user in their language. Before each step, say in one or two plain sentences what it does and how long it
  takes.
- **Ask before** you install software, change Seelen UI settings, run anything that needs administrator rights, or
  delete anything. The UAC prompt is the user's to approve; never try to get around it.
- Run commands in **Windows PowerShell or PowerShell 7 on Windows**, not in WSL: the app is a Windows program and must
  be built by the Windows toolchain.
- Builds take 20 to 60 minutes the first time. Run them so the user can see progress (a terminal they can watch, or a
  background job you check), and report progress when asked.
- After installing a tool, reload `PATH` in the current shell before using it:
  `$env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')`
- Do not commit, push or open pull requests unless the user asks.
- If a step fails, stop and show the user the error and what you think it means. Do not try random fixes. The
  troubleshooting table at the end covers the known failures.

## 1. Check the PC (read only)

Run these checks and tell the user the results in a short list.

| Check                        | How                                                                                                                                     | Needed                                                         |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| Windows 11, 64-bit Intel/AMD | `[Environment]::OSVersion.Version` (build 22000 or higher), `$env:PROCESSOR_ARCHITECTURE` = `AMD64`                                     | Yes. ARM64 PCs are not tested; say so and ask before going on. |
| Free disk space              | `Get-PSDrive` for the drive that will hold the code                                                                                     | 30 GB or more (the build folder grows to 15 GB or more).       |
| Official Seelen UI installed | `Get-AppxPackage *Seelen*`, `winget list --name Seelen`                                                                                 | See step 2.                                                    |
| Logon task                   | `schtasks /Query /TN "\Seelen\Seelen UI Service" /XML`: the `<Command>` path                                                            | Tells which Seelen starts at logon.                            |
| Existing settings            | `Test-Path "$env:APPDATA\com.seelen.seelen-ui"`                                                                                         | If present, back it up in step 2.                              |
| Tools                        | `git --version`, `node --version` (24 or newer), `deno --version` (2.x), `rustup --version`, Visual Studio C++ build tools (see step 3) | Missing ones are installed in step 3.                          |

## 2. Protect what is already there

- If `%APPDATA%\com.seelen.seelen-ui` exists, copy it to `%USERPROFILE%\seelen-backup-<yyyyMMdd-HHmm>` and tell the user
  where the copy is.
- If the official Seelen UI is installed, explain the following to the user:
  - This fork uses the same app identity, the same settings folder and the same logon task.
  - The two cannot run side by side. Whichever one starts last takes over the logon task.
  - The user should quit the official app now and not start it again while using this fork.
  - Uninstalling the official app is optional. Its settings folder is shared, which is why the backup above matters.

  Ask whether they want to go on.

## 3. Install the build tools (ask first)

Show the user which tools are missing and the commands below, then install them only after they agree. `winget` may show
its own prompts; some installers show a UAC prompt.

| Tool                                         | Check                                                                                                                                                                                         | Install                                                                                                                                                          |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Git                                          | `git --version`                                                                                                                                                                               | `winget install --id Git.Git -e`                                                                                                                                 |
| Node.js 24+                                  | `node --version`                                                                                                                                                                              | `winget install --id OpenJS.NodeJS.LTS -e`                                                                                                                       |
| Deno 2.x                                     | `deno --version`                                                                                                                                                                              | `winget install --id DenoLand.Deno -e`                                                                                                                           |
| Rust (rustup)                                | `rustup --version`                                                                                                                                                                            | `winget install --id Rustlang.Rustup -e`                                                                                                                         |
| Visual Studio 2022 Build Tools, C++ workload | `& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath` prints a path | `winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"` |

- The Rust version is pinned in `rust-toolchain.toml` (`nightly-2026-05-22`). rustup downloads it by itself the first
  time `cargo` runs inside the repository.
- The Visual Studio Build Tools download is large (several GB) and takes a while.
- WebView2 is part of Windows 11; nothing to install.

## 4. Get the code

If the agent is not already running inside a clone of this repository:

```powershell
git clone https://github.com/odoma77/window_christmas_ui.git
cd window_christmas_ui
```

Then install the JavaScript packages. This also builds the shared core library with Deno and Rust (the `preinstall`
script), so steps 3's tools must be installed first.

```powershell
npm install
```

## 5. Build and install

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\local-fork-build.ps1 -Mode Final
```

The script does the following:

1. Builds the app (`npx tauri build --no-bundle`) and the tray hook DLL (`cargo build --release -p sluhk`). This takes
   20 to 60 minutes the first time.
2. Quits a running copy of the fork.
3. Copies the program into `%LOCALAPPDATA%\Programs\SeelenUI-fork`.
4. Registers the logon task `\Seelen\Seelen UI Service` to that folder when it is missing or points elsewhere. This runs
   `slu-service.exe install` and shows **one UAC prompt**. Tell the user before it appears and ask them to approve it.
   The same step adds the install folder to the user's `PATH`, so `slu` works in new terminals.
5. Starts the app.

It ends with `installed (Final build) and started`.

## 6. Check that it runs

- `Get-Process seelen-ui | Select-Object Path` shows the path under `Programs\SeelenUI-fork`.
- `Get-Content "$env:LOCALAPPDATA\Programs\SeelenUI-fork\build-mode.txt"` starts with `Final`.
- The log `%LOCALAPPDATA%\com.seelen.seelen-ui\logs\Seelen UI.log` has no new `ERROR` lines about the app failing to
  start. The `Native ... started` lines appear only for features that are turned on.

## 7. Turn the features on (ask which)

Every feature is off by default. Ask the user which ones they want. Then use one of the two ways below.

**In the settings app** (preferred, the user can see it). Open it with
`& "$env:LOCALAPPDATA\Programs\SeelenUI-fork\slu.exe" settings`, then go to the **Dock/Taskbar** page ("도크/작업
표시줄" in Korean):

- **Dock Renderer** → "Native (glass)", and **Glass Material (native dock)** → "Acrylic" or "Clear glass";
- **App Folder (native)** → "Show on the desktop";
- **Clock & Weather (native)** → "Show on the desktop" (and "Show the weather");
- **Snow (native)** → "Let it snow", plus the amount.

These labels are only written in English so far, so they may show in English even when the app uses another language.

**In `settings.json`** (when the user prefers you do it). The file is `%APPDATA%\com.seelen.seelen-ui\settings.json` and
appears after the first start.

1. Quit the app: `& "$env:LOCALAPPDATA\Programs\SeelenUI-fork\slu.exe" quit`.
2. Set only these keys, keeping the rest of the file as it is:

   | Feature           | Key                                             | Value                                              |
   | ----------------- | ----------------------------------------------- | -------------------------------------------------- |
   | Native glass dock | `byWidget."@seelen/weg".renderer`               | `"Native"` (default `"Webview"`)                   |
   | Dock glass        | `byWidget."@seelen/weg".glassMode`              | `"Acrylic"` or `"Clear"`                           |
   | App folder        | `appFolder.enabled`                             | `true`                                             |
   | Clock + weather   | `clockWidget.enabled`, `clockWidget.weather`    | `true`, `true`                                     |
   | Snow              | `snow.enabled`, `snow.amount`, `snow.onWindows` | `true`, `"Light"` / `"Normal"` / `"Heavy"`, `true` |

3. Start it again: `schtasks /Run /TN "\Seelen\Seelen UI Service"`.

Tell the user what each feature does before they choose:

- **App folder.** While it runs, it moves desktop shortcuts into a desktop `Apps` folder, gives desktop folders a white
  icon (restored on exit) and keeps the desktop icon layout.
- **Weather.** It needs Windows location to be on, under Settings > Privacy & security > Location > "Let desktop apps
  access your location". The location is rounded to about 1 km and sent to Open-Meteo.

## 8. Hand over

Tell the user, in short:

- where the settings backup from step 2 is;
- that every feature can be turned on or off later on the settings app's Dock/Taskbar page (`slu settings`);
- how to use what they turned on:
  - **App folder:** drag desktop icons onto the tile to add them. Click the tile to open it and swipe for more pages.
    Right-click an app for Open / Open file location / Move to desktop. Drag the tile to move it.
  - **Snow:** the snowflake icon in the tray has the menu: pause, amount, piles on windows, make a snowman, call the
    snowplow, clear snow, clear snowmen, help, quit. Hovering thick snow shows a mitten: press to scoop a snowball, drag
    it along snow to roll it bigger, release to throw it. Dropping a ball on another ball makes a snowman.
  - **Clock and weather:** the weather needs Windows location (step 7).

## Update to a newer version

```powershell
git pull
npm install
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\local-fork-build.ps1 -Mode Final
```

`-SkipBuild` installs the last build again without building. Use it when the official Seelen UI took the logon task
back.

## Uninstall (ask first, explain each part)

1. Quit the app: `& "$env:LOCALAPPDATA\Programs\SeelenUI-fork\slu.exe" quit`.
2. Remove the logon task and the `PATH` entry. This shows one UAC prompt:
   `Start-Process "$env:LOCALAPPDATA\Programs\SeelenUI-fork\slu-service.exe" -ArgumentList uninstall -Verb RunAs -Wait`
3. Delete the folder `%LOCALAPPDATA%\Programs\SeelenUI-fork`.
4. Settings, only if the user wants: restore the backup from step 2 into `%APPDATA%\com.seelen.seelen-ui`, or delete
   that folder. The official Seelen UI uses the same folder, so ask.
5. App folder: the shortcuts it gathered stay in the desktop `Apps` folder, which is visible again once the app is gone.
   Leave them; the user can move them back.
6. The code folder and the build tools can stay or be removed, as the user prefers.

## Troubleshooting

| Symptom                                                                 | Likely cause                                       | Fix                                                                                                               |
| ----------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `npm install` fails in `preinstall` / `build:lib` with "deno" not found | Deno missing or `PATH` not reloaded                | Install Deno, reload `PATH` (see ground rules), run `npm install` again.                                          |
| `link.exe not found` or `MSVC` errors                                   | Visual Studio C++ build tools missing              | Install the Build Tools with the C++ workload (step 3).                                                           |
| Long pause at the first `cargo` call                                    | rustup is downloading the pinned nightly toolchain | Wait.                                                                                                             |
| "running scripts is disabled on this system"                            | PowerShell execution policy                        | Use the `powershell -NoProfile -ExecutionPolicy Bypass -File ...` form shown above.                               |
| `slu-service.exe install failed`                                        | The UAC prompt was declined                        | Run step 5 again and approve the prompt.                                                                          |
| `sluhk.dll is in use and was not replaced`                              | Other apps still had the old hook loaded           | Harmless. It is replaced on the next install after a reboot.                                                      |
| The official Seelen UI starts at logon instead of the fork              | The official app ran and took the logon task       | Quit it, then run the build script with `-SkipBuild`.                                                             |
| Weather stays empty                                                     | Windows location is off for desktop apps           | Turn it on (step 7), wait a few minutes.                                                                          |
| App closes or does not appear                                           | See the logs                                       | `%LOCALAPPDATA%\com.seelen.seelen-ui\logs\Seelen UI.log` and `SLU Service.log`. Show the last errors to the user. |
