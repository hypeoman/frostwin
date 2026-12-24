# FrostWin

A lightweight, native Windows desktop overlay written in Rust that brings falling snow, accumulating snowdrifts, and procedural frost crystals to your windows — without stealing focus or blocking mouse clicks.

## Features

- **Falling Snow** — Smooth, wind-affected snowfall rendered across your entire virtual screen (multi-monitor aware, Per-Monitor V2 DPI).
- **Window Snowdrifts** — Snowflakes settle along the top edges of visible windows with Z-order occlusion awareness. Dragging a window shakes the accumulated snow off.
- **Procedural Frost** — Delicate ice crystals gradually grow along window corners.
- **Click-Through & Non-Intrusive** — Uses `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` so it never intercepts clicks or steals keyboard focus.
- **Tiny Footprint** — Zero runtime dependencies beyond standard Windows APIs (`windows-sys`), compiled with LTO and symbol stripping.

## Preview

![FrostWin preview](assets/preview.gif)

## Controls

Right-click the snowflake icon in the Windows system tray to access the menu:

| Menu Item | Action |
| --- | --- |
| **Snow** | Toggle falling snow and snowdrifts |
| **Frost** | Toggle procedural frost crystals on window corners |
| **Shake** | Clear all current snowdrifts immediately |
| **Auto-update** | Check for updates shortly after startup and then hourly. Install new releases automatically |
| **Check and update** | Check now and install a newer release in one click, even with Auto-update off |
| **Exit** | Close FrostWin |

Your **Snow**, **Frost**, and **Auto-update** choices are automatically saved to `%APPDATA%\FrostWin\settings.ini` and restored on restart.

## If the overlay stops responding

FrostWin renders each active monitor separately. When Windows stops returning fresh window positions for 500 ms, the overlay disappears until tracking recovers. Rendering also pauses during session lock, sleep and display changes.

If FrostWin's own message loop stalls for about four seconds, FrostWin exits to release its windows. Restart it from the Start menu or run `frostwin.exe` again. Check the modification time of `%LOCALAPPDATA%\FrostWin\last-stall.log` to see whether it matches the incident. This file records the last processing stage after a three-second stall, even if the app subsequently recovered.

## Installation

Download the latest release from the [Releases](https://github.com/hypeoman/frostwin/releases) page:

- **Installer (`frostwin-<version>-x64-setup.exe`)** — Standard Windows installer with optional desktop shortcut and launch-on-startup toggle.
- **Portable (`frostwin-<version>-x64-portable.zip`)** — Extract anywhere and run `frostwin.exe`. No installation required.

SHA-256 checksums are included in `SHA256SUMS.txt` with every release.

## Updates

FrostWin keeps running while it downloads the release and checks the package against `SHA256SUMS.txt`. It then briefly exits, updates and returns to the tray. Both update modes use the Windows copies of `curl.exe` and Windows PowerShell.

- **Installed copies** use the silent installer in the original folder. Shortcuts and startup preferences are left alone. Windows may request administrator approval for an all-users installation.
- **Portable copies** replace only the running executable. The folder must be writable. If the replacement fails to launch, FrostWin restores the previous executable.

If a check or download fails, use **Update failed — retry** in the tray menu. Turning off **Auto-update** before installation cancels a pending automatic update.

## Building from Source

### Prerequisites

- Windows 10 / 11 (x64)
- [Rust](https://rustup.rs/) (stable toolchain)

### Build & Run

```powershell
cargo build --release
.\target\release\frostwin.exe
```

## Releases (CI/CD)

This repository includes a GitHub Actions workflow (`.github/workflows/release.yml`) that automatically builds both the portable `.zip` archive and the Inno Setup installer whenever a version tag (`v*`) is pushed:

```powershell
git tag v0.1.0
git push origin v0.1.0
```

You can also trigger a build manually from the **Actions** tab using `workflow_dispatch`.

## License

FrostWin is licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0)**. See the [LICENSE](LICENSE) file for the full text.
