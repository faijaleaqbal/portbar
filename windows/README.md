# Portbar for Windows
Native, read-only Windows development-server scanner. A Rust reimplementation inspired by [portbar](https://github.com/faijaleaqbal/portbar), original upstream by Matyáš Černý (MIT, licence retained).

**Phase 0 only.** Not yet the tray app. Build via GitHub Actions Windows CI or Rust stable on x64 Windows:
```powershell
cargo test --workspace --locked
cargo build --release --locked
.\target\release\portbar.exe --self-test
.\target\release\portbar.exe --dump
```
The dump is local, contains process command lines and paths; do not publish it without reviewing for secrets. Access denied and non-current-user processes remain in Other; no elevation, environment reads, process modification or network traffic. CWD and command line are best-effort bounded native/WOW64 process parameter reads; an invalid layout yields no CWD instead of inventing one. UI, scripts, resource gates and release phases remain pending.
