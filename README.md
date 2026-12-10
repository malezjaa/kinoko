# Kinoko

Play your Wallpaper Engine wallpapers on Linux.

Kinoko (Japanese for mushroom) finds the wallpapers you installed from the Steam Workshop and plays them as your desktop background.

## What works

- Video and image wallpapers
- Volume, mute, speed and scaling for each wallpaper
- A different wallpaper on each monitor
- Pause, plus turning the engine on and off
- Tray icon and start on login

Scene, web and application wallpapers are not supported yet.

## Requirements

- A Wayland desktop that supports `wlr-layer-shell`, such as KDE Plasma, Hyprland or Sway. GNOME does not support it.
- Wallpaper Engine installed through Steam (the regular, Flatpak or Snap version).
- mpv (libmpv).

## Build

Install the build dependencies (Fedora shown):

```sh
sudo dnf install mpv-devel fontconfig-devel libxcb-devel libxkbcommon-x11-devel wayland-devel mesa-libEGL-devel
```

Then build:

```sh
cargo build --release
```

This builds two programs into `target/release/`:

- `kinoko` is the app you open to pick wallpapers.
- `kinoko-daemon` runs in the background and draws the wallpaper.

Keep both files in the same folder. The app starts the daemon for you.

## Use

```sh
./target/release/kinoko
```

1. Click a wallpaper to see its settings.
2. Pick a display and press **Apply**, or double-click the wallpaper.
3. Close the window when you are done. The wallpaper keeps playing, and the tray icon opens the app again.

To stop everything, choose **Quit** in the tray menu.

## How it works

```
crates/core     shared code: finds Steam wallpapers, reads and writes the config
crates/daemon   draws the wallpapers on every monitor with mpv
crates/gui      the app (built with gpui)
```

The app and the daemon talk through one file, `~/.config/kinoko/config.toml`. The app writes it, and the daemon notices the change and updates right away. You can also edit this file by hand.

## License

MIT, see [LICENSE](LICENSE). The bundled fonts (Nunito and Geist) use the SIL Open Font License; see `crates/gui/assets/fonts`.
