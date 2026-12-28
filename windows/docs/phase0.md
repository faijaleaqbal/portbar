# Phase 0 verification gate
Reference commit: 0eced21aab92ca1d0f763ebf3baccf518e0dd540.
The scanner reads IP Helper tables, Toolhelp snapshots, current-user token identity, process times and RSS; metadata is keyed by PID and creation time, and pruned. TCP listen vs UDP bound endpoint retained. PEB access only reads bounded command-line and current-directory fields after token and creation-time verification, with graceful absence on failure. No hidden subprocess, elevation, environment reads or process control.

Before Phase 1: run same-user actual Next.js, Vite, plain Python and WSL/Docker if installed, compare IPv4/IPv6 endpoints and CWD, and confirm other-user paths unavailable. Check known live repository/worktree roots and parent PID reuse. Windows CI smoke tests exercise the native entry point, but do not replace SANX validation.
