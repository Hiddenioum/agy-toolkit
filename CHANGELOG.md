# Changelog

## [0.3.0] - 2026-12-16

### Added

- Added passwordless Linux User Install (`~/.local/opt/agy-toolkit`) with `.tar.gz` silent background self-updates, one-click `Restart to update`, and automatic apply-on-exit (matching Windows and `AppImage`), plus `install.sh` for clean one-line installation.
- Added a one-time guided Linux migration dialog that detects existing system packages (`.deb` / `.rpm`) and non-user installations of **Antigravity**, **Antigravity IDE**, and **Antigravity CLI**, transparently lists every move, moves them cleanly into `~/.local`, removes the old system locations, and restarts into the passwordless user install.

### Fixed

- Fixed the `Restart to update` quick-update password prompt in `src/system.js` where `promptPasswordModal`'s password was ignored via an unused callback instead of awaiting its return value.

## [0.2.1] - 2026-12-16

### Fixed

- Fixed release and version detection for **Antigravity**, **Antigravity IDE**, and **VS Code Extension** after `https://antigravity.google/download` began redirecting (`301`) to `/download/` and changelog links moved to `/docs/changelog/?tab=...`.
- Added strict same-host redirect handling (`antigravity.google` HTTPS only) and official download-link version extraction fallback so minor HTML changes do not break update detection or installer downloads.

## [0.2.0] - 2026-12-02

### Added

- Added cross-platform **Active proxies** auto-detection under the **Proxy** section (detects active local SOCKS5/HTTP proxies via live protocol probing on Linux and Windows) with one-click chips to select and apply a proxy immediately.

### Fixed

- Fixed **Right-to-left text** patching failing on newer `agy` binaries (such as `v1.5.21`) when a false-positive ZIP EOCD signature appeared after the embedded webview archive.
- Fixed **Proxy** toggling on Linux getting blocked or left half-applied when `~/.gemini/bin/agy` was a non-native file (such as a shell script without `.real`, symlink, or corrupted download), now skipping invalid secondary binaries with a clear log message and reporting actionable guidance when no valid binary exists.

## [0.1.2] - 2026-11-30

### Changed

- Replaced optional update popups with silent background update downloads, a one-click **Restart to update** button in the activity bar, and automatic update installation on exit for Windows and AppImage builds.
- Unified **Proxy** setting descriptions across all targets.

### Fixed

- Resolved `"VS Code was not found on this system"` on Windows for newer VS Code builds using commit-versioned `<commit>\resources\app\out\cli.js` directories, custom Registry install paths, and Scoop installations.
- Normalized Windows default CLI path separators (`\`).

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
