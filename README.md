# Smooth Flux

A Windows 11 shell with animated glass sliders, a pop-up volume mixer and live usage rings. Flux keeps Smooth’s floating taskbar and frosted Quick Settings controls.

![Smooth taskbar over three wallpapers](docs/images/banner.webp)

## Install Smooth Flux 0.8.2

Windows 11 x64. The executable is unsigned.

1. Disable **Start with Windows** in the old app and quit it. Run one taskbar replacement at a time.
2. Open [smooth-flux-setup.exe](https://github.com/aaditya338/smooth-flux/releases/download/flux-0.8.2/smooth-flux-setup.exe). Click **Install**.
3. Enable **Start with Windows** in Flux settings for fast sign-in. Flux registers a task for your Windows account and keeps the standard startup entry as a fallback. Turning this setting off removes both. If Task Scheduler is unavailable, Windows controls startup timing.

Flux installs to `%LOCALAPPDATA%\Programs\Smooth Flux` and stores data in `%LOCALAPPDATA%\Smooth Flux`. To reuse your layout, copy `config.toml` from `%LOCALAPPDATA%\Smooth` before first launch.

## Flux layout

Fresh installations use the full Flux layout. On an existing setup, choose **Settings > Appearance > Flux layout > Apply** to replace the bar arrangement, size, colours and motion while keeping pins, accounts and search providers.

The music pill shows progress in the album colour when the player supplies a duration. To change only this effect, open **Settings > Islands** and look for **How far the song is**.

## Device batteries in 0.8.0

Open **Settings > Device batteries** to place the pill, hide or rename devices, move them up the list, or set an alert threshold. An empty display name restores the device name. Alerts are off by default. The lightning icon indicates charging. Unavailable devices are hidden by default.

Flux uses the [BatteryHub Rust library](https://github.com/ferloom/Wireless-Device-Battery-Monitor/tree/0b52cbf77a3dcf62255b8d557134c2c61e344070) by ferloom and contributors (GPL-3.0-or-later) in the existing app, with native readers for the G502 X PLUS, ROG Azoth and BlackShark V2 Pro as fallbacks. Building this version requires Rust 1.99 or newer. Device support and update frequency depend on the hardware. The panel requests readings every five seconds, normal polling defaults to 30 seconds, and idle polling slows to two minutes. Without a receiver the monitor waits for a hardware event, resume or panel open.

## Glass and device settings

In **Settings > Appearance**, turn **Liquid glass controls** on or off to change switches and sliders. Drag **Tint** and release to apply the background tint.

In **Settings > Bar**, use **Device batteries** to hide or position the battery pill. It appears when a supported device reports a level. Its gear opens Device batteries in version 0.8.0.

## What’s new in 0.6.0

Based on Smooth 0.6.0 with 16 languages and an optional Show Desktop button. Sliders follow the theme accent, and the taskbar refreshes its background after a window minimizes.

- **Liquid Glass sliders** expand under your pointer as you drag brightness or volume. Only the slider rows repaint during a drag.
- **Volume mixer** opens from the arrow beside the volume slider. Adjust individual apps there and use Sound to select an output device.
- **Power menu** expands from the power button and folds back into it when dismissed.
- **Dual usage rings** show weekly allowance on the outside and session allowance on the inside when one supported account is pinned in Rings mode. The inner ring turns yellow at 50% remaining and red below 20%.
- **Softer shadows** keep the original frosted surfaces with 60% less shadow opacity. Start stays shadow-free.

## Build and run

Use Windows 11 x64 with Git, [Rust](https://rustup.rs/) and the Visual Studio C++ build tools. Run these commands in PowerShell.

```powershell
git clone https://github.com/aaditya338/smooth-flux.git
cd smooth-flux
cargo build --release --locked -p smooth-shell --bin smooth-flux
cargo build --release --locked -p smooth-shell --features setup --bin smooth-flux-setup
```

Quit any running copy of Smooth, then launch Flux.

```powershell
.\target\release\smooth-flux.exe
```

## Updates

Starting with 0.6.0, Flux checks [this repository’s latest release](https://github.com/aaditya338/smooth-flux/releases/latest) at startup and every six hours by default. Manage checks in **Settings → About**. Choose **Update now** to install a newer release. Flux verifies the download size, SHA-256 digest and executable version before replacing your copy.

For maintainers, publish a stable release tagged `flux-X.Y.Z` with a `smooth-flux.exe` asset reporting that same version. Include smooth-flux-setup.exe for new installations. Build the shell and setup in the order above. Mark it as the latest release.

## Credits and license

Smooth Flux is an unofficial modification of [Smooth v0.6.0 by fursonek](https://github.com/fursonek/smooth/tree/f8599a83c7216d11eca02cb884f4af203839281f), modified December 27, 2026. The banner and [original documentation](UPSTREAM.md) come from Smooth. Downloads in that guide are for the upstream version.


Distributed under [GPL v3](LICENSE). Slider animation draws on [Liquid Glass by Bilal Abdullah Gürşen](https://github.com/bilalgursen/liquid-glass) under the [MIT license](LICENSE-liquid-glass.txt).
