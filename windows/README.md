# Portbar for Windows

Native Rust Win32/Direct2D development service monitor, inspired by [portbar](https://github.com/faijaleaqbal/portbar). Original upstream by Matyáš Černý (MIT, licence retained).

## Feature parity and Windows extras preview (0.4.0)
Run `portbar.exe` normally to register the four-dot notification-area icon without showing a taskbar window. Click the tray icon to open the native panel. In Preferences, turn on Start with Windows to register your current executable for your account only, or turn it off to remove the registration. Keep the executable in a stable folder. The glassy background uses Windows Desktop Acrylic on supported Windows 11 systems; Windows transparency/accessibility preferences and older OS versions fall back to a solid panel. Closing the panel or pressing Escape hides it; the scanner continues refreshing every 2 seconds. Click the tray icon to reopen, or right-click it to quit. A second launch opens the existing panel. Click a service row to expand details inline, or click a port pill to open that specific port. Hover for open/stop and right-click for available commands. Add a project using +; use the header menu to control density and display preferences. Stop and Force stop always ask before acting and revalidate PID, creation time, and ownership. Unmanaged console services cannot safely receive a broadcast Ctrl-C; Stop sends WM_CLOSE to their own windows when available, waits 3 seconds, then terminates remaining verified members.

Build on x64 Windows with Rust stable:
```powershell
cargo test --workspace --locked
cargo build --release --locked
Start-Process .\target\release\portbar.exe
```

The CLI flags `--self-test` and `--dump` still run the native scanner. A dump contains local process command lines and paths; do not publish it without reviewing secrets. No license prompts, telemetry, installs or elevation are needed; Windows may show an unsigned executable warning. This is not a signed production release. Project script controls, per-run bounded ANSI log viewer, native General / Panel / Projects settings, custom PowerShell/cmd commands and optional stop commands are included. Managed runs use isolated Windows Job Objects held by a small supervisor process so they can be re-adopted when the panel restarts. Includes bounded localhost HTTP health checks, CPU and detached warnings, native configurable hotkey/search, LAN URL/QR generation, crash notifications, stopped history, pin drag reordering, customizable project icons and tray dot states. Release packaging and updater remain pending until native QA passes.
