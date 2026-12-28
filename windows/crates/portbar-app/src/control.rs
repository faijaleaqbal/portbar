// All process termination is gated by an explicit UI confirmation, identity
// validation, same-user access, and a fresh service tree. Never broadcast Ctrl-C.
use portbar_core::{fold, Service};
use std::{collections::BTreeMap, thread, time::Duration};
use windows::Win32::{
    Foundation::{CloseHandle, BOOL, FILETIME, HANDLE, HWND, LPARAM, WPARAM},
    System::Threading::{
        GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE,
    },
    UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE},
};
fn ft(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
pub fn allowed(s: &Service) -> bool {
    s.root.pid != std::process::id()
        && s.root.start_100ns.is_some()
        && s.root.accessible
        && s.root.owner.is_some()
        && (s.kind.specific
            || matches!(
                s.kind.id.as_str(),
                "node" | "python" | "bun" | "deno" | "ruby" | "php"
            ))
}
unsafe extern "system" fn close_window(hwnd: HWND, l: LPARAM) -> BOOL {
    let ids = &*(l.0 as *const Vec<u32>);
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if ids.contains(&pid) {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    BOOL(1)
}
pub fn stop(selected: Service, force: bool) -> Result<String, String> {
    if !allowed(&selected) {
        return Err("This process cannot be safely stopped by Portbar.".into());
    }
    let mut scanner = portbar_windows::Scanner::default();
    let all = scanner.scan()?;
    let own_user = all
        .iter()
        .find(|p| p.pid == std::process::id())
        .and_then(|p| p.owner.clone())
        .ok_or("Cannot verify current Windows user; no process stopped.")?;
    let fresh = fold(all.clone(), &BTreeMap::new(), 2.0);
    let target = fresh
        .iter()
        .find(|s| {
            s.root.pid == selected.root.pid && s.root.start_100ns == selected.root.start_100ns
        })
        .ok_or("Selected service exited or was replaced.")?;
    if !allowed(target)
        || !target
            .root
            .owner
            .as_ref()
            .is_some_and(|owner| owner.eq_ignore_ascii_case(&own_user))
    {
        return Err("Service identity or ownership changed.".into());
    }
    let map: BTreeMap<_, _> = all.iter().map(|p| (p.pid, p)).collect();
    let mut ids: Vec<_> = target
        .members
        .iter()
        .filter_map(|pid| {
            let p = map.get(pid)?;
            if !p.accessible
                || p.pid == std::process::id()
                || !p
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.eq_ignore_ascii_case(&own_user))
            {
                return None;
            };
            Some((*pid, p.start_100ns?))
        })
        .collect();
    if ids.len() != target.members.len() {
        return Err("A member is inaccessible; no process stopped.".into());
    }
    fn depth(pid: u32, map: &BTreeMap<u32, &portbar_core::Process>) -> usize {
        let mut d = 0;
        let mut cur = pid;
        while d < 64 {
            let Some(p) = map.get(&cur) else { break };
            if p.parent == cur || p.parent == 0 {
                break;
            }
            cur = p.parent;
            d += 1
        }
        d
    }
    ids.sort_by_key(|(pid, _)| std::cmp::Reverse(depth(*pid, &map)));
    // Keep verified handles before any action; handles identify the original
    // processes even if their numeric PIDs are recycled while waiting.
    let mut handles = Vec::new();
    for (pid, creation) in &ids {
        unsafe {
            let h = Handle(
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                    false,
                    *pid,
                )
                .map_err(|_| format!("Cannot open PID {pid}; no process stopped."))?,
            );
            let (mut c, mut e, mut k, mut u) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u)
                .map_err(|_| "Process exited before confirmation.")?;
            if ft(c) != *creation {
                return Err("PID was recycled; no process stopped.".into());
            }
            handles.push((*pid, h));
        }
    }
    if !force {
        let pids = ids.iter().map(|x| x.0).collect::<Vec<_>>();
        unsafe {
            let _ = EnumWindows(
                Some(close_window),
                LPARAM((&pids as *const Vec<u32>) as isize),
            );
        }
        thread::sleep(Duration::from_secs(3));
    }
    let mut failed = 0;
    for (_, h) in handles {
        unsafe {
            let mut code = 0;
            if windows::Win32::System::Threading::GetExitCodeProcess(h.0, &mut code).is_ok()
                && code == 259
                && TerminateProcess(h.0, 1).is_err()
            {
                failed += 1;
            }
        }
    }
    if failed > 0 {
        Err(format!("{failed} member(s) could not be stopped."))
    } else {
        Ok("Service stopped.".into())
    }
}
