# Portbar for Windows

Native Rust Win32/Direct2D development service monitor, inspired by [portbar](https://github.com/faijaleaqbal/portbar). Original upstream by Matyáš Černý (MIT, licence retained).

## Windows release 1.0.0
Run `portbar.exe` normally to register the four-dot notification-area icon without showing a taskbar window. Click the tray icon to open the native panel. In Preferences, turn on Start with Windows to register your current executable for your account only, or turn it off to remove the registration. Keep the executable in a stable folder. The glassy background uses Windows Desktop Acrylic on supported Windows 11 systems; Windows transparency/accessibility preferences and older OS versions fall back to a solid panel. Closing the panel or pressing Escape hides it; the scanner continues refreshing every 2 seconds. Click the tray icon to reopen, or right-click it to quit. A second launch opens the existing panel. Click a service row to expand details inline, or click a port pill to open that specific port. Hover for open/stop and right-click for available commands. Add a project using +; use the header menu to control density and display preferences. Stop and Force stop always ask before acting and revalidate PID, creation time, and ownership. Unmanaged console services cannot safely receive a broadcast Ctrl-C; Stop sends WM_CLOSE to their own windows when available, waits 3 seconds, then terminates remaining verified members.

Build on x64 Windows with Rust stable:
```powershell
cargo test --workspace --locked
cargo build --release --locked
Start-Process .\target\release\portbar.exe
```

The CLI flags `--self-test` and `--dump` still run the native scanner. A dump contains local process command lines and paths; do not publish it without reviewing secrets. No license prompts, telemetry, installs or elevation are needed; Windows may show an unsigned executable warning. This release is not code-signed. Project script controls, per-run bounded ANSI log viewer, native General / Panel / Projects settings, custom PowerShell/cmd commands and optional stop commands are included. Managed runs use isolated Windows Job Objects held by a small supervisor process so they can be re-adopted when the panel restarts. Includes bounded localhost HTTP health checks, CPU and detached warnings, native configurable hotkey/search, LAN URL/QR generation, crash notifications, stopped history, pin drag reordering, customizable project icons and tray dot states. Includes native release updater and Windows release packaging. The release candidate passed native Windows CI and real Windows 11 PC checks for search, acrylic, service health, LAN selection, script supervision and the update check. Full Windows 10, mixed-DPI and active WSL/Docker coverage remains unverified. No AI service is required.

### Installation and updates
- Extract the entire Windows release ZIP to a stable writable folder and run **portbar.exe**. The normal launch is notification-area only; use its tray icon or Ctrl+Alt+P. No administrator access, service, browser renderer, or separate runtime is required.
- Optional: run the included Install-Portbar.ps1 under your own account (PowerShell's normal policy applies); it copies the app to LocalAppData and makes a Start-menu shortcut. Quit Portbar and stop managed jobs before replacing the installed binary. The optional uninstaller preserves your settings and logs.
- Daily update checking contacts only the public GitHub release API and can be disabled in Settings. The app filters Windows release tags and checks the asset's SHA-256 and size against GitHub metadata. An install requires a user click, no active managed jobs, and a writable directory. A verified previous executable is retained for rollback; no security setting is disabled.
- GitHub releases use windows-vX.Y.Z tags without replacing the macOS latest release. Windows builds are unsigned until a code-signing certificate is available. Verify the published SHA-256 sum before executing; do not ignore OS security warnings.
