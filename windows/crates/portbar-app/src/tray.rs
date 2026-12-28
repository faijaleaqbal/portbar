// Native Windows panel. All scanning and process control happen off the UI
// thread; the only cross-thread data are bounded immutable snapshots.
use portbar_core::{fold, Service};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, FILETIME, HINSTANCE, HWND, LPARAM,
            LRESULT, POINT, RECT, SYSTEMTIME, WPARAM,
        },
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND},
            Gdi::{
                BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
                MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
            },
        },
        System::{
            Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE},
            LibraryLoader::GetModuleHandleW,
            Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
            Threading::CreateMutexW,
            Time::FileTimeToSystemTime,
        },
        UI::{
            HiDpi::{
                GetDpiForWindow, SetProcessDpiAwarenessContext,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            Shell::{
                ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
                NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
            },
            WindowsAndMessaging::*,
        },
    },
};
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW: u32 = WM_APP + 2;
const WM_UPDATE: u32 = WM_APP + 3;
const WM_ACTION_RESULT: u32 = WM_APP + 4;
const CLASS: PCWSTR = w!("Portbar.Native.Window");
type Key = (u32, u64);
fn key(s: &Service) -> Key {
    (s.root.pid, s.root.start_100ns.unwrap_or(0))
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}
fn color(x: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((x >> 16) & 255) as f32 / 255.,
        g: ((x >> 8) & 255) as f32 / 255.,
        b: (x & 255) as f32 / 255.,
        a: 1.,
    }
}
fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    } else {
        s.to_owned()
    }
}
#[derive(Clone, Default)]
struct Snapshot {
    services: Arc<Vec<Service>>,
    history: Arc<BTreeMap<Key, VecDeque<f32>>>,
    error: Option<String>,
    action: Option<String>,
    ready: bool,
}
#[derive(Clone, Copy)]
struct Theme {
    bg: u32,
    card: u32,
    hover: u32,
    ink: u32,
    muted: u32,
    subtle: u32,
    accent: u32,
    amber: u32,
    divider: u32,
}
fn theme() -> Theme {
    let mut light = 0u32;
    let mut len = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut light as *mut u32).cast()),
            Some(&mut len),
        );
    }
    if light != 0 {
        Theme {
            bg: 0xf5f7fa,
            card: 0xffffff,
            hover: 0xe4edf2,
            ink: 0x172332,
            muted: 0x546374,
            subtle: 0x78899a,
            accent: 0x007f6c,
            amber: 0xb06606,
            divider: 0xdce5ed,
        }
    } else {
        Theme {
            bg: 0x151c27,
            card: 0x202a38,
            hover: 0x2b3a49,
            ink: 0xf0f5fc,
            muted: 0xa2b0c2,
            subtle: 0x7b8da1,
            accent: 0x68eac0,
            amber: 0xf8b561,
            divider: 0x303d4b,
        }
    }
}
struct Renderer {
    target: ID2D1HwndRenderTarget,
    normal: IDWriteTextFormat,
    small: IDWriteTextFormat,
    title: IDWriteTextFormat,
    section: IDWriteTextFormat,
    width: f32,
    height: f32,
}
impl Renderer {
    unsafe fn new(hwnd: HWND) -> windows::core::Result<Self> {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc)?;
        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let scale = dpi / 96.;
        let wpx = (rc.right - rc.left).max(1);
        let hpx = (rc.bottom - rc.top).max(1);
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let target = factory.CreateHwndRenderTarget(
            &D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            },
            &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: wpx as u32,
                    height: hpx as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            },
        )?;
        let fmt =
            |size: f32, weight: DWRITE_FONT_WEIGHT| -> windows::core::Result<IDWriteTextFormat> {
                let f = write.CreateTextFormat(
                    w!("Segoe UI Variable"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                Ok(f)
            };
        Ok(Self {
            target,
            normal: fmt(14., DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            small: fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL)?,
            title: fmt(20., DWRITE_FONT_WEIGHT_BOLD)?,
            section: fmt(12., DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            width: wpx as f32 / scale,
            height: hpx as f32 / scale,
        })
    }
    unsafe fn txt(&self, s: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, c: u32) {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        if let Ok(b) = self.target.CreateSolidColorBrush(&color(c), None) {
            let buf: Vec<_> = s.encode_utf16().collect();
            self.target.DrawText(
                &buf,
                fmt,
                &r,
                &b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        }
    }
    unsafe fn box_round(&self, r: D2D_RECT_F, radius: f32, c: u32) {
        if let Ok(b) = self.target.CreateSolidColorBrush(&color(c), None) {
            self.target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &b,
            )
        }
    }
    unsafe fn dot(&self, x: f32, y: f32, r: f32, c: u32) {
        if let Ok(b) = self.target.CreateSolidColorBrush(&color(c), None) {
            self.target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x, y },
                    radiusX: r,
                    radiusY: r,
                },
                &b,
            )
        }
    }
    unsafe fn line(&self, x: f32, y: f32, x2: f32, y2: f32, c: u32, width: f32) {
        if let Ok(b) = self.target.CreateSolidColorBrush(&color(c), None) {
            self.target.DrawLine(
                D2D_POINT_2F { x, y },
                D2D_POINT_2F { x: x2, y: y2 },
                &b,
                width,
                None,
            );
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Click {
    Service(Key),
    Details(Key),
    Back,
    Open(Key),
    Stop(Key),
    Force(Key),
    Quit,
}
struct Hit {
    r: D2D_RECT_F,
    click: Click,
}
impl Hit {
    fn has(&self, x: f32, y: f32) -> bool {
        x >= self.r.left && x <= self.r.right && y >= self.r.top && y <= self.r.bottom
    }
}
struct State {
    shared: Arc<Mutex<Snapshot>>,
    running: Arc<AtomicBool>,
    renderer: Option<Renderer>,
    detail: Option<Key>,
    scroll: f32,
    limit: f32,
    hits: Vec<Hit>,
    hover: Option<Click>,
    icon: NOTIFYICONDATAW,
    taskbar_created: u32,
    opened: bool,
    modal: bool,
}
thread_local! {static STATE:RefCell<Option<State>>=const{RefCell::new(None)};}
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|slot| {
        let mut s = slot.try_borrow_mut().ok()?;
        s.as_mut().map(f)
    })
}
fn snap(s: &State) -> Snapshot {
    s.shared.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn service(s: &State, k: Key) -> Option<Service> {
    snap(s).services.iter().find(|x| key(x) == k).cloned()
}
fn uptime(st: Option<u64>) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + 11644473600;
    let sec = st.map(|x| now.saturating_sub(x / 10_000_000)).unwrap_or(0);
    if st.is_none() {
        "—".into()
    } else if sec >= 86400 {
        format!("{}d {}h", sec / 86400, sec / 3600 % 24)
    } else if sec >= 3600 {
        format!("{}h {}m", sec / 3600, sec / 60 % 60)
    } else {
        format!("{}m {}s", sec / 60, sec % 60)
    }
}
fn start_utc(st: Option<u64>) -> String {
    if let Some(t) = st {
        let f = FILETIME {
            dwLowDateTime: t as u32,
            dwHighDateTime: (t >> 32) as u32,
        };
        let mut s = SYSTEMTIME::default();
        if unsafe { FileTimeToSystemTime(&f, &mut s) }.is_ok() {
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                s.wYear, s.wMonth, s.wDay, s.wHour, s.wMinute, s.wSecond
            );
        }
    }
    "Unavailable".into()
}
fn url(s: &Service) -> Option<String> {
    let ep = s.endpoints.iter().find(|p| p.protocol == "TCP")?;
    if !s.kind.http {
        return None;
    }
    let addr = if ep.address == "::" || ep.address == "::1" {
        "[::1]"
    } else {
        "localhost"
    };
    Some(format!("http://{addr}:{}", ep.port))
}
fn local_only(a: &str) -> bool {
    a.starts_with("127.") || a == "::1" || a.starts_with("::ffff:127.")
}
unsafe fn paint(hwnd: HWND, state: &mut State) -> windows::core::Result<()> {
    if state.renderer.is_none() {
        state.renderer = Some(Renderer::new(hwnd)?);
    }
    let snapshot = snap(state);
    let r = state.renderer.as_ref().unwrap();
    let th = theme();
    let (w, h) = (r.width, r.height);
    let footer = h - 42.;
    let target = &r.target;
    target.BeginDraw();
    target.Clear(Some(&color(th.bg)));
    state.hits.clear();
    // Compact title and four-dot brand mark.
    r.box_round(rect(14., 12., 50., 48.), 9., th.card);
    for (x, y, c) in [
        (25., 23., th.ink),
        (39., 23., th.accent),
        (25., 37., th.accent),
        (39., 37., th.ink),
    ] {
        r.dot(x, y, 4.5, c);
    }
    r.txt("Portbar", &r.title, rect(60., 9., w - 120., 38.), th.ink);
    r.txt(
        "DEVELOPMENT SERVICES",
        &r.small,
        rect(60., 34., w - 98., 51.),
        th.subtle,
    );
    r.box_round(rect(w - 93., 14., w - 14., 42.), 8., th.card);
    r.txt(
        &format!("{} live", snapshot.services.len()),
        &r.section,
        rect(w - 83., 14., w - 15., 42.),
        th.accent,
    );
    r.line(14., 59., w - 14., 59., th.divider, 1.);
    // Clip scrolling content to the viewport, keeping the footer and header fixed.
    let top = 67.;
    target.PushAxisAlignedClip(&rect(0., top, w, footer), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    let mut y = top - state.scroll;
    if let Some(k) = state.detail {
        if let Some(s) = snapshot.services.iter().find(|x| key(x) == k) {
            let back = rect(14., y, w - 14., y + 31.);
            r.txt("‹  All services", &r.normal, back, th.accent);
            state.hits.push(Hit {
                r: back,
                click: Click::Back,
            });
            y += 37.;
            r.txt(
                &s.kind.name,
                &r.title,
                rect(16., y, w - 16., y + 31.),
                th.ink,
            );
            y += 34.;
            let endpoint = s
                .endpoints
                .iter()
                .map(|p| format!("{} {}:{}", p.protocol, p.address, p.port))
                .collect::<Vec<_>>()
                .join("  |  ");
            let exposure = if s.endpoints.is_empty() {
                "No bound endpoint"
            } else if s.endpoints.iter().all(|p| local_only(&p.address)) {
                "Local only"
            } else {
                "LAN / bound interface"
            };
            let first = s.launchers.first();
            let fields = [
                (
                    "STATUS",
                    if s.detached {
                        "Detached".to_owned()
                    } else {
                        "Running".to_owned()
                    },
                ),
                (
                    "ENDPOINTS",
                    if endpoint.is_empty() {
                        "—".into()
                    } else {
                        endpoint
                    },
                ),
                ("EXPOSURE", exposure.to_owned()),
                (
                    "PID",
                    format!("{} · {} process(es)", s.root.pid, s.members.len()),
                ),
                (
                    "OWNER",
                    s.root.owner.clone().unwrap_or_else(|| "Unavailable".into()),
                ),
                ("STARTED", start_utc(s.root.start_100ns)),
                ("UPTIME", uptime(s.root.start_100ns)),
                (
                    "CPU / MEMORY",
                    format!(
                        "{:.1}% CPU · {:.1} MiB RSS",
                        s.cpu_percent,
                        s.memory as f64 / 1048576.
                    ),
                ),
                (
                    "LAUNCHER",
                    first
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| "Not identified".into()),
                ),
                (
                    "LAUNCHER COMMAND",
                    first
                        .map(|p| p.command.clone())
                        .unwrap_or_else(|| "Unavailable".into()),
                ),
                (
                    "COMMAND",
                    if s.root.command.is_empty() {
                        "Unavailable".into()
                    } else {
                        s.root.command.clone()
                    },
                ),
                (
                    "WORKING DIRECTORY",
                    s.root
                        .cwd
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Unavailable".into()),
                ),
                (
                    "REPOSITORY",
                    s.location
                        .as_ref()
                        .map(|l| l.repo.display().to_string())
                        .unwrap_or_else(|| "Other".into()),
                ),
                (
                    "WORKTREE",
                    s.location
                        .as_ref()
                        .map(|l| l.worktree.display().to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "BRANCH",
                    s.location
                        .as_ref()
                        .map(|l| l.branch.clone())
                        .unwrap_or_else(|| "—".into()),
                ),
                ("URL", url(s).unwrap_or_else(|| "—".into())),
            ];
            for (label, value) in fields {
                r.txt(label, &r.small, rect(16., y, w - 16., y + 18.), th.subtle);
                y += 18.;
                let chars: Vec<char> = value.chars().collect();
                let max = ((w - 34.) / 7.2).max(20.) as usize;
                for slice in chars.chunks(max) {
                    let line = slice.iter().collect::<String>();
                    r.txt(&line, &r.section, rect(16., y, w - 16., y + 19.), th.ink);
                    y += 20.;
                }
                if chars.is_empty() {
                    y += 20.
                }
                y += 6.;
            }
            let buttons = [
                ("Open localhost", Click::Open(k)),
                ("Stop service", Click::Stop(k)),
                ("Force stop", Click::Force(k)),
            ];
            for (label, action) in buttons {
                if (action == Click::Open(k) && url(s).is_none())
                    || (matches!(action, Click::Stop(_) | Click::Force(_))
                        && !crate::control::allowed(s))
                {
                    continue;
                }
                let b = rect(14., y, w - 14., y + 34.);
                r.box_round(b, 8., th.card);
                r.txt(
                    label,
                    &r.normal,
                    rect(25., y, w - 16., y + 34.),
                    if matches!(action, Click::Open(_)) {
                        th.accent
                    } else {
                        th.amber
                    },
                );
                state.hits.push(Hit {
                    r: b,
                    click: action,
                });
                y += 40.;
            }
        } else {
            state.detail = None;
            state.scroll = 0.;
        }
    } else {
        if !snapshot.ready {
            r.txt(
                "Scanning Windows processes…",
                &r.normal,
                rect(18., y, w - 14., y + 30.),
                th.muted,
            );
            y += 34.
        }
        if let Some(e) = &snapshot.error {
            r.txt(
                &truncate(&format!("Scan unavailable: {e}"), 58),
                &r.normal,
                rect(16., y, w - 16., y + 32.),
                th.amber,
            );
            y += 40.;
        }
        if snapshot.ready && snapshot.services.is_empty() {
            r.txt(
                "No development services found.",
                &r.normal,
                rect(18., y, w - 12., y + 36.),
                th.muted,
            );
            y += 38.;
        }
        let mut last_project = String::new();
        let mut last_worktree = String::new();
        for service in snapshot.services.iter() {
            let (proj, work, branch, name) = if let Some(l) = &service.location {
                (
                    l.repo.display().to_string(),
                    l.worktree.display().to_string(),
                    l.branch.clone(),
                    l.repo
                        .file_name()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|| "Project".into()),
                )
            } else {
                ("Other".into(), String::new(), String::new(), "Other".into())
            };
            if proj != last_project {
                r.txt(
                    &truncate(&name, 43),
                    &r.section,
                    rect(18., y, w - 18., y + 25.),
                    th.muted,
                );
                y += 25.;
                last_project = proj;
                last_worktree.clear();
            }
            if work != last_worktree && !work.is_empty() {
                r.txt(
                    &format!("  ↳ {}", truncate(&branch, 45)),
                    &r.small,
                    rect(19., y, w - 18., y + 20.),
                    th.subtle,
                );
                y += 20.;
                last_worktree = work;
            }
            let k = key(service);
            let row = rect(14., y, w - 14., y + 57.);
            if row.bottom >= top && row.top <= footer {
                r.box_round(
                    row,
                    9.,
                    if state.hover == Some(Click::Service(k))
                        || state.hover == Some(Click::Details(k))
                    {
                        th.hover
                    } else {
                        th.card
                    },
                );
                r.dot(
                    28.,
                    y + 18.,
                    4.,
                    if service.detached {
                        th.amber
                    } else {
                        th.accent
                    },
                );
                let label = truncate(&service.kind.name, 23);
                r.txt(
                    &label,
                    &r.normal,
                    rect(40., y + 4., w - 125., y + 31.),
                    th.ink,
                );
                let ports = service
                    .endpoints
                    .iter()
                    .filter(|p| p.protocol == "TCP")
                    .map(|p| p.port)
                    .collect::<std::collections::BTreeSet<_>>();
                let port = ports
                    .iter()
                    .next()
                    .map(|p| format!(":{p}"))
                    .unwrap_or_else(|| "—".into());
                r.box_round(rect(w - 114., y + 8., w - 48., y + 29.), 5., th.bg);
                r.txt(
                    &port,
                    &r.section,
                    rect(w - 108., y + 8., w - 48., y + 29.),
                    th.accent,
                );
                r.txt(
                    "›",
                    &r.title,
                    rect(w - 39., y + 3., w - 16., y + 34.),
                    th.muted,
                );
                let stats = format!(
                    "{:.0}% CPU  ·  {:.1} MB  ·  {}",
                    service.cpu_percent,
                    service.memory as f64 / 1_048_576.,
                    uptime(service.root.start_100ns)
                );
                r.txt(
                    &stats,
                    &r.small,
                    rect(40., y + 32., w - 75., y + 52.),
                    th.muted,
                );
                if let Some(hist) = snapshot.history.get(&k) {
                    if hist.len() > 1 {
                        let mx = hist.iter().copied().fold(20f32, f32::max).max(20.);
                        let step = 42. / (hist.len() - 1) as f32;
                        for (i, (a, b)) in hist.iter().zip(hist.iter().skip(1)).enumerate() {
                            r.line(
                                w - 63. + step * i as f32,
                                y + 49. - 12. * a / mx,
                                w - 63. + step * (i + 1) as f32,
                                y + 49. - 12. * b / mx,
                                th.accent,
                                1.,
                            );
                        }
                    }
                }
                state.hits.push(Hit {
                    r: rect(14., y, w - 46., y + 57.),
                    click: Click::Service(k),
                });
                state.hits.push(Hit {
                    r: rect(w - 46., y, w - 14., y + 57.),
                    click: Click::Details(k),
                });
            }
            y += 63.;
        }
    }
    target.PopAxisAlignedClip();
    state.limit = (y + state.scroll - footer + 8.).max(0.);
    state.scroll = state.scroll.clamp(0., state.limit);
    // Fixed footer, subtle scroll thumb & actionable quit.
    r.line(14., footer, w - 14., footer, th.divider, 1.);
    let msg = snapshot
        .action
        .as_deref()
        .unwrap_or("Refreshes every 2s  •  Local only");
    r.txt(
        &truncate(msg, 47),
        &r.small,
        rect(16., footer + 2., w - 66., h - 2.),
        th.muted,
    );
    let quit = rect(w - 62., footer + 5., w - 12., h - 7.);
    r.box_round(quit, 6., th.card);
    r.txt(
        "Quit",
        &r.section,
        rect(w - 52., footer + 5., w - 12., h - 7.),
        th.muted,
    );
    state.hits.push(Hit {
        r: quit,
        click: Click::Quit,
    });
    if state.limit > 0. {
        let t = state.scroll / state.limit;
        let track = footer - top;
        let thumb = (track * track / (track + state.limit)).max(20.);
        let a = top + (track - thumb) * t;
        r.box_round(rect(w - 5., a, w - 2., a + thumb), 1.5, th.divider);
    }
    target.EndDraw(None, None)
}
unsafe fn notify(hwnd: HWND, state: &mut State) {
    state.icon.hWnd = hwnd;
    let count = snap(state).services.len();
    let label = wide(&format!("Portbar — {count} running services"));
    state.icon.szTip = [0; 128];
    let n = label.len().min(128);
    state.icon.szTip[..n].copy_from_slice(&label[..n]);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &state.icon);
}
unsafe fn position(hwnd: HWND) {
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
        let w = (410. * dpi) as i32;
        let h = ((590. * dpi) as i32).min(info.rcWork.bottom - info.rcWork.top - 20);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            info.rcWork.right - w - 12,
            info.rcWork.bottom - h - 12,
            w,
            h,
            SWP_NOACTIVATE,
        );
    }
}
unsafe fn show(hwnd: HWND) {
    position(hwnd);
    with_state(|s| {
        s.opened = true;
        s.renderer = None;
    });
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = InvalidateRect(hwnd, None, false);
}
unsafe fn hide(hwnd: HWND) {
    with_state(|s| {
        s.opened = false;
        s.renderer = None;
    });
    let _ = ShowWindow(hwnd, SW_HIDE);
}
fn mouse(l: LPARAM, dpi: f32) -> (f32, f32) {
    let x = (l.0 as u16 as i16) as f32;
    let y = ((l.0 >> 16) as u16 as i16) as f32;
    (x * 96. / dpi, y * 96. / dpi)
}
fn hit(s: &State, x: f32, y: f32) -> Option<Click> {
    let content_bottom = s.renderer.as_ref().map(|r| r.height - 42.).unwrap_or(0.);
    s.hits
        .iter()
        .rev()
        .find(|h| (h.click == Click::Quit || (y >= 67. && y <= content_bottom)) && h.has(x, y))
        .map(|h| h.click)
}
unsafe fn context(hwnd: HWND, k: Option<Key>) {
    with_state(|s| s.modal = true);
    let selection = if let Some(k) = k {
        with_state(|s| service(s, k)).flatten()
    } else {
        None
    };
    let menu = match CreatePopupMenu() {
        Ok(m) => m,
        Err(_) => {
            with_state(|s| s.modal = false);
            return;
        }
    };
    if let Some(ref s) = selection {
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open localhost"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Service details"));
        if crate::control::allowed(s) {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, 3, w!("Stop service"));
            let _ = AppendMenuW(menu, MF_STRING, 4, w!("Force stop"));
        }
    } else {
        let _ = AppendMenuW(menu, MF_STRING, 5, w!("Open Portbar"));
        let _ = AppendMenuW(menu, MF_STRING, 6, w!("Quit"));
    }
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd);
    let command = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        p.x,
        p.y,
        0,
        hwnd,
        None,
    )
    .0;
    let _ = DestroyMenu(menu);
    with_state(|s| s.modal = false);
    if let Some(s) = selection {
        let k = key(&s);
        match command {
            1 => action(hwnd, Click::Open(k)),
            2 => action(hwnd, Click::Details(k)),
            3 => action(hwnd, Click::Stop(k)),
            4 => action(hwnd, Click::Force(k)),
            _ => {}
        }
    } else {
        match command {
            5 => show(hwnd),
            6 => {
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}
unsafe fn action(hwnd: HWND, c: Click) {
    match c {
        Click::Quit => {
            let _ = DestroyWindow(hwnd);
        }
        Click::Back => {
            with_state(|s| {
                s.detail = None;
                s.scroll = 0.;
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        Click::Details(k) => {
            with_state(|s| {
                s.detail = Some(k);
                s.scroll = 0.;
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        Click::Service(k) | Click::Open(k) => {
            if let Some(s) = with_state(|s| service(s, k)).flatten() {
                if let Some(u) = url(&s) {
                    let ws = wide(&u);
                    let _ = ShellExecuteW(
                        hwnd,
                        w!("open"),
                        PCWSTR(ws.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                } else {
                    action(hwnd, Click::Details(k));
                }
            }
        }
        Click::Stop(k) | Click::Force(k) => {
            let Some(s) = with_state(|s| service(s, k)).flatten() else {
                return;
            };
            if !crate::control::allowed(&s) {
                return;
            }
            let force = c == Click::Force(k);
            let prompt = wide(&format!(
                "{} {} (PID {}) and its verified service members?\n{}\n\nThis may interrupt work.",
                if force { "Force stop" } else { "Stop" },
                s.kind.name,
                s.root.pid,
                if force {
                    "Processes will terminate immediately."
                } else {
                    "Portbar sends window-close requests if available, waits 3 seconds, then terminates remaining members. It never broadcasts Ctrl-C to unrelated consoles."
                }
            ));
            with_state(|x| x.modal = true);
            let yes = MessageBoxW(
                hwnd,
                PCWSTR(prompt.as_ptr()),
                w!("Confirm process stop"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES;
            with_state(|x| x.modal = false);
            if yes {
                let shared = with_state(|x| x.shared.clone()).unwrap();
                let id = hwnd.0 as usize;
                {
                    shared.lock().unwrap_or_else(|e| e.into_inner()).action =
                        Some("Stopping verified service…".into());
                }
                thread::spawn(move || {
                    let result = crate::control::stop(s, force).unwrap_or_else(|e| e);
                    shared.lock().unwrap_or_else(|e| e.into_inner()).action = Some(result);
                    let _ =
                        PostMessageW(HWND(id as *mut _), WM_ACTION_RESULT, WPARAM(0), LPARAM(0));
                });
            }
        }
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            with_state(|s| {
                if let Err(e) = paint(hwnd, s) {
                    s.renderer = None;
                    s.shared.lock().unwrap_or_else(|x| x.into_inner()).error =
                        Some(format!("Graphics error: {e}"));
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SHOW => {
            show(hwnd);
            LRESULT(0)
        }
        WM_TRAY => {
            match l.0 as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    let opened = with_state(|s| s.opened).unwrap_or(false);
                    if opened {
                        hide(hwnd)
                    } else {
                        show(hwnd)
                    }
                }
                WM_RBUTTONUP => context(hwnd, None),
                _ => {}
            }
            LRESULT(0)
        }
        WM_UPDATE | WM_ACTION_RESULT => {
            with_state(|s| {
                notify(hwnd, s);
                if s.opened {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            });
            LRESULT(0)
        }
        WM_SIZE => {
            with_state(|s| s.renderer = None);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            with_state(|s| s.renderer = None);
            if l.0 != 0 {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            with_state(|s| s.renderer = None);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x, y) = mouse(l, dpi);
            with_state(|s| {
                let n = hit(s, x, y);
                if s.hover != n {
                    s.hover = n;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 >> 16) as u16 as i16) as f32;
            with_state(|s| {
                s.scroll = (s.scroll - delta / 120. * 70.).clamp(0., s.limit);
                let _ = InvalidateRect(hwnd, None, false);
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse(l, GetDpiForWindow(hwnd).max(96) as f32);
            if let Some(c) = with_state(|s| hit(s, x, y)).flatten() {
                action(hwnd, c);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = mouse(l, GetDpiForWindow(hwnd).max(96) as f32);
            let k = with_state(|s| match hit(s, x, y) {
                Some(Click::Service(k) | Click::Details(k)) => Some(k),
                _ => None,
            })
            .flatten();
            if k.is_some() {
                context(hwnd, k);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if w.0 == 27 {
                hide(hwnd)
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let inactive = (w.0 & 0xffff) == 0;
            let allow = with_state(|s| !s.modal && s.opened).unwrap_or(false);
            if inactive && allow {
                hide(hwnd)
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            with_state(|s| {
                s.running.store(false, Ordering::Release);
                let _ = Shell_NotifyIconW(NIM_DELETE, &s.icon);
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if with_state(|s| s.taskbar_created == msg).unwrap_or(false) {
                with_state(|s| {
                    let _ = Shell_NotifyIconW(NIM_ADD, &s.icon);
                });
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, w, l)
            }
        }
    }
}
fn worker(shared: Arc<Mutex<Snapshot>>, running: Arc<AtomicBool>, hwnd: usize) {
    let mut scanner = portbar_windows::Scanner::default();
    let mut prior = BTreeMap::new();
    let mut last = Instant::now();
    let mut history: BTreeMap<Key, VecDeque<f32>> = BTreeMap::new();
    while running.load(Ordering::Acquire) {
        let cycle = Instant::now();
        let result = scanner.scan();
        match result {
            Ok(all) => {
                let elapsed = cycle.duration_since(last).as_secs_f64();
                last = cycle;
                let next = all
                    .iter()
                    .filter_map(|p| Some(((p.pid, p.start_100ns?), p.cpu_100ns?)))
                    .collect();
                let mut services = fold(all, &prior, elapsed);
                prior = next;
                // Present actual dev services, and TCP listeners without a known project as Other.
                services
                    .retain(|s| s.kind.specific || s.endpoints.iter().any(|p| p.protocol == "TCP"));
                let keys = services
                    .iter()
                    .map(key)
                    .collect::<std::collections::BTreeSet<_>>();
                history.retain(|k, _| keys.contains(k));
                for service in &services {
                    let h = history.entry(key(service)).or_default();
                    h.push_back(service.cpu_percent as f32);
                    if h.len() > 30 {
                        h.pop_front();
                    }
                }
                let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                g.services = Arc::new(services);
                g.history = Arc::new(history.clone());
                g.error = None;
                g.ready = true;
            }
            Err(e) => {
                let mut g = shared.lock().unwrap_or_else(|x| x.into_inner());
                g.error = Some(e);
                g.ready = true;
            }
        }
        unsafe {
            let _ = PostMessageW(HWND(hwnd as *mut _), WM_UPDATE, WPARAM(0), LPARAM(0));
        }
        while running.load(Ordering::Acquire) && cycle.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}
pub fn error_box(message: &str) {
    unsafe {
        let s = wide(message);
        MessageBoxW(
            HWND::default(),
            PCWSTR(s.as_ptr()),
            w!("Portbar"),
            MB_OK | MB_ICONERROR,
        );
    }
}
pub fn attach_if_needed() {
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE)
            .map(|h| h.is_invalid())
            .unwrap_or(true)
        {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
pub fn run() -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mutex = CreateMutexW(None, false, w!("Local\\Portbar.Native.SingleInstance"))
            .map_err(|e| e.to_string())?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(wnd) = FindWindowW(CLASS, PCWSTR::null()) {
                let _ = PostMessageW(wnd, WM_SHOW, WPARAM(0), LPARAM(0));
            }
            let _ = CloseHandle(mutex);
            return Ok(());
        }
        let instance = GetModuleHandleW(PCWSTR::null()).map_err(|e| e.to_string())?;
        let inst = HINSTANCE(instance.0);
        let icon = LoadIconW(inst, PCWSTR(1usize as *const u16)).map_err(|e| e.to_string())?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: inst,
            hIcon: icon,
            hIconSm: icon,
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            let _ = CloseHandle(mutex);
            return Err("Cannot register Portbar window".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Portbar"),
            WS_POPUP,
            0,
            0,
            410,
            590,
            HWND::default(),
            None,
            inst,
            None,
        )
        .map_err(|e| e.to_string())?;
        let preference = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&preference) as u32,
        );
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let tip = wide("Portbar — development services");
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            let _ = DestroyWindow(hwnd);
            let _ = CloseHandle(mutex);
            return Err("Cannot register tray icon".into());
        }
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let running = Arc::new(AtomicBool::new(true));
        STATE.with(|slot| {
            *slot.borrow_mut() = Some(State {
                shared: shared.clone(),
                running: running.clone(),
                renderer: None,
                detail: None,
                scroll: 0.,
                limit: 0.,
                hits: Vec::new(),
                hover: None,
                icon: nid,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                opened: false,
                modal: false,
            })
        });
        let id = hwnd.0 as usize;
        let task = thread::spawn(move || worker(shared, running, id));
        show(hwnd);
        let mut m = MSG::default();
        loop {
            let got = GetMessageW(&mut m, HWND::default(), 0, 0).0;
            if got <= 0 {
                break;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        with_state(|s| s.running.store(false, Ordering::Release));
        let _ = task.join();
        STATE.with(|slot| *slot.borrow_mut() = None);
        let _ = CloseHandle(mutex);
        Ok(())
    }
}
