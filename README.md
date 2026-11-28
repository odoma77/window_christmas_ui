# window_christmas_ui

**An unofficial fork of [Seelen UI](https://github.com/eythaann/Seelen-UI)** (AGPL-3.0). It is not affiliated with or
supported by the Seelen UI project. The original README follows below the line.

Seelen UI의 **비공식 포크**입니다(AGPL-3.0). Seelen UI 프로젝트와 관계가 없고, 원본 프로젝트의 지원도 받지 않습니다.
원본 README는 아래 구분선 다음에 그대로 있습니다.

## AI로 쉽게 설치하기 / Install with an AI agent

설치 파일은 없고 내 PC에서 빌드해야 합니다. Claude Code나 Codex 같은 AI 코딩 도구에게 맡기면 문장 하나로 끝납니다.

1. Windows 11 PC에서 PowerShell을 열고(WSL 아님) 빈 폴더로 이동한 뒤, `claude`(Claude Code) 또는 `codex`(Codex)를
   실행합니다.
2. 아래 문장을 붙여 넣습니다.

```text
https://github.com/odoma77/window_christmas_ui 저장소를 이 폴더에 받은 다음, 그 안의 AI_SETUP.md를 읽고 순서대로 따라서 내 PC에 설치해 줘. 단계마다 무엇을 하는지 먼저 쉽게 설명하고, 프로그램 설치, 관리자 권한이 필요한 작업, 설정 변경, 삭제는 꼭 내 허락을 받고 진행해.
```

3. AI가 묻는 것에 답합니다. 관리자 권한 창(`slu-service.exe`)이 뜨면 "예"를 누릅니다. 처음 설치는 1~2시간 걸리고, 여유
   디스크 30 GB가 필요합니다.

AI가 따라 하는 작업 지침서는 **[AI_SETUP.md](AI_SETUP.md)**입니다.

There is no installer; the fork is built on your PC. Open Claude Code or Codex in PowerShell (not WSL) in an empty
folder and ask it to clone this repository and follow [AI_SETUP.md](AI_SETUP.md), asking you before installing software,
using administrator rights, changing settings or deleting anything.

## 추가한 기능 / What this fork adds

모든 기능은 **기본으로 꺼져 있습니다.** 설정 앱의 도크/작업 표시줄(Dock/Taskbar) 페이지에서 켜세요. 모든 기능은 Windows
컴포지션 API를 직접 쓰는 네이티브 창으로 그립니다(웹뷰를 쓰지 않음). All features are **off by default** and are turned
on from the settings app's Dock/Taskbar page. They are native Windows.UI.Composition windows, not webviews.

| 기능 / Feature                        | 설명 / Description                                                                                                                                                                       | 설계 문서 / Notes                              |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| 유리 독 / Native glass dock           | 하단 독을 네이티브로 그립니다. 아크릴 유리 또는 굴절이 있는 맑은 유리 중에서 고릅니다. 설정 이름: `renderer: Native`. / Bottom dock drawn natively, acrylic or clear (refracting) glass. | [NATIVE_DOCK_PLAN.md](NATIVE_DOCK_PLAN.md)     |
| 앱 폴더 / App folder                  | 바탕화면에 iOS처럼 생긴 앱 폴더 타일을 둡니다. 페이지 넘김, 사용 빈도순 정렬을 지원합니다. / iOS-style app folder tile on the desktop, paging, usage ordering.                           | [NATIVE_FOLDER_PLAN.md](NATIVE_FOLDER_PLAN.md) |
| 시계·날씨 카드 / Clock + weather card | 시간, 3시간 단위 예보, 7일 예보를 보여 주는 유리 카드입니다. 날씨는 Open-Meteo에서 받아옵니다. / Glass card with time, 3-hour and 7-day forecast (Open-Meteo).                           | [NATIVE_CLOCK_PLAN.md](NATIVE_CLOCK_PLAN.md)   |
| 크리스마스 눈 / Christmas snow        | 아래 설명 참고. / See below.                                                                                                                                                             | [NATIVE_SNOW_PLAN.md](NATIVE_SNOW_PLAN.md)     |

**크리스마스 눈:**

- 화면에 눈이 내리고, 창 윗면과 독 위에 쌓입니다.
- 창을 옮기면 쌓인 눈이 흩날리고, 창을 닫거나 최소화하면 눈이 떨어집니다.
- 쌓인 눈을 떠서 눈덩이를 만들고 굴리거나 던질 수 있습니다. 눈덩이 두 개를 쌓으면 눈사람이 됩니다(5종).
- 트레이 메뉴에서 제설차를 부르면 독 위의 눈을 치웁니다.

**Christmas snow:**

- Snow falls over the screen and piles up on window tops and the dock.
- Moving a window shakes the snow off; closing or minimizing it makes the snow fall.
- Scoop a pile into a snowball, then roll it or throw it. Stack two snowballs to make a snowman (five looks).
- Call the snowplow from the tray menu to clear the dock.

## 알아 둘 점 / Caveats

- **원본 Seelen UI와 같이 쓰지 마세요.** 앱 식별자(`com.seelen.seelen-ui`), 설정 폴더(`%APPDATA%\com.seelen.seelen-ui`),
  시작 작업(`\Seelen\Seelen UI Service`)이 원본과 같습니다. 원본 앱을 실행하면 시작 작업을 원본 쪽으로 다시 가져갑니다.
  Do not run it next to the official Seelen UI: same app identifier, settings folder and logon task.
- 자동 업데이트는 꺼져 있고, 빌드는 서명되지 않습니다. No auto-update; builds are unsigned.
- 트레이 메뉴, 사용법, 시계, 날씨 글자가 **한국어로만** 나옵니다. The tray menus, help text and clock/weather labels are
  **Korean only** for now.
- 모니터 1개(2560×1600)를 쓰는 Windows 11 PC 한 대에서만 시험했습니다. 눈은 주 모니터에만 내립니다. Tested on one
  Windows 11 PC with a single 2560×1600 monitor; snow covers the primary monitor only.
- 앱 폴더를 켜 두면 다음 동작이 함께 일어납니다.
  - 바로가기를 바탕화면의 `Apps` 폴더로 옮깁니다.
  - 바탕화면 폴더 아이콘을 흰색으로 바꿉니다. 앱이 꺼지면 원래 아이콘으로 돌아갑니다.
  - 바탕화면 아이콘 배치를 기억합니다.

  While the app folder is on, it moves shortcuts into a desktop `Apps` folder, gives desktop folders a white icon
  (restored on exit) and keeps the desktop icon layout.
- 시계·날씨 카드는 Windows 위치 서비스를 씁니다. 좌표를 소수점 둘째 자리(약 1 km)로 반올림해서 Open-Meteo로 보냅니다.
  The weather card uses Windows location, rounded to 2 decimals (about 1 km), and sends it to Open-Meteo.

## 빌드와 설치 / Build and install

필요한 것: Windows 11(x64), Git, Node.js 24+, [Deno](https://deno.com) 2.x, Rust(rustup, 버전은 `rust-toolchain.toml`에
고정), Visual Studio 2022 Build Tools(C++), 여유 디스크 30 GB. 자세한 설치 명령은 [AI_SETUP.md](AI_SETUP.md)에 있습니다.
Needs Windows 11 (x64), Git, Node.js 24+, Deno 2.x, Rust via rustup (pinned in `rust-toolchain.toml`), Visual Studio
2022 Build Tools (C++) and 30 GB of free disk; commands in [AI_SETUP.md](AI_SETUP.md).

```powershell
npm install
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\local-fork-build.ps1 -Mode Final
```

스크립트가 하는 일은 다음과 같습니다.

- 앱과 트레이 훅 DLL을 빌드합니다.
- `%LOCALAPPDATA%\Programs\SeelenUI-fork`에 설치합니다.
- 로그온 시작 작업이 없거나 다른 Seelen을 가리키면 이 설치로 등록합니다. 이때 관리자 권한 창이 한 번 뜹니다.
- 앱을 시작합니다.

The script builds the app and the tray hook DLL, installs into `%LOCALAPPDATA%\Programs\SeelenUI-fork`, points the logon
task at it (one UAC prompt the first time) and starts it.

- 업데이트 / Update: `git pull`, `npm install`, then the same command.
- `-SkipBuild`: 마지막 빌드를 다시 설치합니다. Reinstall the last build.
- `-Mode Test`: 최적화를 줄인 빠른 빌드입니다. 수정한 것을 시험해 볼 때 씁니다. A faster, less optimized build for
  trying changes.
- 삭제 / Uninstall: [AI_SETUP.md](AI_SETUP.md#uninstall-ask-first-explain-each-part).

---
<h1 align="center">
<img src="src/static/icons/app/icon.svg" width="44" align="top" alt="Seelen UI Logo" />
Seelen UI
</h1>

<h2 align="center">
Fully Customizable Desktop Environment for Windows
<br/>
Available in 70+ Languages
</h2>

<div align="center">

[![Contributors](https://img.shields.io/github/contributors/eythaann/seelen-ui.svg)](https://github.com/eythaann/seelen-ui/graphs/contributors)
[![Last Commit](https://img.shields.io/github/last-commit/eythaann/seelen-ui.svg)](https://github.com/eythaann/seelen-ui/commits/main)
[![Version](https://img.shields.io/github/v/release/eythaann/seelen-ui.svg)](https://github.com/eythaann/seelen-ui/releases)
[![Downloads](https://img.shields.io/github/downloads/eythaann/seelen-ui/total.svg)](https://github.com/eythaann/seelen-ui/releases)

</div>

<img src="./documentation/images/preview.png" width="100%" alt="Screenshot of Seelen UI desktop showing a customized desktop environment">

<table align="center">
<tr>
<td align="center" width="33%">
<a
href="https://apps.microsoft.com/detail/Seelen%20UI/9p67c2d4t9fb?mode=full"
target="_blank"
rel="noopener noreferrer"
aria-label="Download Seelen UI from Microsoft Store">
<img src="https://get.microsoft.com/images/en-us%20dark.svg" width="100%" alt="Download Seelen UI from Microsoft Store">
</a>
</td>
<td align="center" width="33%">
<a
href="https://discord.seelen.io"
target="_blank"
rel="noopener noreferrer"
aria-label="Join the Seelen UI Discord community">
<img src="./documentation/images/discord-alt.png" width="100%" alt="Join the Seelen UI Discord community">
</a>
</td>
<td align="center" width="33%">
<a
href='https://www.digitalocean.com/?refcode=955c7335abf5&utm_campaign=Referral_Invite&utm_medium=Referral_Program&utm_source=badge'
target='_blank'
rel="noopener noreferrer"
aria-label="DigitalOcean Referral Badge"
>
<img src='https://web-platforms.sfo2.cdn.digitaloceanspaces.com/WWW/Badge%201.svg' width="100%" alt='DigitalOcean Referral Badge' />
</a>
</td>
</tr>
</table>
---

## What is Seelen UI?

[Seelen UI](https://seelen.io/apps/seelen-ui) is a full desktop environment replacement for Windows — not a theme pack,
not a skin, but a complete rethink of how your desktop looks and works. Every element you interact with daily — the
taskbar, the dock, the app launcher, the window manager, the notification flyouts, the virtual desktops — can be
replaced, restyled, and extended to exactly match your vision and workflow.

Whether you want a minimal, distraction-free setup or a feature-rich power-user environment, Seelen UI gives you the
primitives to build it. With a CSS/JSON-based theming engine, a plugin widget system, and deep Windows integration, the
only limit is your imagination.

---

## Feature Showcase

### Themes & Visual Identity

Make Windows look the way you always wanted. Seelen UI ships with a powerful theming engine that lets you craft or
install community themes covering every surface of the shell — colors, fonts, borders, animations, and more.

![Seelen UI Custom Theme](./documentation/images/theme_preview.png)

<br/>

### Dynamic Accent Color

Set your accent color once and forget it. Seelen UI analyzes your wallpaper in real time and automatically derives a
harmonious accent color, keeping every shell element visually in sync with your background — no manual tweaking needed.

<table>
  <tr>
    <td><img src="./documentation/images/dynamic_accent_1.png" alt="Dynamic accent example 1"/></td>
    <td><img src="./documentation/images/dynamic_accent_2.png" alt="Dynamic accent example 2"/></td>
  </tr>
  <tr>
    <td><img src="./documentation/images/dynamic_accent_3.png" alt="Dynamic accent example 3"/></td>
    <td><img src="./documentation/images/dynamic_accent_4.png" alt="Dynamic accent example 4"/></td>
  </tr>
</table>

<br/>

### Tiling Window Manager

Stop dragging windows. Seelen UI's tiling window manager automatically arranges your open applications into efficient,
gap-controlled layouts. Resize, swap, and navigate entirely from the keyboard — your hands never leave the keys.

![Seelen UI Tiling Window Manager](./documentation/images/twm_preview.png)

<br/>

### Desktop Widgets

Bring information to your desktop without opening apps. Place clocks, system monitors, media controls, weather panels,
and any custom widget directly on your wallpaper layer — fully theme-aware and always within sight.

![Seelen UI Desktop Widgets](./documentation/images/desktop_widgets.png)

<br/>

### App Launcher

Launch anything instantly with a keyboard-driven launcher inspired by [Rofi](https://github.com/davatorium/rofi). Apps,
files, shell commands, custom scripts — surfaced with fuzzy search in milliseconds.

![Seelen UI App Launcher](./documentation/images/app_launcher_preview.png)

<br/>

### Media Controls

Control your music without switching windows. The integrated media module works with virtually every player and lets you
play, pause, skip, and scrub from any context, always accessible in the toolbar or as a dedicated widget.

![Seelen UI Media Module](./documentation/images/media_module_preview.png)

<br/>

### Settings

One unified place to configure everything. Themes, layouts, keybindings, widget positions, workspace rules, per-app
overrides — all accessible through a clean, searchable settings interface with live preview.

![Seelen UI Settings](./documentation/images/settings_preview.png)

---

## Complete Feature List

### Shell & Desktop

| Feature                    | Description                                                                                       |
| -------------------------- | ------------------------------------------------------------------------------------------------- |
| **Custom Toolbar**         | A fully themeable, widget-powered taskbar that replaces the Windows taskbar                       |
| **Custom Dock**            | macOS-style application dock with launch, focus, and badge support                                |
| **Desktop Widgets**        | Interactive widgets rendered directly on the desktop layer                                        |
| **Custom Flyouts**         | Replace Windows' built-in volume, brightness, and system flyouts with themed, customizable panels |
| **Start Menu Replacement** | Quick-access launcher replacing the native Start menu                                             |

### Window Management

| Feature                   | Description                                                     |
| ------------------------- | --------------------------------------------------------------- |
| **Tiling Window Manager** | Automatic tiling layouts: BSP, columns, stacks, and more        |
| **Custom Alt + Tab**      | A fully skinnable task switcher with richer window previews     |
| **Per-App Rules**         | Define layout, workspace, and floating behavior per application |
| **Floating Mode**         | Opt any window out of tiling while keeping the rest managed     |
| **Gaps & Padding**        | Configurable inner and outer gaps for any layout                |

### Workspaces

| Feature                     | Description                                                                   |
| --------------------------- | ----------------------------------------------------------------------------- |
| **Custom Virtual Desktops** | Full virtual desktop implementation with smooth animated transitions          |
| **Workspaces Viewer**       | A visual overview panel showing all workspaces and their content at a glance  |
| **Wallpaper per Workspace** | Assign a unique wallpaper to each workspace — changes automatically on switch |
| **Workspace Rules**         | Pin apps or app groups to specific workspaces on launch                       |
| **Named Workspaces**        | Give each workspace a custom name and icon                                    |

### Theming & Appearance

| Feature                     | Description                                                         |
| --------------------------- | ------------------------------------------------------------------- |
| **CSS/JSON Theming Engine** | Style every shell element with scoped CSS and JSON configuration    |
| **Dynamic Accent Color**    | Auto-extract accent color from the current wallpaper                |
| **Community Themes**        | Install and share themes from the community                         |
| **Per-Widget Theming**      | Each widget can carry its own independent style                     |
| **Dark / Light Mode**       | Full support for Windows dark and light mode, themeable per-variant |

### Productivity

| Feature                   | Description                                                 |
| ------------------------- | ----------------------------------------------------------- |
| **Keyboard-First Design** | Every feature reachable without touching the mouse          |
| **App Launcher**          | Fuzzy-search launcher for apps, files, and commands         |
| **Media Module**          | Universal media controls compatible with all major players  |
| **Multi-Monitor Support** | Independent configuration and layouts per connected display |
| **i18n — 70+ Languages**  | Fully localized interface covering major world languages    |

### Developer & Power User

| Feature             | Description                                                                       |
| ------------------- | --------------------------------------------------------------------------------- |
| **Widget SDK**      | Build custom widgets with Svelte, TypeScript, and full IPC access to system state |
| **Portable Config** | All configuration lives in plain files — version-control and sync friendly        |

---

## Installation

> [!CAUTION]
> Seelen UI requires the WebView runtime to be installed. On Windows 11, it comes pre-installed with the system.
> However, on Windows 10, the WebView runtime is included with the `setup.exe` installer. Additionally, Microsoft Edge
> is necessary to function correctly. Some users may have modified their system and removed Edge, so please ensure both
> Edge and the WebView runtime are installed on your system.

> [!NOTE]
> On fresh installations of Windows, the app might show a white or dark screen. You only need to update your Windows
> through Windows Update and restart your PC.

All distribution channels ship **signed** packages — pick whichever fits your workflow best.

### Microsoft Store

Download from the [Microsoft Store](https://www.microsoft.com/store/productId/9P67C2D4T9FB?ocid=pdpshare) for automatic
updates managed by Windows. Updates go through Store review, so they may take 1–3 business days to appear after a
release.

### Winget

```pwsh
winget install --id Seelen.SeelenUI
```

Same signed `.msix` as the Store, installable from the terminal. Updates follow the same 1–3 business day review window
via the `winget-pkgs` project.

### GitHub Releases (.msix / .exe)

Download the latest installer directly from the [Releases](https://github.com/eythaann/seelen-ui/releases) page. Both
the `.msix` and `.exe` packages are signed. GitHub releases land immediately after a new version ships, ahead of Store
and Winget. The `.exe` installer also delivers in-app update notifications.

---

## Getting Started

Once installed, open Seelen UI and the settings interface will guide you through the initial setup. Enable the
components you want — toolbar, dock, tiling manager, widgets — and start customizing from there. The
[official documentation](https://seelen.io/apps/seelen-ui) and the [Discord community](https://discord.seelen.io) are
the best places to go deeper.

---

## Contributing

We welcome contributions!

- Read the [Contribution Guidelines](CONTRIBUTING) to get started with terms.

## License

See the [LICENSE](LICENSE) file for details.

## Contact

For inquiries and support, join us on [Discord](https://discord.seelen.io).

## Sponsors

We're grateful for the support of our sponsors who help make Seelen UI possible.

|                                                                                                         Sponsor                                                                                                          | Description                                                                                                  |
| :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------: | :----------------------------------------------------------------------------------------------------------- |
| [![DigitalOcean](https://web-platforms.sfo2.cdn.digitaloceanspaces.com/WWW/Badge%201.svg)](https://www.digitalocean.com/?refcode=955c7335abf5&utm_campaign=Referral_Invite&utm_medium=Referral_Program&utm_source=badge) | **DigitalOcean** provides cloud infrastructure services that power our development and testing environments. |
|                                                                [![SignPath](https://avatars.githubusercontent.com/u/34448643?s=60)](https://signpath.io/)                                                                | **SignPath** provides free code signing certificates, ensuring secure and trusted releases for our users.    |

---

```
                 .      .&     _,x&"``
                  & .   &'  ;.&&'
            &.  . &.&     .0&&&;&""`
       .    '&  &.&&&  .&&&&&'
     .&         ;&&& &&&&&'
    &&          &&&&&&&&     &&&
   0&    .     &&&&&&&&""
  &&   .0     &&&&&&&
 0&& .&'     &&&&&&
:&&&&&    . &&&&& 
0&&&&    & &&&&&
&&&&'   &&&&&&&               .&&&x&
&&&&   :&&&&&0.&'        , .&&&&&&&&&&;.
&&&&.  &&&&&&&&        .&&&&&&&&&&'               .
0&&&&  &&&&&&&       ,&&&&&&&&&&&&                &
:&&&&; &&&&&0       ,;&&&&&&&&&&&             ;  .0
 0&&&&&&&&&&0     ,;&&&&&&&&&&&&&             &  &;
  0&&&&&&&&&&0   :',;".&&&&&&".&             && &0
   0&&&&&&&&&0  ',;',&&&&&" ,&'             &&&&0
    0&&&&&&&&&0 ,x&&&&" .&&&              &&&&0
      0&&&&&& .&&&&"'''"&&"&&            &&&&&0
       0&& .&&;``       `&: :&         &&&&&&0
          &"' &&&&&&&&   &"& &"&   &&&&&&&&0
            0&&&&&&&&&&&&&&&&&&&&&&&&&0
               0&&&&&&&&&&&&&&&&&&&0         Seelen
                    0&&&&&&&&&0
```

📌 **Official Website**: [https://seelen.io](https://seelen.io)

Seelen Inc © 2026 - All rights reserved
