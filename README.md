# GSync

An unofficial Linux desktop client for Google Drive, built with Tauri 2 and powered by `rclone`.

## Features

- Streaming FUSE mount via `rclone` with selective offline folder caching
- System tray status, quick-open folder, and autostart support (`--hidden`)
- Bandwidth and offline cache size configuration
- Multi-account management via `rclone`

## Prerequisites

- `rclone`
- `fuse3`

For example, on Fedora:

```sh
sudo dnf install rclone fuse3
```

## Development & Build

```sh
npm install
npm run tauri dev
```

To build distribution packages (`.rpm`, `.deb`, `.AppImage`):

```sh
npm run tauri build
```

## Disclaimer

GSync is an independent, unofficial desktop client powered by `rclone`. It is not affiliated with, endorsed by, or sponsored by Google LLC. Google Drive is a trademark of Google LLC.
