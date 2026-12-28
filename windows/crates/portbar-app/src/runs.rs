//! A tiny same-executable supervisor per run, holding the job across tray restarts.
//! Only explicit user-selected scripts are launched. No network or elevation.
use portbar_core::scripts::{valid_package_name, LogRing, Script, ScriptKind};
use serde::{Deserialize, Serialize};
use std::{
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, SetHandleInformation, BOOL, FILETIME, HANDLE, HANDLE_FLAGS,
            HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
        },
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::{
            MoveFileExW, ReadFile, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        },
        System::{
            Console::{
                AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
                CTRL_BREAK_EVENT,
            },
            JobObjects::*,
            Pipes::{CreatePipe, PeekNamedPipe},
            Threading::*,
        },
        UI::WindowsAndMessaging::SW_HIDE,
    },
};
const MAX_RUNS: usize = 64;
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn root() -> Result<PathBuf, String> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA unavailable")?)
            .join("Portbar")
            .join("runs"),
    )
}
fn good_id(s: &str) -> bool {
    !s.is_empty() && s.len() < 64 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}
fn dir(id: &str) -> Result<PathBuf, String> {
    if !good_id(id) {
        return Err("Invalid run ID".into());
    }
    Ok(root()?.join(id))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub script: Script,
    pub created: u64,
    pub helper_pid: u32,
    pub helper_started: u64,
    pub child_pid: u32,
    pub status: String,
    pub exit: Option<u32>,
    pub ended: Option<u64>,
}
impl Run {
    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "starting" | "running" | "stopping")
    }
}
pub fn atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temp, data).map_err(|e| e.to_string())?;
    let a = wide(temp.as_os_str());
    let b = wide(path.as_os_str());
    unsafe {
        MoveFileExW(
            PCWSTR(a.as_ptr()),
            PCWSTR(b.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| e.to_string())
    }
}
fn save(r: &Run) -> Result<(), String> {
    atomic(
        &dir(&r.id)?.join("run.json"),
        &serde_json::to_vec(r).map_err(|e| e.to_string())?,
    )
}
fn load(id: &str) -> Option<Run> {
    let file = dir(id).ok()?.join("run.json");
    if std::fs::metadata(&file).ok()?.len() > 256 * 1024 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}
fn created(h: HANDLE) -> Option<u64> {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()?;
        Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }
}
fn valid_helper(r: &Run) -> bool {
    if r.helper_pid == 0 {
        return r.status == "starting" && now().saturating_sub(r.created) < 10000;
    }
    unsafe {
        let Ok(h) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            r.helper_pid,
        ) else {
            return false;
        };
        let ok = created(h) == Some(r.helper_started) && WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        ok
    }
}
pub fn list() -> Vec<Run> {
    let Ok(base) = root() else { return vec![] };
    let Ok(entries) = std::fs::read_dir(base) else {
        return vec![];
    };
    let mut rs = vec![];
    for entry in entries.flatten().take(256) {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Some(mut r) = entry.file_name().to_str().and_then(load) {
            if r.active() && !valid_helper(&r) {
                r.status = "lost".into();
                r.ended = Some(r.created);
            }
            rs.push(r);
        }
    }
    rs.sort_by_key(|r| std::cmp::Reverse(r.created));
    rs.truncate(MAX_RUNS);
    rs
}
pub fn log(id: &str) -> String {
    let Ok(path) = dir(id).map(|p| p.join("output.log")) else {
        return String::new();
    };
    if std::fs::metadata(&path).is_ok_and(|m| m.len() <= LogRing::MAX_BYTES as u64) {
        return std::fs::read_to_string(path).unwrap_or_default();
    }
    String::new()
}
/// cmd.exe silently ignores inherited variables longer than 8191 UTF-16 code units.
fn merge_paths(sources: &[String]) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = String::new();
    let mut units = 0;
    for source in sources {
        let source = source.split('\0').next().unwrap_or("");
        for path in std::env::split_paths(source) {
            if path.as_os_str().is_empty() {
                continue;
            }
            let key = portbar_core::windows_path_key(&path);
            if !seen.insert(key) {
                continue;
            }
            let Ok(part) = std::env::join_paths([path]) else {
                continue;
            };
            let part = part.to_string_lossy();
            let len = part.encode_utf16().count() + usize::from(!out.is_empty());
            if units + len > 7900 {
                continue;
            }
            if !out.is_empty() {
                out.push(';');
            }
            out.push_str(&part);
            units += len;
        }
    }
    out
}
fn refreshed_path() -> String {
    use windows::{
        core::w,
        Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ,
            RRF_RT_REG_SZ,
        },
    };
    let mut paths = vec![];
    if let Some(sys) = std::env::var_os("SystemRoot") {
        let base = PathBuf::from(sys);
        paths.push(format!(
            "{};{}",
            base.join("System32").display(),
            base.display()
        ));
    }
    if let Some(path) = std::env::var_os("PATH") {
        paths.push(path.to_string_lossy().into_owned());
    }

    for (key, sub) in [
        (
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment"),
        ),
        (HKEY_CURRENT_USER, w!("Environment")),
    ] {
        let mut buffer = vec![0u16; 32768];
        let mut bytes = (buffer.len() * 2) as u32;
        if unsafe {
            RegGetValueW(
                key,
                sub,
                w!("Path"),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        } == windows::Win32::Foundation::ERROR_SUCCESS
        {
            let n = (bytes as usize / 2).min(buffer.len()).saturating_sub(1);
            paths.push(String::from_utf16_lossy(
                buffer[..n].split(|&u| u == 0).next().unwrap_or(&[]),
            ));
        }
    }
    merge_paths(&paths)
}
pub fn start(mut script: Script) -> Result<String, String> {
    // cmd treats extended-local path prefixes as UNC. Preserve normal local cwd semantics.
    let raw = script.cwd.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest.as_bytes().get(1) == Some(&b':') && rest.encode_utf16().count() < 248 {
            script.cwd = PathBuf::from(rest);
        }
    }
    if !script.cwd.is_dir() {
        return Err("Script folder not found".into());
    }
    if script.command.len() > 16384 || script.stop.as_ref().is_some_and(|s| s.len() > 16384) {
        return Err("Script too long".into());
    }
    let rs = list();
    if rs.iter().any(|r| {
        r.active()
            && r.script.name == script.name
            && portbar_core::windows_path_key(&r.script.cwd)
                == portbar_core::windows_path_key(&script.cwd)
    }) {
        return Err("Script already running".into());
    }
    if rs.iter().filter(|r| r.active()).count() >= 8 {
        return Err("Maximum 8 simultaneous managed runs".into());
    }
    if rs.len() >= MAX_RUNS {
        return Err("Run history full; clear finished runs first".into());
    }
    let root = root()?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let id = format!("{:x}-{:x}", now(), std::process::id());
    let folder = dir(&id)?;
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    let mut r = Run {
        id: id.clone(),
        script,
        created: now(),
        helper_pid: 0,
        helper_started: 0,
        child_pid: 0,
        status: "starting".into(),
        exit: None,
        ended: None,
    };
    save(&r)?;
    match Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .args(["--managed-run", &id])
        .env("PATH", refreshed_path())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
    {
        Ok(_) => Ok(id),
        Err(e) => {
            r.status = "failed".into();
            r.ended = Some(now());
            let _ = atomic(
                &folder.join("output.log"),
                format!("Launch error: {e}\n").as_bytes(),
            );
            let _ = save(&r);
            Err(e.to_string())
        }
    }
}
pub fn stop(id: &str, force: bool, restart: bool) -> Result<(), String> {
    let r = load(id).ok_or("Run missing")?;
    if !r.active() || !valid_helper(&r) {
        return Err("Run is no longer active".into());
    }
    atomic(
        &dir(id)?.join("request"),
        if restart {
            b"restart"
        } else if force {
            b"force"
        } else {
            b"stop"
        },
    )
}
pub fn clear_finished() -> Result<(), String> {
    clear_where(None)
}
pub fn clear_aged(minutes: u32) -> Result<(), String> {
    clear_where(Some(now().saturating_sub(minutes as u64 * 60000)))
}
fn clear_where(cutoff: Option<u64>) -> Result<(), String> {
    for r in list() {
        if !r.active() && cutoff.is_none_or(|t| r.ended.unwrap_or(r.created) <= t) {
            let p = dir(&r.id)?;
            // Only named files owned by this run are removed, no recursive deletion.
            for name in ["request", "run.json", "output.log"] {
                let _ = std::fs::remove_file(p.join(name));
            }
            let _ = std::fs::remove_dir(p);
        }
    }
    Ok(())
}
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn pipe() -> Result<(Handle, Handle), String> {
    unsafe {
        let mut rd = HANDLE::default();
        let mut wr = HANDLE::default();
        let a = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: BOOL(1),
            ..Default::default()
        };
        CreatePipe(&mut rd, &mut wr, Some(&a), 65536).map_err(|e| e.to_string())?;
        Ok((Handle(rd), Handle(wr)))
    }
}
/// Quote a single Windows argv using CommandLineToArgvW-compatible backslash escaping.
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut slash = 0;
    for c in s.chars() {
        if c == '\\' {
            slash += 1;
            continue;
        }
        if c == '"' {
            out.push_str(&"\\".repeat(slash * 2 + 1));
        } else {
            out.push_str(&"\\".repeat(slash));
        }
        slash = 0;
        out.push(c);
    }
    out.push_str(&"\\".repeat(slash * 2));
    out.push('"');
    out
}
fn command(s: &Script, stop: bool) -> Result<(PathBuf, String), String> {
    let sys = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?)
        .join("System32");
    let (exe, args) = if stop || s.kind == ScriptKind::PowerShell {
        let exe = sys.join("WindowsPowerShell/v1.0/powershell.exe");
        let script = if stop {
            s.stop.as_deref().ok_or("Missing stop command")?
        } else {
            &s.command
        };
        (
            exe,
            format!("-NoProfile -NonInteractive -Command {}", quote(script)),
        )
    } else {
        let exe = sys.join("cmd.exe");
        let cmd = match &s.kind {
            ScriptKind::Package { manager } => {
                if !["npm", "pnpm", "yarn", "bun"].contains(&manager.as_str())
                    || !valid_package_name(&s.name)
                {
                    return Err("Invalid package script".into());
                }
                format!("{manager} run {}", s.name)
            }
            ScriptKind::Cmd => s.command.clone(),
            _ => unreachable!(),
        };
        (exe, format!("/D /S /C \"{cmd}\""))
    };
    Ok((exe, args))
}
unsafe extern "system" fn ignore_break(_: u32) -> BOOL {
    BOOL(1)
}
struct Child {
    job: Handle,
    process: Handle,
    out: Handle,
    pid: u32,
}
impl Child {
    fn launch(s: &Script, stop: bool) -> Result<Self, String> {
        unsafe {
            let (exe, args) = command(s, stop)?;
            let exe_w = wide(exe.as_os_str());
            let cwd = wide(s.cwd.as_os_str());
            let mut command = wide(std::ffi::OsStr::new(&format!(
                "{} {}",
                quote(&exe.to_string_lossy()),
                args
            )));
            let (out, writer) = pipe()?;
            let (input, inwriter) = pipe()?;
            drop(inwriter);
            SetHandleInformation(out.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                .map_err(|e| e.to_string())?;
            let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(|e| e.to_string())?);
            let mut limit = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limit as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limit) as u32,
            )
            .map_err(|e| e.to_string())?;
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                dwFlags: STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW,
                wShowWindow: SW_HIDE.0 as u16,
                hStdInput: input.0,
                hStdOutput: writer.0,
                hStdError: writer.0,
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR(exe_w.as_ptr()),
                PWSTR(command.as_mut_ptr()),
                None,
                None,
                true,
                CREATE_SUSPENDED | CREATE_NEW_CONSOLE,
                None,
                PCWSTR(cwd.as_ptr()),
                &si,
                &mut pi,
            )
            .map_err(|e| e.to_string())?;
            let process = Handle(pi.hProcess);
            let main = Handle(pi.hThread);
            drop(writer);
            drop(input);
            if let Err(e) = AssignProcessToJobObject(job.0, process.0) {
                let _ = TerminateProcess(process.0, 1);
                return Err(format!("Could not isolate script tree: {e}"));
            }
            if ResumeThread(main.0) == u32::MAX {
                let _ = TerminateJobObject(job.0, 1);
                return Err("Could not resume script".into());
            }
            Ok(Self {
                job,
                process,
                out,
                pid: pi.dwProcessId,
            })
        }
    }
    fn read(&self, ring: &mut LogRing) -> bool {
        unsafe {
            let mut avail = 0;
            let mut buf = [0u8; 8192];
            let mut changed = false;
            let mut remaining: usize = 256 * 1024;
            while remaining > 0
                && PeekNamedPipe(self.out.0, None, 0, None, Some(&mut avail), None).is_ok()
                && avail > 0
            {
                let n = (avail as usize).min(buf.len());
                let mut read = 0;
                if ReadFile(self.out.0, Some(&mut buf[..n]), Some(&mut read), None).is_err()
                    || read == 0
                {
                    break;
                }
                ring.append(&buf[..read as usize]);
                remaining = remaining.saturating_sub(read as usize);
                changed = true;
            }
            changed
        }
    }
    fn done(&self) -> bool {
        unsafe {
            let mut a = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            QueryInformationJobObject(
                self.job.0,
                JobObjectBasicAccountingInformation,
                (&mut a as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&a) as u32,
                None,
            )
            .is_ok()
                && a.ActiveProcesses == 0
        }
    }
    fn exit(&self) -> u32 {
        unsafe {
            let mut code = 1;
            let _ = GetExitCodeProcess(self.process.0, &mut code);
            code
        }
    }
    fn terminate(&self, force: bool, ring: &mut LogRing) {
        unsafe {
            if !force {
                // The child owns a separate hidden console. Send CTRL_BREAK only to that console.
                if AttachConsole(self.pid).is_ok() {
                    let _ = SetConsoleCtrlHandler(Some(ignore_break), true);
                    let _ = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0);
                    thread::sleep(Duration::from_millis(50));
                    let _ = FreeConsole();
                }
                let at = Instant::now();
                while at.elapsed() < Duration::from_secs(3) && !self.done() {
                    self.read(ring);
                    thread::sleep(Duration::from_millis(75));
                }
            }
            if !self.done() {
                let _ = TerminateJobObject(self.job.0, 1);
            }
        }
    }
}
fn write_log(id: &str, ring: &LogRing) {
    if let Ok(p) = dir(id) {
        let _ = atomic(&p.join("output.log"), ring.text().as_bytes());
    }
}
pub fn supervise(id: &str) -> Result<(), String> {
    let mut r = load(id).ok_or("Run record missing")?;
    if r.status != "starting" || r.helper_pid != 0 {
        return Err("Run already claimed".into());
    }
    r.helper_pid = std::process::id();
    r.helper_started = created(unsafe { GetCurrentProcess() }).ok_or("Cannot identify helper")?;
    save(&r)?;
    let mut ring = LogRing::default();
    let folder = dir(id)?;
    let request = folder.join("request");
    loop {
        let child = match Child::launch(&r.script, false) {
            Ok(c) => c,
            Err(e) => {
                ring.append(format!("Launch error: {e}\n").as_bytes());
                write_log(id, &ring);
                r.status = "failed".into();
                r.ended = Some(now());
                save(&r)?;
                return Err(e);
            }
        };
        r.child_pid = child.pid;
        r.status = "running".into();
        r.exit = None;
        r.ended = None;
        save(&r)?;
        let mut stopped = false;
        let mut restart = false;
        let mut dirty = true;
        let mut flushed = Instant::now();
        loop {
            dirty |= child.read(&mut ring);
            if dirty && flushed.elapsed() >= Duration::from_millis(250) {
                write_log(id, &ring);
                flushed = Instant::now();
                dirty = false;
            }
            if child.done() {
                break;
            }
            if let Ok(req) = std::fs::read_to_string(&request) {
                let _ = std::fs::remove_file(&request);
                if ["stop", "force", "restart"].contains(&req.as_str()) {
                    let force = req == "force";
                    let mut success = true;
                    if !force && r.script.stop.is_some() {
                        match Child::launch(&r.script, true) {
                            Ok(stop) => {
                                let at = Instant::now();
                                while !stop.done() && at.elapsed() < Duration::from_secs(30) {
                                    stop.read(&mut ring);
                                    child.read(&mut ring);
                                    thread::sleep(Duration::from_millis(75));
                                }
                                if !stop.done() {
                                    stop.terminate(true, &mut ring);
                                    success = false;
                                } else {
                                    success = stop.exit() == 0;
                                }
                                stop.read(&mut ring);
                                if !success {
                                    ring.append(
                                        format!(
                                            "Stop command failed (exit {}); run kept alive.\n",
                                            stop.exit()
                                        )
                                        .as_bytes(),
                                    );
                                }
                            }
                            Err(e) => {
                                success = false;
                                ring.append(
                                    format!("Stop command could not start: {e}\n").as_bytes(),
                                );
                            }
                        }
                    }
                    if success {
                        r.status = "stopping".into();
                        save(&r)?;
                        child.terminate(force, &mut ring);
                        stopped = true;
                        restart = req == "restart";
                        break;
                    }
                    dirty = true;
                }
            }
            thread::sleep(Duration::from_millis(80));
        }
        child.read(&mut ring);
        let code = child.exit();
        ring.finish();
        ring.append(format!("\n[Portbar] Exit code {code}\n").as_bytes());
        write_log(id, &ring);
        drop(child);
        if restart {
            ring.append(b"\n[Portbar] Restarting...\n");
            continue;
        }
        r.exit = Some(code);
        r.ended = Some(now());
        r.status = if stopped {
            "stopped"
        } else if code == 0 {
            "finished"
        } else {
            "crashed"
        }
        .into();
        save(&r)?;
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_job_capture_exit_and_terminate() {
        let script = Script {
            name: "fixture".into(),
            command: "echo PORTBAR_RUN_OK & exit /b 7".into(),
            cwd: std::env::temp_dir(),
            kind: ScriptKind::Cmd,
            stop: None,
        };
        let child = Child::launch(&script, false).expect("launch isolated job");
        let mut log = LogRing::default();
        let start = Instant::now();
        while !child.done() && start.elapsed() < Duration::from_secs(10) {
            child.read(&mut log);
            thread::sleep(Duration::from_millis(50));
        }
        assert!(child.done(), "fixture timed out");
        child.read(&mut log);
        log.finish();
        assert_eq!(child.exit(), 7);
        assert!(log.text().contains("PORTBAR_RUN_OK"), "no stdout");
        let second = Script {
            command: "ping -n 30 127.0.0.1 >nul".into(),
            ..script
        };
        let child = Child::launch(&second, false).expect("launch long fixture");
        child.terminate(true, &mut log);
        let t = Instant::now();
        while !child.done() && t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(child.done(), "whole job was not stopped");
    }
    #[test]
    fn quoting_paths_and_names() {
        assert!(!refreshed_path().contains('\0'));
        assert!(refreshed_path().encode_utf16().count() <= 7900);
        let duplicate = r"C:\Program Files\nodejs;".repeat(400);
        let merged = merge_paths(&[duplicate, r"c:\program files\NODEJS".into()]);
        assert_eq!(merged, r"C:\Program Files\nodejs");
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/D", "/C", "exit /b 0"])
            .env("PATH", refreshed_path());
        assert!(cmd.status().expect("refreshed PATH is valid").success());
        assert_eq!(
            quote(r"C:\Program Files\Portbar"),
            r#""C:\Program Files\Portbar""#
        );
        assert!(!good_id("../x"));
    }
}

/// Exercise the shipped EXE's supervisor protocol end-to-end in a disposable directory.
pub fn self_test() -> Result<(), String> {
    let fixture =
        std::env::temp_dir().join(format!("portbar-selftest-{}-{}", std::process::id(), now()));
    std::fs::create_dir(&fixture).map_err(|e| e.to_string())?;
    std::env::set_var("LOCALAPPDATA", &fixture);
    let cwd = fixture.clone();
    fn wait_run(id: &str, condition: impl Fn(&Run) -> bool) -> Result<Run, String> {
        let at = Instant::now();
        while at.elapsed() < Duration::from_secs(20) {
            if let Some(r) = load(id) {
                if condition(&r) {
                    return Ok(r);
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "Managed run condition timed out: {:?}\nOutput: {}",
            load(id),
            log(id)
        ))
    }
    let test = (|| {
        let script = Script {
            name: "managed-qa".into(),
            cwd: cwd.clone(),
            command: "echo PORTBAR_SUPERVISOR_READY & ping -n 60 127.0.0.1 >nul".into(),
            kind: ScriptKind::Cmd,
            stop: Some("exit 7".into()),
        };
        let id = start(script)?;
        let running = wait_run(&id, |r| {
            r.status == "running" && log(&r.id).contains("PORTBAR_SUPERVISOR_READY")
        })?;
        assert!(valid_helper(&running));
        stop(&id, false, false)?;
        wait_run(&id, |r| {
            r.status == "running" && log(&r.id).contains("Stop command failed")
        })?;
        stop(&id, true, false)?;
        let stopped = wait_run(&id, |r| r.status == "stopped")?;
        assert!(stopped.ended.is_some());
        let crash = start(Script {
            name: "crash-qa".into(),
            cwd: cwd.clone(),
            command: "echo PORTBAR_CRASH_TEST & exit /b 7".into(),
            kind: ScriptKind::Cmd,
            stop: None,
        })?;
        let crash = wait_run(&crash, |r| r.status == "crashed")?;
        assert_eq!(crash.exit, Some(7));
        assert!(log(&crash.id).contains("PORTBAR_CRASH_TEST"));
        thread::sleep(Duration::from_millis(10));
        let restart = start(Script {
            name: "restart-qa".into(),
            cwd: cwd.clone(),
            command: "echo PORTBAR_RESTART_TEST & ping -n 60 127.0.0.1 >nul".into(),
            kind: ScriptKind::Cmd,
            stop: None,
        })?;
        let first = wait_run(&restart, |r| r.status == "running")?;
        stop(&restart, false, true)?;
        wait_run(&restart, |r| {
            r.status == "running"
                && r.child_pid != first.child_pid
                && log(&r.id).contains("Restarting")
        })?;
        stop(&restart, true, false)?;
        wait_run(&restart, |r| r.status == "stopped")?;
        println!("PASS supervisor launch / bounded log / stop failure / force stop / crash exit / restart");
        Ok(())
    })();
    // On a failed test request force-stop of any surviving test runs; never touch user history.
    for r in list().into_iter().filter(|r| r.active()) {
        let _ = stop(&r.id, true, false);
        let _ = wait_run(&r.id, |r| !r.active());
    }
    let _ = clear_finished();
    let _ = std::fs::remove_dir(fixture.join("Portbar").join("runs"));
    let _ = std::fs::remove_dir(fixture.join("Portbar"));
    let _ = std::fs::remove_dir(fixture);
    test
}
