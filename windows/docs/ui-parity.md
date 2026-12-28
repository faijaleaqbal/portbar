# macOS UI parity baseline
Source: upstream PanelView.swift, ServiceRow.swift, Components.swift, Settings.swift (0eced21aab92ca1d0f763ebf3baccf518e0dd540). The old Windows preview deliberately had a functional native shell and did not match the original hierarchy. Revised v0.2.1 uses:
- 440 DIP width / 600 DIP maximum, small lowercase header; summary, add folder and menu.
- macOS-like neutral light/dark tones, no permanent card around every service; 26 DIP KindIcon tile (18 in compact), 13 DIP name, inset 10–11 DIP monospaced port/command/branch.
- Service row click expands the inline drawer; port pill opens the particular port. Hover swaps uptime for open/stop controls. Inline four stats and label/value details, full command toggle, compact actions.
- 51 native Direct2D vector brand marks derived from upstream CC0 Simple Icons contours (quantized to 8-bit in a 24×24 viewbox, not bitmap logos or internet dependencies).
- Actual folder picker, persisted pin/unpin, display preferences and hidden Other group. The header plus and menu are real controls.
- Original feature parity work remaining: script/run/log windows and Job Objects; full tabbed Settings + custom scripts/stop commands and re-adoption, richer project metadata/icons, proper tray dot states/reordering, options, notification/health/hotkey/search/QR, auto-updater. The current stage is not production feature-complete.
