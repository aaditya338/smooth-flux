# Smooth Flux

A Windows 11 shell with animated glass sliders, a pop-up volume mixer and live usage rings. Flux keeps Smooth’s floating taskbar and frosted Quick Settings controls.

![Smooth taskbar over three wallpapers](docs/images/banner.webp)

## What changes in Flux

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
cargo build --release --locked
```

Quit any running copy of Smooth, then launch Flux.

```powershell
.\target\release\smooth.exe
```

The executable still uses the name `smooth.exe` and shares settings with Smooth in `%LOCALAPPDATA%\Smooth`. Back up that folder before trying Flux if you want to preserve your current setup.

**Updates** still point to the original Smooth project. Installing an upstream update can replace Flux. You can turn off update checks in **Settings → About**.

## Credits and license

Smooth Flux is an unofficial modification of [Smooth v0.5.0 by fursonek](https://github.com/fursonek/smooth/tree/42bcc18a8b64c7e0c5b82c5d0191aff53a04daea), modified December 26, 2026. The banner and [original documentation](UPSTREAM.md) come from Smooth. Downloads in that guide are for the upstream version.

Distributed under [GPL v3](LICENSE). Slider animation draws on [Liquid Glass by Bilal Abdullah Gürşen](https://github.com/bilalgursen/liquid-glass) under the [MIT license](LICENSE-liquid-glass.txt).
