# Stay Awake

> Keep your computer awake and active: no sleep, no idle, no interruptions.

![License](https://img.shields.io/github/license/shoootyou/stay-awake) ![Release](https://img.shields.io/github/v/release/shoootyou/stay-awake) ![macOS](https://img.shields.io/badge/macOS-12%2B-blue) ![Linux](https://img.shields.io/badge/Linux-supported-blue)

Stay Awake is a tray utility that prevents your computer from sleeping on macOS and Linux. It lives in the menu bar or system tray and stays out of your way. Built with Rust and Tauri v2.

[Website](https://shoootyou.dev/projects/stay-awake/)

## Screenshots

### Menu bar

<table>
  <tr>
    <td align="center"><img src="assets/screenshot-tray-wifi.png" alt="Tray menu in WiFi mode" width="402"></td>
    <td align="center"><img src="assets/screenshot-tray-schedule.png" alt="Tray menu waiting for a schedule" width="250"></td>
  </tr>
  <tr>
    <td align="center">WiFi mode</td>
    <td align="center">Schedule</td>
  </tr>
</table>

### Settings

<img src="assets/screenshot-settings.png" alt="Settings window in WiFi mode" width="734">

### About

<img src="assets/screenshot-about.png" alt="About window showing version 1.2.0" width="622">

## Features

- **Power Only**: prevents sleep without moving the mouse
- **Mouse Subtle**: moves the cursor 1 px right and back
- **Mouse Zen**: sends a zero-delta mouse event without visible movement
- **Mouse Circle**: traces a small square pattern, 1 pixel per step
- **WiFi mode**: starts the engine on a registered network and stops it on disconnect
- **Scheduling**: Manual and Always On follow scheduled windows; WiFi schedules only filter mouse jiggles and do not start or stop the engine
- **Tray status**: the original app icon dims when the engine is not active; the menu shows the current state, a greyed next-click result, and a greyed App Mode line (Manual, Always On, or WiFi)
- **Profiles**: save and load named settings profiles
- **Global hotkey**: toggle active/inactive from anywhere
- **Idle detection**: skips jiggle while you are using the mouse
- **Launch at Login**: configurable on desktop
- **Internationalization**: English, Spanish, French, German, Portuguese (BR), Japanese, Chinese (Simplified), and Korean

## Installation

### Homebrew (recommended)

On macOS with Apple silicon and on Linux x86_64:

```sh
brew install shoootyou/tap/stay-awake
```

Homebrew refuses to install it on Intel Macs and on Linux arm64.

On Linux, Homebrew unpacks the `.deb` of the release, puts the executable at `$(brew --prefix)/bin/stay-awake` and adds Stay Awake to your application menu. If your system has no `dpkg-deb`, as on Fedora, it also installs its `dpkg` formula to do the unpacking.

Homebrew does not install the system libraries the app loads. Without them the install succeeds but the app does not open, so install them too:

```sh
# Debian and Ubuntu
sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libayatana-appindicator3-1 xdotool

# Fedora
sudo dnf install webkit2gtk4.1 gtk3 libayatana-appindicator-gtk3 xdotool
```

To uninstall, on either system:

```sh
brew uninstall shoootyou/tap/stay-awake
```

Add `--zap` to remove your settings too. On Linux it also removes the Launch at Login entry and the app's data in `~/.local/share/com.shoootyou.stay-awake`.

### Manual download

**macOS**: Download the signed and notarized `.dmg` from the [GitHub Releases](https://github.com/shoootyou/stay-awake/releases) page, open it, and drag **Stay Awake** to your Applications folder.

**Linux (amd64)**: The published `.deb` is built on Ubuntu 24.04; see [Linux prerequisites](#linux-prerequisites) for other distributions. Download the `.deb` from the [GitHub Releases](https://github.com/shoootyou/stay-awake/releases) page, then install the file you downloaded:

```sh
sudo apt install ./<downloaded-file>.deb
```

The package declares `systemd` as a dependency and `xdotool` as a recommendation.

### Linux prerequisites

The Linux build is made on Ubuntu 24.04 and needs glibc 2.34 or later. The app starts and keeps its settings on Ubuntu 24.04, on Ubuntu 22.04 (with a warning about glibc 2.39 symbols) and on Fedora 45. The tray, WiFi mode and mouse modes have not been checked on any of them.

- **System tray**: stock GNOME Shell has none, so the tray icon does not show there.
- **NetworkManager**: required for WiFi mode. Other modes work without it.
- **`xdotool`**: recommended for the mouse-jiggle modes (Subtle, Zen, Circle). `Power Only` works without it. The `.deb` declares `xdotool` as a `Recommends`; with Homebrew you install it yourself.

### Screen locks on Linux

While the engine is active, in every mode, Stay Awake keeps the screen from blanking or locking
because you are idle. It asks for that through two interfaces:

- `org.freedesktop.ScreenSaver`, which GNOME listens to.
- logind's `idle` inhibitor, which KDE Plasma, swayidle and hypridle listen to.

If one of them is not available when the engine starts, for example at login, Stay Awake tries it
again every few seconds while the engine stays active.

A manual lock, `loginctl lock-session`, user switching and suspend still lock the screen. See the
[user guide](docs/user-guide.md#screen-locks-on-linux) to check what the app is holding.

**Why `Power Only` is the default on Linux:** it needs no `xdotool`. The mouse-jiggle modes use it
to move the pointer, and under Wayland that movement does not reset GNOME's idle timer. On X11,
you can choose Mouse Subtle, Mouse Circle, or Mouse Zen in Settings if mouse jiggle works for your
setup.

## Updates

Stay Awake does not update itself. Updates come through Homebrew or a new download.

**Homebrew (macOS and Linux)**: run `brew upgrade shoootyou/tap/stay-awake`.

**Manual download (macOS)**: download the new `.dmg` from [GitHub Releases](https://github.com/shoootyou/stay-awake/releases) and drag **Stay Awake** to your Applications folder, replacing the old copy.

**Manual download (Linux)**: download the new `.deb` from [GitHub Releases](https://github.com/shoootyou/stay-awake/releases) and install it with `sudo apt install ./<downloaded-file>.deb`.

## System Requirements

Stay Awake supports macOS and Linux.

**macOS**
- macOS 12 Monterey or later
- Apple Silicon

**Linux**
- x86_64
- A `systemd`-based distribution with glibc 2.34 or later (see [Linux prerequisites](#linux-prerequisites))
- NetworkManager (for WiFi mode)
- `xdotool` (recommended, for mouse-jiggle modes)

## Development

### Prerequisites

- Rust `1.101.0` (pinned in `rust-toolchain.toml`)
- Node.js 26, matching CI
- Tauri CLI: `cargo install tauri-cli`
- Linux only: install the repository's build dependencies:
  ```sh
  scripts/install-linux-dependencies.sh
  ```

### Setup

```sh
npm install
npm run tauri dev
```

### Build

```sh
npm run tauri build
```

## Sponsor

If Stay Awake saves you from one more accidental sleep during a video call, consider [sponsoring the project on GitHub](https://github.com/sponsors/shoootyou). Every contribution helps keep development going.

## License

[MIT](LICENSE) © Rodolfo Castelo
