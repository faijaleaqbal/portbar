//! Release-only, HTTPS WinHTTP updater. No telemetry, no shell invocation, no admin.
//! The release is authenticated by the fixed GitHub repository and TLS; the asset
//! hash is checked against GitHub's release metadata before any executable is run.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    io::Write,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, FILETIME, WAIT_OBJECT_0},
        Networking::WinHttp::*,
        Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH},
        System::Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    },
};
const REPO: &str = "faijaleaqbal/portbar";
const EXE: &str = "portbar-windows-x64.exe";
const MAX_ASSET: usize = 16 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub tag: String,
    pub version: [u32; 3],
    pub size: usize,
    pub digest: String,
}
impl Update {
    pub fn label(&self) -> String {
        format!(
            "{}.{}.{}",
            self.version[0], self.version[1], self.version[2]
        )
    }
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: usize,
    digest: Option<String>,
}
fn version(s: &str) -> Option<[u32; 3]> {
    let v = s
        .split('.')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    v.try_into().ok()
}
fn digest_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn select(data: &[u8], current: [u32; 3]) -> Result<Option<Update>, String> {
    let releases: Vec<Release> =
        serde_json::from_slice(data).map_err(|e| format!("Invalid release info: {e}"))?;
    Ok(releases
        .into_iter()
        .filter_map(|r| {
            if r.draft || r.prerelease {
                return None;
            }
            let v = version(r.tag_name.strip_prefix("windows-v")?)?;
            if v <= current {
                return None;
            }
            let asset = r
                .assets
                .into_iter()
                .find(|a| a.name == EXE && a.size >= 1024 && a.size <= MAX_ASSET)?;
            let sha = asset.digest?.strip_prefix("sha256:")?.to_owned();
            if !digest_ok(&sha) {
                return None;
            }
            Some(Update {
                tag: r.tag_name,
                version: v,
                size: asset.size,
                digest: sha.to_ascii_lowercase(),
            })
        })
        .max_by_key(|r| r.version))
}
struct Http(*mut c_void);
impl Drop for Http {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
fn handle(h: *mut c_void) -> Result<Http, String> {
    if h.is_null() {
        Err(format!("WinHTTP: {}", windows::core::Error::from_win32()))
    } else {
        Ok(Http(h))
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn get(host: &str, path: &str, limit: usize) -> Result<Vec<u8>, String> {
    unsafe {
        // Host and path are constructed only from the fixed repository and validated semver.
        let host = wide(host);
        let path = wide(path);
        let session = handle(WinHttpOpen(
            w!("Portbar Windows Update"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 4000, 5000, 5000, 8000).map_err(|e| e.to_string())?;
        let connection = handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
        let request = handle(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSetOption(
            Some(request.0.cast_const()),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes()),
        )
        .map_err(|e| e.to_string())?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| e.to_string())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.to_string())?;
        let mut status = 0u32;
        let mut size = 4;
        let mut index = 0;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut size,
            &mut index,
        )
        .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("GitHub returned HTTP {status}"));
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            let mut n = 0;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if out.len() + n as usize > limit {
                return Err("Response exceeded size limit".into());
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        Ok(out)
    }
}
pub fn check() -> Result<Option<Update>, String> {
    let current = version(env!("CARGO_PKG_VERSION")).ok_or("Invalid installed version")?;
    let data = get(
        "api.github.com",
        &format!("/repos/{REPO}/releases?per_page=30"),
        1024 * 1024,
    )?;
    select(&data, current)
}
fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn read_exe(path: &Path) -> Result<Vec<u8>, String> {
    let n = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if n < 1024 || n > MAX_ASSET as u64 {
        return Err("Invalid executable size".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if !bytes.starts_with(b"MZ") {
        return Err("Not a PE executable".into());
    }
    Ok(bytes)
}
fn save_new(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(data).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())
}
fn id() -> String {
    format!(
        "{:x}-{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        std::process::id()
    )
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() < 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}
fn created(h: windows::Win32::Foundation::HANDLE) -> Option<u64> {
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
#[derive(Clone, Debug)]
pub struct Prepared {
    pub id: String,
    pub digest: String,
    pub directory: PathBuf,
    pub parent_pid: u32,
    pub parent_created: u64,
}
pub fn prepare(update: &Update) -> Result<Prepared, String> {
    if !digest_ok(&update.digest)
        || version(update.tag.strip_prefix("windows-v").ok_or("Invalid tag")?)
            != Some(update.version)
    {
        return Err("Invalid release metadata".into());
    }
    let installed = std::env::current_exe().map_err(|e| e.to_string())?;
    if !installed
        .file_name()
        .is_some_and(|p| p.eq_ignore_ascii_case("portbar.exe"))
    {
        return Err("Keep the executable named portbar.exe to use automatic updates.".into());
    }
    let dir = installed
        .parent()
        .ok_or("No installation directory")?
        .to_owned();
    let bytes = get(
        "github.com",
        &format!("/{REPO}/releases/download/{}/{EXE}", update.tag),
        MAX_ASSET,
    )?;
    if bytes.len() != update.size || !bytes.starts_with(b"MZ") || hash(&bytes) != update.digest {
        return Err("Release SHA-256 or size mismatch; nothing was installed.".into());
    }
    let tx = id();
    let candidate = dir.join(format!(".portbar-next-{tx}.exe"));
    let helper = dir.join(format!(".portbar-updater-{tx}.exe"));
    save_new(&candidate, &bytes)?;
    save_new(&helper, &read_exe(&installed)?)?;
    Ok(Prepared {
        id: tx,
        digest: update.digest.clone(),
        directory: dir,
        parent_pid: std::process::id(),
        parent_created: created(unsafe { GetCurrentProcess() })
            .ok_or("Cannot identify original process")?,
    })
}
pub fn launch_helper(p: &Prepared) -> Result<(), String> {
    let helper = p.directory.join(format!(".portbar-updater-{}.exe", p.id));
    Command::new(helper)
        .args([
            "--apply-update",
            &p.id,
            &p.digest,
            &p.parent_pid.to_string(),
            &p.parent_created.to_string(),
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
fn atomic_replace(from: &Path, to: &Path) -> Result<(), String> {
    unsafe {
        let a = from
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let b = to
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        MoveFileExW(
            PCWSTR(a.as_ptr()),
            PCWSTR(b.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| e.to_string())
    }
}
fn install_files(dir: &Path, tx: &str, expected: &str, old_hash: &str) -> Result<PathBuf, String> {
    if !valid_id(tx) || !digest_ok(expected) || !digest_ok(old_hash) {
        return Err("Invalid update transaction".into());
    }
    let target = dir.join("portbar.exe");
    let candidate = dir.join(format!(".portbar-next-{tx}.exe"));
    let backup = dir.join(format!(".portbar-backup-{tx}.exe"));
    let old = read_exe(&target)?;
    if hash(&old) != old_hash {
        return Err("Installed executable changed".into());
    }
    if hash(&read_exe(&candidate)?) != expected {
        return Err("Candidate checksum no longer matches".into());
    }
    save_new(&backup, &old)?;
    atomic_replace(&candidate, &target)?;
    if hash(&read_exe(&target)?) != expected {
        let _ = atomic_replace(&backup, &target);
        return Err("Installed checksum mismatch; backup restored".into());
    }
    Ok(backup)
}
pub fn apply(tx: &str, expected: &str, pid: u32, start: u64) -> Result<(), String> {
    if !valid_id(tx) || !digest_ok(expected) {
        return Err("Invalid updater arguments".into());
    }
    let own = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = format!(".portbar-updater-{tx}.exe");
    if !own
        .file_name()
        .is_some_and(|x| x.eq_ignore_ascii_case(&name))
    {
        return Err("Updater must run from its own staging copy".into());
    }
    let dir = own.parent().ok_or("Missing update directory")?;
    // Safe: never terminate anything. Validate original identity, then wait for its normal exit.
    unsafe {
        if let Ok(h) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        ) {
            if created(h) != Some(start) {
                let _ = CloseHandle(h);
                return Err("Original process identity changed".into());
            }
            let wait = WaitForSingleObject(h, 20000);
            let _ = CloseHandle(h);
            if wait != WAIT_OBJECT_0 {
                return Err("Portbar did not exit; update not installed".into());
            }
        }
    }
    let target = dir.join("portbar.exe");
    let old_hash = hash(&read_exe(&own)?);
    let backup = match install_files(dir, tx, expected, &old_hash) {
        Ok(p) => p,
        Err(e) => {
            if read_exe(&target).is_ok_and(|bytes| hash(&bytes) == old_hash) {
                let _ = Command::new(&target)
                    .arg("--startup")
                    .creation_flags(CREATE_NO_WINDOW.0)
                    .spawn();
            }
            return Err(e);
        }
    };
    match Command::new(&target)
        .arg("--startup")
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
    {
        Ok(mut child) => {
            std::thread::sleep(Duration::from_secs(2));
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                return Ok(());
            }
        }
        Err(_) => {}
    }
    // Replacement did not stay running. Restore the verified prior executable and relaunch it.
    atomic_replace(&backup, &target)?;
    let _ = Command::new(&target)
        .arg("--startup")
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
    Err("Updated process failed to start; previous executable restored.".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_only_selects_this_windows_channel() {
        let json=br#"[{"tag_name":"v99.0.0","draft":false,"prerelease":false,"assets":[]},{"tag_name":"windows-v1.0.1","draft":false,"prerelease":false,"assets":[{"name":"portbar-windows-x64.exe","size":2000,"digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]},{"tag_name":"windows-v3.0.0","draft":false,"prerelease":true,"assets":[] }]"#;
        assert_eq!(select(json, [1, 0, 0]).unwrap().unwrap().version, [1, 0, 1]);
        assert!(select(json, [1, 0, 1]).unwrap().is_none());
    }
    #[test]
    fn verifies_sha_before_replacing_and_keeps_backup() {
        let dir = std::env::temp_dir().join(format!("portbar-updater-test-{}", id()));
        std::fs::create_dir(&dir).unwrap();
        let tx = "abcd-1234";
        let mut old = vec![0u8; 2048];
        old[..2].copy_from_slice(b"MZ");
        let mut new = old.clone();
        new[20] = 1;
        let dest = dir.join("portbar.exe");
        let next = dir.join(format!(".portbar-next-{tx}.exe"));
        save_new(&dest, &old).unwrap();
        save_new(&next, &new).unwrap();
        assert!(install_files(&dir, tx, &"0".repeat(64), &hash(&old)).is_err());
        assert_eq!(hash(&read_exe(&dest).unwrap()), hash(&old));
        let backup = install_files(&dir, tx, &hash(&new), &hash(&old)).unwrap();
        assert_eq!(hash(&read_exe(&dest).unwrap()), hash(&new));
        assert_eq!(hash(&read_exe(&backup).unwrap()), hash(&old));
        let _ = std::fs::remove_file(dest);
        let _ = std::fs::remove_file(backup);
        let _ = std::fs::remove_dir(dir);
    }
}
