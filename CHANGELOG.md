# Changelog

## [0.1.1] - 2026-11-30

### Fixed

- Preserved original **Antigravity** and **Antigravity IDE** icons and version metadata on Windows when enabling the **Proxy** patch instead of showing the AGY Toolkit icon.
- Eliminated the transient console window on Windows when launching proxy-wrapped desktop apps from shortcuts, and automatically upgraded existing `v0.1.0` Windows proxy wrappers in place.
- Suppressed background console window flashes during Windows CLI version and setup checks, and improved running-process detection for proxy-wrapped `.real.exe` binaries during account switches.

## [0.1.0] - 2026-11-28

### Added

- Initial public release for Windows (`x64`, `ARM64`) and Linux (`x64`, `ARM64`).
- One-click installation, in-place updates, launch, and uninstallation for **Antigravity CLI**, **Antigravity**, **Antigravity IDE**, and **VS Code Extension**.
- On-disk **Region patch**, smart **Right-to-left (RTL)** chat text support, and per-target **HTTP / SOCKS5 proxy** controls.
- Encrypted multi-account **Profiles** vault with one-click session switching across local clients.
- Live per-model quota tracking, reset countdowns, and account verification diagnostics.
- `System`, `Dark`, and `Light` workbench themes with multi-monitor window state persistence.
- Built-in automatic updater with SHA-256 verification.
