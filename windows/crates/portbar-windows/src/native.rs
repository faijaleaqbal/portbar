// Read-only scanner. No debug privilege, injected code, environment reads or process writes.
use portbar_core::{Endpoint, Process};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    mem::size_of,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
};
use windows::{
    core::{s, w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_LISTENER,
            UDP_TABLE_OWNER_PID,
        },
        Security::{EqualSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER},
        System::{
            Diagnostics::{Debug::ReadProcessMemory, ToolHelp::*},
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::*,
        },
        UI::Shell::CommandLineToArgvW,
    },
};
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn ft(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}
fn utf16(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}
fn beport(word: u32) -> u16 {
    u16::from_be(word as u16)
}
fn endpoints() -> Result<BTreeMap<u32, Vec<Endpoint>>, String> {
    let mut out: BTreeMap<u32, Vec<Endpoint>> = BTreeMap::new();
    for (ipv6, udp, row_size) in [
        (false, false, 6usize),
        (true, false, 14),
        (false, true, 3),
        (true, true, 7),
    ] {
        let af = if ipv6 { 23 } else { 2 };
        let mut size = 0;
        let mut buf = Vec::<u32>::new();
        for _ in 0..4 {
            let ptr = if buf.is_empty() {
                None
            } else {
                Some(buf.as_mut_ptr().cast())
            };
            let result = unsafe {
                if udp {
                    GetExtendedUdpTable(ptr, &mut size, false, af, UDP_TABLE_OWNER_PID, 0)
                } else {
                    GetExtendedTcpTable(ptr, &mut size, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0)
                }
            };
            if result == 122 && size <= 64 * 1024 * 1024 {
                buf.resize((size as usize + 3) / 4, 0);
                continue;
            }
            if result != 0 {
                return Err(format!(
                    "IP Helper table (IPv6={ipv6}, UDP={udp}) error {result}"
                ));
            }
            if buf.is_empty() {
                break;
            }
            let count = buf[0] as usize;
            if count > buf.len().saturating_sub(1) / row_size {
                return Err("Truncated IP Helper table".into());
            }
            for r in buf[1..1 + count * row_size].chunks_exact(row_size) {
                let (pid, port, addr) = if ipv6 {
                    let mut a = [0; 16];
                    for (i, w) in r[..4].iter().enumerate() {
                        a[i * 4..i * 4 + 4].copy_from_slice(&w.to_ne_bytes())
                    }
                    if !udp && r[12] != 2 {
                        continue;
                    }
                    let mut address = Ipv6Addr::from(a).to_string();
                    if r[4] != 0 {
                        address = format!("{}%{}", address, r[4])
                    }
                    (r[row_size - 1], beport(r[5]), address)
                } else {
                    if !udp && r[0] != 2 {
                        continue;
                    }
                    let offset = if udp { 0 } else { 1 };
                    (
                        r[row_size - 1],
                        beport(r[offset + 1]),
                        Ipv4Addr::from(r[offset].to_ne_bytes()).to_string(),
                    )
                };
                if port != 0 {
                    out.entry(pid).or_default().push(Endpoint {
                        protocol: if udp { "UDP" } else { "TCP" }.into(),
                        address: addr,
                        port,
                    });
                }
            }
            break;
        }
    }
    for v in out.values_mut() {
        v.sort();
        v.dedup()
    }
    Ok(out)
}
unsafe fn token_data(h: HANDLE) -> Option<Vec<usize>> {
    let mut token = HANDLE::default();
    OpenProcessToken(h, TOKEN_QUERY, &mut token).ok()?;
    let token = Handle(token);
    let mut size = 0;
    let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
    if size == 0 || size > 65536 {
        return None;
    }
    let mut buf = vec![0usize; (size as usize + size_of::<usize>() - 1) / size_of::<usize>()];
    GetTokenInformation(
        token.0,
        TokenUser,
        Some(buf.as_mut_ptr().cast()),
        size,
        &mut size,
    )
    .ok()?;
    Some(buf)
}
unsafe fn same_user(a: &[usize], b: &[usize]) -> bool {
    let a = &*(a.as_ptr().cast::<TOKEN_USER>());
    let b = &*(b.as_ptr().cast::<TOKEN_USER>());
    EqualSid(a.User.Sid, b.User.Sid).is_ok()
}
// Query only bounded process-parameter fields. Windows' internal offsets may change;
// missing/invalid fields remain absent. Supports x64 and WOW64 processes from x64.
type Query = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
unsafe fn query_api() -> Option<Query> {
    let module = GetModuleHandleW(w!("ntdll.dll")).ok()?;
    let f = GetProcAddress(module, s!("NtQueryInformationProcess"))?;
    Some(std::mem::transmute::<
        unsafe extern "system" fn() -> isize,
        Query,
    >(f))
}
unsafe fn read(h: HANDLE, address: u64, len: usize) -> Option<Vec<u8>> {
    if address < 0x10000 || address.checked_add(len as u64).is_none() || len == 0 || len > 65536 {
        return None;
    }
    let mut buf = vec![0; len];
    let mut got = 0;
    ReadProcessMemory(
        h,
        address as *const c_void,
        buf.as_mut_ptr().cast(),
        len,
        Some(&mut got),
    )
    .ok()?;
    (got == len).then_some(buf)
}
fn ptr_word(v: &[u8], offset: usize, wow: bool) -> Option<u64> {
    if wow {
        Some(u32::from_le_bytes(v.get(offset..offset + 4)?.try_into().ok()?) as u64)
    } else {
        Some(u64::from_le_bytes(
            v.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
}
unsafe fn unicode(h: HANDLE, params: &[u8], offset: usize, wow: bool) -> Option<String> {
    let len = u16::from_le_bytes(params.get(offset..offset + 2)?.try_into().ok()?) as usize;
    let max = u16::from_le_bytes(params.get(offset + 2..offset + 4)?.try_into().ok()?) as usize;
    if len == 0 {
        return Some(String::new());
    }
    if len % 2 != 0 || len > max || len > 32768 {
        return None;
    }
    let address = ptr_word(params, offset + if wow { 4 } else { 8 }, wow)?;
    let bytes = read(h, address, len)?;
    let ws: Vec<_> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    String::from_utf16(&ws).ok().filter(|s| !s.contains('\0'))
}
unsafe fn parameters(pid: u32, expected: u64, query: Query) -> Option<(Option<PathBuf>, String)> {
    let h = Handle(
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .ok()?,
    );
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u).ok()?;
    if ft(c) != expected {
        return None;
    }
    let mut wow_peb = 0usize;
    let mut returned = 0;
    if query(
        h.0,
        26,
        (&mut wow_peb as *mut usize).cast(),
        size_of::<usize>() as u32,
        &mut returned,
    ) < 0
    {
        return None;
    }
    let wow = wow_peb != 0;
    let peb = if wow {
        wow_peb as u64
    } else {
        let mut basic = [0usize; 6];
        if query(
            h.0,
            0,
            basic.as_mut_ptr().cast(),
            size_of::<[usize; 6]>() as u32,
            &mut returned,
        ) < 0
        {
            return None;
        }
        basic[1] as u64
    };
    let p_offset = if wow { 0x10 } else { 0x20 };
    let header = read(h.0, peb, p_offset + if wow { 4 } else { 8 })?;
    let addr = ptr_word(&header, p_offset, wow)?;
    let params = read(h.0, addr, if wow { 0x48 } else { 0x80 })?;
    let cwd = unicode(h.0, &params, if wow { 0x24 } else { 0x38 }, wow)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let command = unicode(h.0, &params, if wow { 0x40 } else { 0x70 }, wow).unwrap_or_default();
    Some((cwd, command))
}
unsafe fn argv(command: &str) -> Vec<String> {
    if command.is_empty() {
        return vec![];
    }
    let s: Vec<_> = command.encode_utf16().chain(Some(0)).collect();
    let mut n = 0;
    let a = CommandLineToArgvW(PCWSTR(s.as_ptr()), &mut n);
    if a.is_null() {
        return vec![];
    }
    let values = if (0..=16384).contains(&n) {
        std::slice::from_raw_parts(a, n as usize)
            .iter()
            .filter_map(|p| p.to_string().ok())
            .collect()
    } else {
        vec![]
    };
    let _ = LocalFree(HLOCAL(a.cast()));
    values
}
#[derive(Default)]
pub struct Scanner {
    cache: HashMap<
        (u32, u64),
        (
            String,
            String,
            Vec<String>,
            Option<PathBuf>,
            Option<String>,
            bool,
        ),
    >,
}
impl Scanner {
    pub fn scan(&mut self) -> Result<Vec<Process>, String> {
        unsafe {
            let mut ports = endpoints()?;
            let own = token_data(GetCurrentProcess());
            let query = query_api();
            let snapshot =
                Handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|e| e.to_string())?);
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            Process32FirstW(snapshot.0, &mut entry).map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            let mut alive = std::collections::HashSet::new();
            loop {
                let pid = entry.th32ProcessID;
                let mut p = Process {
                    pid,
                    parent: entry.th32ParentProcessID,
                    name: utf16(&entry.szExeFile),
                    endpoints: ports.remove(&pid).unwrap_or_default(),
                    ..Default::default()
                };
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let h = Handle(h);
                    let (mut c, mut e, mut k, mut u) = (
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                    );
                    if GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u).is_ok() {
                        p.start_100ns = Some(ft(c));
                        p.cpu_100ns = Some(ft(k).saturating_add(ft(u)));
                        let key = (pid, ft(c));
                        alive.insert(key);
                        let metadata = self.cache.entry(key).or_insert_with(|| {
                            let mut buffer = vec![0u16; 32768];
                            let mut len = buffer.len() as u32;
                            let exe = if QueryFullProcessImageNameW(
                                h.0,
                                PROCESS_NAME_FORMAT(0),
                                PWSTR(buffer.as_mut_ptr()),
                                &mut len,
                            )
                            .is_ok()
                            {
                                String::from_utf16_lossy(&buffer[..len as usize])
                            } else {
                                String::new()
                            };
                            let current = own
                                .as_ref()
                                .zip(token_data(h.0))
                                .is_some_and(|(a, b)| same_user(a, &b));
                            let (cwd, cmd) = if current {
                                query
                                    .and_then(|q| parameters(pid, key.1, q))
                                    .unwrap_or_default()
                            } else {
                                Default::default()
                            };
                            let args = argv(&cmd);
                            let owner = if current {
                                std::env::var("USERNAME").ok().map(|u| {
                                    format!(
                                        "{}\\{}",
                                        std::env::var("USERDOMAIN").unwrap_or_default(),
                                        u
                                    )
                                })
                            } else {
                                None
                            };
                            (exe, cmd, args, cwd, owner, current)
                        });
                        p.executable = metadata.0.clone();
                        p.command = metadata.1.clone();
                        p.args = metadata.2.clone();
                        p.cwd = metadata.3.clone();
                        p.owner = metadata.4.clone();
                        p.accessible = metadata.5;
                        let mut mem = PROCESS_MEMORY_COUNTERS {
                            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                            ..Default::default()
                        };
                        if GetProcessMemoryInfo(
                            h.0,
                            &mut mem,
                            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                        )
                        .is_ok()
                        {
                            p.memory = Some(mem.WorkingSetSize as u64);
                        }
                    }
                }
                out.push(p);
                if Process32NextW(snapshot.0, &mut entry).is_err() {
                    break;
                }
            }
            for (pid, endpoints) in ports {
                out.push(Process {
                    pid,
                    name: "Unavailable process".into(),
                    endpoints,
                    ..Default::default()
                })
            }
            self.cache.retain(|k, _| alive.contains(k));
            Ok(out)
        }
    }
}
