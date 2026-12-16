<p align="center">
  <img src="src-tauri/icons/icon.png" alt="AGY Toolkit" width="112" height="112" />
</p>

<h1 align="center">AGY Toolkit</h1>

<p align="center">
  <strong>Installer hub, configuration patcher, and account switcher for Antigravity on Windows and Linux</strong>
</p>

<p align="center">
  <a href="https://github.com/Hiddenioum/agy-toolkit/releases/latest">
    <img src="https://img.shields.io/github/v/release/Hiddenioum/agy-toolkit?style=flat-square&color=2563eb" alt="Latest release" />
  </a>
  <a href="https://github.com/Hiddenioum/agy-toolkit/releases">
    <img src="https://img.shields.io/github/downloads/Hiddenioum/agy-toolkit/total?style=flat-square&color=1d4ed8" alt="Downloads" />
  </a>
  <img src="https://img.shields.io/badge/Tauri-v2-f97316?style=flat-square" alt="Tauri v2" />
  <a href="./LICENSE">
    <img src="https://img.shields.io/badge/license-GPL--3.0-16a34a?style=flat-square" alt="GPL-3.0 License" />
  </a>
</p>

<p align="center">
  <a href="#download-and-install"><strong>Download</strong></a> &bull;
  <a href="#features">Features</a> &bull;
  <a href="#preview">Preview</a> &bull;
  <a href="./CHANGELOG.md">Changelog</a> &bull;
  <a href="https://github.com/Hiddenioum/agy-toolkit/issues/new/choose">Report Issue</a>
</p>

---

**AGY Toolkit** is a lightweight native desktop app for managing the Antigravity ecosystem (`Antigravity CLI`, `Antigravity` standalone app, `Antigravity IDE`, and the `VS Code Extension`) from one place. Install or update clients, apply local **Region**, **Right-to-left (RTL)**, and **Proxy** patches, and switch between multiple Google accounts while checking live model quotas.

## Preview

| Dark Theme | Light Theme |
| :---: | :---: |
| ![AGY Toolkit Dark Theme](docs/assets/preview-dark.png) | ![AGY Toolkit Light Theme](docs/assets/preview-light.png) |

---

## Download and install

### Linux (Recommended — user install, passwordless auto-updates)

Install into `~/.local/opt/agy-toolkit` without root privileges:

```sh
curl -fsSL https://raw.githubusercontent.com/Hiddenioum/agy-toolkit/main/install.sh | sh
```

### Direct packages

Download the installer matching your operating system and processor architecture from **[GitHub Releases](https://github.com/Hiddenioum/agy-toolkit/releases/latest)**:

| Platform | Architectures | Packages |
| --- | --- | --- |
| **Windows 10 / 11** | `x64`, `arm64` | `agy-toolkit-windows-<arch>-setup.exe` |
| **Linux** | `x64`, `arm64` | `agy-toolkit-linux-<arch>.tar.gz` (User Install), `.AppImage`, `.deb`, `.rpm` |

> [!NOTE]
> - **Architecture selection**: Pick `x64` for Intel and AMD processors, or `arm64` for ARM64 devices.
> - **Self-contained installers**: Desktop packages handle runtime prerequisites automatically (including Microsoft Edge WebView2 on Windows and package dependencies on Linux). Rust and build libraries are only needed when compiling from source.
> - **Windows SmartScreen**: Releases are not signed with a commercial EV certificate yet. If Windows shows *"Windows protected your PC"*, click **More info** &rarr; **Run anyway** (you can verify file hashes against `SHA256SUMS` on the release page).

---

## Features

| Area | What AGY Toolkit provides |
| --- | --- |
| **Client installer hub** | Detect, install, update in place, launch, and cleanly uninstall **Antigravity CLI**, **Antigravity**, **Antigravity IDE**, and the **VS Code Extension** |
| **Region patch** | Bypass local account and regional eligibility gates across all four targets without needing a proxy |
| **Right-to-left (RTL) text** | Automatic paragraph and list alignment (`rtl` / `ltr`) for Persian, Arabic, and Hebrew chat messages while keeping code blocks left-to-right |
| **Per-target proxy** | Route client traffic through a local `SOCKS5` or `HTTP` proxy; for VS Code, only the Antigravity engine is proxied so VS Code itself stays untouched |
| **Multi-account profiles** | Encrypted local account vault backed by your OS keychain, one-click session switching across clients, and automatic rollback if an open app blocks the switch |
| **Live model quota** | Real-time remaining quota bars, reset timers, and clear status diagnostics for expired sessions or Google account verification |
| **Desktop experience** | `System`, `Dark`, and `Light` themes, multi-monitor window state persistence, integrated `Log Console`, and built-in automatic updates |

---

## Build from source

Install a stable [Rust toolchain](https://rustup.rs/) and the standard [Tauri v2 system prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS, then run:

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo run --locked --manifest-path src-tauri/Cargo.toml --bin agy-toolkit
npx @tauri-apps/cli@2 build
```

---

## Disclaimer

AGY Toolkit is an independent open-source project and is not affiliated with, sponsored by, or endorsed by Google LLC. All product names and trademarks belong to their respective owners.

## License

Created by **[Hiddenioum](https://github.com/Hiddenioum)** and licensed under **[GNU GPL v3.0](./LICENSE)**.
