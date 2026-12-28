// Native Windows panel. All scanning and process control happen off the UI
// thread; the only cross-thread data are bounded immutable snapshots.
use portbar_core::{fold, Service};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    mem::size_of,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, FILETIME, HINSTANCE, HWND,
            LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM,
        },
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dwm::{
                DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_NONE,
                DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{
                BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW,
                GetStockObject, InvalidateRect, MonitorFromPoint, SetBkColor, SetTextColor,
                DEFAULT_GUI_FONT, HBRUSH, HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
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
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{EM_SETCUEBANNER, EM_SETLIMITTEXT, MARGINS},
            HiDpi::{
                GetDpiForWindow, SetProcessDpiAwarenessContext,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            Input::KeyboardAndMouse::{
                RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey,
                HOT_KEY_MODIFIERS,
            },
            Shell::{
                ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
                NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK,
                NOTIFYICONDATAW,
            },
            WindowsAndMessaging::*,
        },
    },
};
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW: u32 = WM_APP + 2;
const WM_UPDATE: u32 = WM_APP + 3;
const WM_ACTION_RESULT: u32 = WM_APP + 4;
const WM_FIT: u32 = WM_APP + 5;
const WM_UPDATE_READY: u32 = WM_APP + 6;
const SEARCH_ID: usize = 1000;
const HOTKEY_ID: i32 = 42;
const UI_TEST_TIMER: usize = 4242;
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
#[derive(Clone)]
struct StoppedService {
    name: String,
    project: Option<std::path::PathBuf>,
    ports: Vec<u16>,
    at: Instant,
}
#[derive(Clone, Default)]
struct Snapshot {
    services: Arc<Vec<Service>>,
    runs: Arc<Vec<crate::runs::Run>>,
    history: Arc<BTreeMap<Key, VecDeque<f32>>>,
    issues: Arc<BTreeMap<Key, portbar_core::issue::Issue>>,
    lan: Arc<Vec<Ipv4Addr>>,
    stopped: Arc<Vec<StoppedService>>,
    modified: Arc<BTreeMap<String, u64>>,
    update: Option<crate::updater::Update>,
    update_message: Option<String>,
    update_checking: bool,
    installing: bool,
    prepared: Option<crate::updater::Prepared>,
    error: Option<String>,
    action: Option<String>,
    action_at: Option<Instant>,
    ready: bool,
}
#[derive(Clone, Copy)]
struct Theme {
    bg: u32,
    light: bool,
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
            bg: 0xf5f5f7,
            light: true,
            card: 0xe9e9ec,
            hover: 0xe4e4e7,
            ink: 0x232326,
            muted: 0x626266,
            subtle: 0x77777c,
            accent: 0x007aff,
            amber: 0xc46b05,
            divider: 0xd7d7da,
        }
    } else {
        Theme {
            bg: 0x29292b,
            light: false,
            card: 0x373739,
            hover: 0x39393c,
            ink: 0xf2f2f4,
            muted: 0xb7b7bc,
            subtle: 0x8d8d92,
            accent: 0x409cff,
            amber: 0xff9f0a,
            divider: 0x454548,
        }
    }
}
// Windows 11's system-drawn Desktop Acrylic, not global window opacity.
unsafe fn apply_glass(hwnd: HWND, requested: bool, th: Theme) -> bool {
    let dark = i32::from(!th.light);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const i32).cast(),
        4,
    );
    let border: u32 = if th.light { 0x00d0d0d5 } else { 0x00545459 };
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, (&border as *const u32).cast(), 4);
    // Respect Windows transparency and high-contrast settings.
    let mut transparency = 1u32;
    let mut len = 4;
    let _ = RegGetValueW(
        HKEY_CURRENT_USER,
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("EnableTransparency"),
        RRF_RT_REG_DWORD,
        None,
        Some((&mut transparency as *mut u32).cast()),
        Some(&mut len),
    );
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let high_contrast = SystemParametersInfoW(
        SPI_GETHIGHCONTRAST,
        hc.cbSize,
        Some((&mut hc as *mut HIGHCONTRASTW).cast()),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
        && (hc.dwFlags & HCF_HIGHCONTRASTON) == HCF_HIGHCONTRASTON;
    let backdrop = if requested && transparency != 0 && !high_contrast {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    let ok = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const _ as *const std::ffi::c_void,
        std::mem::size_of_val(&backdrop) as u32,
    )
    .is_ok();
    let glass = ok && backdrop == DWMSBT_TRANSIENTWINDOW;
    let margin = if glass { -1 } else { 0 };
    let margins = MARGINS {
        cxLeftWidth: margin,
        cxRightWidth: margin,
        cyTopHeight: margin,
        cyBottomHeight: margin,
    };
    let extended = DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok();
    glass && extended
}
struct Renderer {
    factory: ID2D1Factory,
    icon_cache: RefCell<BTreeMap<String, Option<ID2D1Bitmap>>>,
    glass: bool,
    mono: IDWriteTextFormat,
    target: ID2D1HwndRenderTarget,
    normal: IDWriteTextFormat,
    small: IDWriteTextFormat,
    title: IDWriteTextFormat,
    section: IDWriteTextFormat,
    width: f32,
    height: f32,
}
impl Renderer {
    unsafe fn new(hwnd: HWND, requested: bool) -> windows::core::Result<Self> {
        let glass = apply_glass(hwnd, requested, theme());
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
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: if glass {
                        D2D1_ALPHA_MODE_PREMULTIPLIED
                    } else {
                        D2D1_ALPHA_MODE_IGNORE
                    },
                },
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
        let mono = write.CreateTextFormat(
            w!("Consolas"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.,
            w!("en-us"),
        )?;
        mono.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        mono.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        Ok(Self {
            factory,
            icon_cache: RefCell::new(BTreeMap::new()),
            glass,
            mono,
            target,
            normal: fmt(13., DWRITE_FONT_WEIGHT_MEDIUM)?,
            small: fmt(11., DWRITE_FONT_WEIGHT_NORMAL)?,
            title: fmt(13., DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            section: fmt(12., DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            width: wpx as f32 / scale,
            height: hpx as f32 / scale,
        })
    }

    unsafe fn project_icon(
        &self,
        project: &std::path::Path,
        custom: Option<&std::path::Path>,
        x: f32,
        y: f32,
    ) -> bool {
        let key = portbar_core::windows_path_key(project)
            + "|"
            + &custom
                .map(portbar_core::windows_path_key)
                .unwrap_or_default();
        let mut cache = self.icon_cache.borrow_mut();
        if !cache.contains_key(&key) {
            if cache.len() >= 32 {
                return false;
            }
            let asset = custom
                .map(std::path::Path::to_owned)
                .or_else(|| crate::project_icons::discover(project));
            cache.insert(
                key.clone(),
                asset
                    .as_deref()
                    .and_then(|path| crate::project_icons::bitmap(&self.target, path)),
            );
        }
        let Some(Some(bitmap)) = cache.get(&key) else {
            return false;
        };
        let size = bitmap.GetSize();
        let scale = 16_f32 / size.width.max(size.height).max(1.);
        let width = size.width * scale;
        let height = size.height * scale;
        let pos = rect(
            x + (16. - width) / 2.,
            y + (16. - height) / 2.,
            x + (16. + width) / 2.,
            y + (16. + height) / 2.,
        );
        self.target.DrawBitmap(
            bitmap,
            Some(&pos),
            1.,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
        true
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
        let mut fill = color(c);
        if self.glass && matches!(c, 0x373739 | 0x39393c | 0xe9e9ec | 0xe4e4e7) {
            fill.a = 0.72;
        }
        if let Ok(b) = self.target.CreateSolidColorBrush(&fill, None) {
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
    Port(Key, u16),
    Menu,
    Add,
    Project(usize),
    Play(usize),
    RunMenu(usize),
    Favorite(usize, usize),
    Command(Key),
    CopyUrl(Key),
    Folder(Key),
    Open(Key),
    Stop(Key),
    Force(Key),
    Lan(Key),
    SearchClear,
    ManagedLog(Key),
    ManagedRestart(Key),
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
    prefs: crate::prefs::Prefs,
    paths: Vec<std::path::PathBuf>,
    run_ids: Vec<String>,
    favorite_scripts: Vec<portbar_core::scripts::Script>,
    qa: bool,
    search: HWND,
    query: String,

    panel_visible: Arc<AtomicBool>,
    notified_runs: std::collections::BTreeSet<String>,
    notified_services: std::collections::BTreeSet<Key>,
    notifications_ready: bool,
    last_alert: Option<String>,
    full_cmd: Option<Key>,
    content_bottom: f32,
    shared: Arc<Mutex<Snapshot>>,
    running: Arc<AtomicBool>,
    refresh: Arc<AtomicU32>,
    retention: Arc<AtomicU32>,
    forget: Arc<AtomicU32>,
    refresh_now: Arc<AtomicBool>,
    clear_history: Arc<AtomicBool>,
    update_enabled: Arc<AtomicBool>,
    update_now: Arc<AtomicBool>,
    hotkey_registered: bool,
    renderer: Option<Renderer>,
    detail: Option<Key>,
    scroll: f32,
    limit: f32,
    hits: Vec<Hit>,
    hover: Option<Click>,
    drag_pin: Option<(std::path::PathBuf, f32)>,
    icon: NOTIFYICONDATAW,
    default_icon: HICON,
    owned_icon: Option<HICON>,
    icon_key: Option<crate::tray_icon::IconKey>,
    taskbar_created: u32,
    opened: bool,
    modal: bool,
}
thread_local! {static STATE:RefCell<Option<State>>=const{RefCell::new(None)};}
thread_local! {static SEARCH_BRUSH:RefCell<Option<(COLORREF,HBRUSH)>>=const{RefCell::new(None)};}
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
fn pretty_path(p: &std::path::Path) -> String {
    let path = p.display().to_string();
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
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
fn brand_slug(id: &str) -> &str {
    match id {
        "next" => "nextdotjs",
        "node" => "nodedotjs",
        "sveltekit" => "svelte",
        "wrangler" => "cloudflare",
        "angular" => "angular",
        "vue" => "vuedotjs",
        "tsx" | "tsc" => "typescript",
        "postgres" => "postgresql",
        "rails" => "rubyonrails",
        "phoenix" => "elixir",
        "wsl" => "linux",
        "aspnet" => "dotnet",
        other => other,
    }
}
fn decode_hex(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => 0,
    }
}
impl Renderer {
    unsafe fn brand(&self, id: &str, x: f32, y: f32, size: f32, th: Theme) {
        self.box_round(rect(x, y, x + size, y + size), size * 0.23, th.card);
        let Some(data) = crate::brands_data::paths(brand_slug(id)) else {
            self.txt(
                "⌘",
                &self.section,
                rect(x + size * 0.28, y, x + size, y + size),
                th.muted,
            );
            return;
        };
        let Ok(g) = self.factory.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = g.Open() else { return };
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let inner = size * 0.52;
        let off = (size - inner) * 0.5;
        for part in data.split(';') {
            let mut points = part.as_bytes().chunks_exact(4).map(|q| D2D_POINT_2F {
                x: x + off
                    + inner * ((decode_hex(q[0]) as u32 * 16 + decode_hex(q[1]) as u32) as f32)
                        / 255.,
                y: y + off
                    + inner * ((decode_hex(q[2]) as u32 * 16 + decode_hex(q[3]) as u32) as f32)
                        / 255.,
            });
            if let Some(p) = points.next() {
                sink.BeginFigure(p, D2D1_FIGURE_BEGIN_FILLED);
                for p in points {
                    sink.AddLine(p);
                }
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
        }
        if sink.Close().is_ok() {
            if let Ok(b) = self.target.CreateSolidColorBrush(&color(th.ink), None) {
                self.target.FillGeometry(&g, &b, None);
            }
        }
    }
}
fn short_time(st: Option<u64>) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + 11644473600;
    let Some(s) = st.map(|t| now.saturating_sub(t / 10_000_000)) else {
        return "—".into();
    };
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}
fn is_hovered(c: Option<Click>, k: Key) -> bool {
    matches!(c,Some(Click::Service(a)|Click::Details(a)|Click::Port(a,_)|Click::Open(a)|Click::Stop(a)) if a==k)
}
unsafe fn paint(hwnd: HWND, state: &mut State) -> windows::core::Result<()> {
    if state.renderer.is_none() {
        state.renderer =
            Some(Renderer::new(hwnd, state.prefs.glass).or_else(|_| Renderer::new(hwnd, false))?);
    }
    let snapshot = snap(state);
    let r = state.renderer.as_ref().unwrap();
    let th = theme();
    let (w, h) = (r.width, r.height);
    let services: Vec<_> =
        snapshot
            .services
            .iter()
            .filter(|s| state.prefs.show_other || s.location.is_some())
            .filter(|s| portbar_core::issue::matches_search(s, &state.query))
            .filter(|s| {
                !state.prefs.hidden_patterns.iter().any(|p| {
                    !p.is_empty() && s.root.command.to_lowercase().contains(&p.to_lowercase())
                })
            })
            .collect();
    let count = services.len();
    let ports = services
        .iter()
        .map(|s| {
            s.endpoints
                .iter()
                .filter(|p| p.protocol == "TCP")
                .map(|p| p.port)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        })
        .sum::<usize>();
    let issues = services
        .iter()
        .filter(|s| snapshot.issues.get(&key(s)).is_some_and(|i| i.any()))
        .count();
    let had_footer = issues > 0 || snapshot.action.is_some();
    let footer = if had_footer { h - 33. } else { h };
    state.content_bottom = footer;
    state.hits.clear();
    state.paths.clear();
    state.run_ids.clear();
    state.favorite_scripts.clear();
    r.target.BeginDraw();
    let mut base = color(th.bg);
    if r.glass {
        base.a = 0.30;
    }
    r.target.Clear(Some(&base));
    if r.glass {
        let mut edge = color(if th.light { 0xffffff } else { 0xb1b5bf });
        edge.a = 0.25;
        if let Ok(brush) = r.target.CreateSolidColorBrush(&edge, None) {
            r.target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect(0.5, 0.5, w - 0.5, h - 0.5),
                    radiusX: 8.,
                    radiusY: 8.,
                },
                &brush,
                1.,
                None,
            );
        }
    }
    // Exact reference hierarchy: small lowercase title, service/port summary, add and ellipsis.
    r.txt("portbar", &r.title, rect(14., 8., 110., 30.), th.ink);
    if snapshot.update.is_some() {
        r.txt("↑", &r.title, rect(68., 8., 84., 30.), th.accent);
    }

    r.txt(
        &format!(
            "{count} {} · {ports} {}",
            if count == 1 { "service" } else { "services" },
            if ports == 1 { "port" } else { "ports" }
        ),
        &r.small,
        rect(w - 205., 8., w - 55., 30.),
        th.muted,
    );
    let add = rect(w - 54., 7., w - 32., 31.);
    r.txt("+", &r.title, rect(w - 47., 7., w - 31., 31.), th.muted);
    state.hits.push(Hit {
        r: add,
        click: Click::Add,
    });
    let menu = rect(w - 32., 7., w - 10., 31.);
    r.txt("•••", &r.small, rect(w - 29., 7., w - 8., 31.), th.muted);
    state.hits.push(Hit {
        r: menu,
        click: Click::Menu,
    });
    r.line(0., 40., w, 40., th.divider, 1.);
    r.box_round(rect(13., 45., w - 13., 72.), 7., th.card);
    r.txt("⌕", &r.title, rect(19., 46., 38., 70.), th.muted);
    r.txt("×", &r.title, rect(w - 34., 46., w - 15., 70.), th.muted);
    state.hits.push(Hit {
        r: rect(w - 35., 44., w - 12., 73.),
        click: Click::SearchClear,
    });
    let top = 76.;
    r.target
        .PushAxisAlignedClip(&rect(0., top, w, footer), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    let mut y = top - state.scroll;
    if !snapshot.ready {
        r.txt(
            "Scanning services…",
            &r.small,
            rect(15., y, w - 15., y + 32.),
            th.muted,
        );
        y += 35.;
    }
    if let Some(e) = &snapshot.error {
        r.txt(
            &truncate(&format!("Scan unavailable: {e}"), 58),
            &r.small,
            rect(15., y, w - 15., y + 32.),
            th.amber,
        );
        y += 35.;
    }
    // Pinned paths remain in the list even when stopped. The same repo key merges worktrees.
    let mut projects: BTreeMap<String, (Option<std::path::PathBuf>, Vec<&Service>)> =
        BTreeMap::new();
    for p in &state.prefs.pinned {
        if state.query.is_empty()
            || p.to_string_lossy()
                .to_lowercase()
                .contains(&state.query.to_lowercase())
        {
            projects.insert(portbar_core::windows_path_key(p), (Some(p.clone()), vec![]));
        }
    }
    for s in services {
        let path = managed_run(&snapshot, s)
            .map(|r| r.script.cwd.clone())
            .or_else(|| {
                let cwd = portbar_core::windows_path_key(s.root.cwd.as_deref()?);
                state
                    .prefs
                    .pinned
                    .iter()
                    .filter(|p| {
                        let key = portbar_core::windows_path_key(p);
                        cwd == key || cwd.starts_with(&(key + "\\"))
                    })
                    .max_by_key(|p| p.as_os_str().len())
                    .cloned()
            })
            .or_else(|| s.location.as_ref().map(|l| l.repo.clone()));
        let k = path
            .as_ref()
            .map(|p| portbar_core::windows_path_key(p))
            .unwrap_or_else(|| "~other".into());
        projects.entry(k).or_insert((path, vec![])).1.push(s);
    }
    let cutoff = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let visible_runs = snapshot
        .runs
        .iter()
        .filter(|r| {
            (state.query.is_empty()
                || format!(
                    "{} {} {}",
                    r.script.name,
                    r.script.cwd.display(),
                    r.script.command
                )
                .to_lowercase()
                .contains(&state.query.to_lowercase()))
                && (r.active()
                    || !r.ended.is_some_and(|end| {
                        cutoff.saturating_sub(end)
                            > state.prefs.forget_hours.clamp(1, 720) as u64 * 3600000
                    }))
        })
        .collect::<Vec<_>>();
    for run in &visible_runs {
        let p = &run.script.cwd;
        projects
            .entry(portbar_core::windows_path_key(p))
            .or_insert((Some(p.clone()), vec![]));
    }
    for item in snapshot.stopped.iter().filter(|r| {
        state.query.is_empty()
            || format!("{} {:?} {:?}", r.name, r.project, r.ports)
                .to_lowercase()
                .contains(&state.query.to_lowercase())
    }) {
        let k = item
            .project
            .as_ref()
            .map(|p| portbar_core::windows_path_key(p))
            .unwrap_or_else(|| "~other".into());
        if item.project.is_some() || state.prefs.show_other {
            projects.entry(k).or_insert((item.project.clone(), vec![]));
        }
    }
    let mut projects: Vec<_> = projects.into_iter().collect();
    projects.sort_by_key(|(k, (p, rows))| {
        (
            p.as_ref()
                .and_then(|p| state.prefs.pinned.iter().position(|x| same_path(x, p)))
                .unwrap_or(usize::MAX),
            std::cmp::Reverse(if state.prefs.sort_recent {
                rows.iter()
                    .filter_map(|r| r.root.start_100ns)
                    .max()
                    .unwrap_or(0)
            } else {
                0
            }),
            k.clone(),
        )
    });
    if snapshot.ready && projects.is_empty() {
        r.txt(
            if state.query.is_empty() {
                "Nothing running"
            } else {
                "No matching services"
            },
            &r.normal,
            rect(14., y + 20., w - 14., y + 45.),
            th.muted,
        );
        r.txt(
            if state.query.is_empty() {
                "Click + to add projects, or pin them in Settings."
            } else {
                "Try a different project, port, or framework."
            },
            &r.small,
            rect(14., y + 47., w - 14., y + 67.),
            th.subtle,
        );
        y += 96.;
    }
    for (_group_key, (path, rows)) in projects {
        let managed_active = path.as_ref().is_some_and(|p| {
            visible_runs
                .iter()
                .any(|r| r.active() && same_path(&r.script.cwd, p))
        });
        let name = path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "Other".into());
        let paths: std::collections::BTreeSet<_> = rows
            .iter()
            .filter_map(|s| s.location.as_ref().map(|l| l.worktree.clone()))
            .collect();
        let single = paths.len() == 1
            && rows
                .first()
                .and_then(|s| s.location.as_ref())
                .is_some_and(|l| l.worktree == l.repo);
        y += 10.;
        let mut x = 14.;
        let mode = path
            .as_ref()
            .and_then(|p| {
                state
                    .prefs
                    .project_icon_modes
                    .iter()
                    .find(|(key, _)| same_path(key, p))
                    .map(|(_, m)| m.as_str())
            })
            .unwrap_or("auto");
        if state.prefs.show_project_icons && mode != "off" {
            let custom = path.as_ref().and_then(|p| {
                state
                    .prefs
                    .project_icon_files
                    .iter()
                    .find(|(key, _)| same_path(key, p))
                    .map(|(_, icon)| icon.as_path())
            });
            if mode == "brand"
                || !path
                    .as_ref()
                    .is_some_and(|p| r.project_icon(p, custom, x, y + 1.))
            {
                r.box_round(rect(x, y + 1., x + 16., y + 17.), 4., th.card);
                if let Some(service) = rows.first() {
                    r.brand(&service.kind.id, x, y + 1., 16., th);
                } else {
                    r.txt("▱", &r.small, rect(x + 3., y, x + 16., y + 18.), th.muted);
                }
            }
            x += 23.;
        }
        let display = truncate(&name, ((w - 155.) / 7.).clamp(12., 35.) as usize);
        let named = (display.chars().count() as f32 * 6.6).min(205.).max(34.);
        r.txt(
            &display,
            &r.section,
            rect(x, y, x + named + 12., y + 19.),
            if rows.is_empty() && !managed_active {
                th.muted
            } else {
                th.ink
            },
        );
        if single {
            if let Some(l) = rows.first().and_then(|s| s.location.as_ref()) {
                let label = format!("• {}", truncate(&l.branch, 15));
                let chipx = x + named + 9.;
                let chipw = (label.chars().count() as f32 * 6.5 + 10.).min(w - chipx - 123.);
                if chipw > 14. {
                    r.box_round(rect(chipx, y + 2., chipx + chipw, y + 17.), 4., th.card);
                    r.txt(
                        &label,
                        &r.mono,
                        rect(chipx + 5., y + 1., chipx + chipw, y + 18.),
                        th.muted,
                    );
                }
            }
        }
        if let Some(p) = &path {
            let idx = state.paths.len();
            state.paths.push(p.clone());
            r.txt(
                if rows.is_empty() && !managed_active {
                    "Stopped  •••"
                } else {
                    "•••"
                },
                &r.small,
                rect(w - 90., y, w - 12., y + 19.),
                th.subtle,
            );
            state.hits.push(Hit {
                r: rect(6., y, w - 6., y + 21.),
                click: Click::Project(idx),
            });
            r.txt(
                "▶",
                &r.small,
                rect(w - 110., y, w - 92., y + 19.),
                th.accent,
            );
            state.hits.push(Hit {
                r: rect(w - 115., y, w - 91., y + 21.),
                click: Click::Play(idx),
            });
            let favorites = state
                .prefs
                .starred
                .iter()
                .filter(|(project, _)| same_path(project, p))
                .collect::<Vec<_>>();
            if !favorites.is_empty() {
                let scripts = project_scripts(p, &state.prefs);
                let mut xx = 17.;
                y += 23.;
                for (_, name) in favorites.into_iter().take(4) {
                    if let Some(script) = scripts.iter().find(|s| &s.name == name) {
                        let label = format!("▶ {}", truncate(name, 12));
                        let width = (label.chars().count() as f32 * 6.5 + 12.).min(112.);
                        if xx + width >= w - 10. {
                            break;
                        }
                        let index = state.favorite_scripts.len();
                        state.favorite_scripts.push(script.clone());
                        r.box_round(rect(xx, y, xx + width, y + 19.), 5., th.card);
                        r.txt(
                            &label,
                            &r.small,
                            rect(xx + 5., y, xx + width, y + 20.),
                            th.ink,
                        );
                        state.hits.push(Hit {
                            r: rect(xx, y, xx + width, y + 21.),
                            click: Click::Favorite(idx, index),
                        });
                        xx += width + 6.;
                    }
                }
            }
        }
        y += 23.;
        if let Some(p) = path.as_ref() {
            for run in snapshot.runs.iter().filter(|r| same_path(&r.script.cwd, p)) {
                let ix = state.run_ids.len();
                state.run_ids.push(run.id.clone());
                r.box_round(rect(14., y + 2., w - 14., y + 30.), 6., th.card);
                r.dot(
                    26.,
                    y + 16.,
                    3.,
                    if run.active() {
                        0x32d583
                    } else if run.status == "crashed" || run.status == "failed" {
                        0xff534b
                    } else {
                        th.subtle
                    },
                );
                r.txt(
                    &format!("▶ {}", truncate(&run.script.name, 20)),
                    &r.normal,
                    rect(36., y + 3., w - 150., y + 29.),
                    th.ink,
                );
                r.txt(
                    &format!(
                        "{}{}",
                        run.status,
                        if run.status == "stopped" {
                            String::new()
                        } else {
                            run.exit
                                .map(|n| {
                                    if n == 0xc000013a {
                                        " (Ctrl+C)".into()
                                    } else if n > 0xffff {
                                        format!(" ({n:#x})")
                                    } else {
                                        format!(" ({n})")
                                    }
                                })
                                .unwrap_or_default()
                        }
                    ),
                    &r.small,
                    rect(w - 150., y + 3., w - 68., y + 29.),
                    th.muted,
                );
                r.txt(
                    "Logs  •••",
                    &r.small,
                    rect(w - 66., y + 3., w - 18., y + 29.),
                    th.accent,
                );
                state.hits.push(Hit {
                    r: rect(14., y, w - 14., y + 32.),
                    click: Click::RunMenu(ix),
                });
                y += 33.;
            }
        }
        let mut last_worktree = String::new();
        for service in rows {
            if !single {
                if let Some(l) = &service.location {
                    let work = l.worktree.display().to_string();
                    if work != last_worktree {
                        let label = format!("↳ {}", truncate(&l.branch, 34));
                        r.box_round(
                            rect(
                                14.,
                                y,
                                14. + (label.chars().count() as f32 * 6.8 + 12.).min(250.),
                                y + 18.,
                            ),
                            4.,
                            th.card,
                        );
                        r.txt(&label, &r.mono, rect(19., y, w - 14., y + 18.), th.muted);
                        y += 22.;
                        last_worktree = work;
                    }
                }
            }
            let k = key(service);
            let expanded = state.detail == Some(k);
            let hover = is_hovered(state.hover, k);
            let row_h = if state.prefs.compact { 26. } else { 38. };
            let row = rect(6., y, w - 6., y + row_h);
            if row.bottom >= top && row.top <= footer {
                if expanded || hover {
                    r.box_round(row, 7., th.hover);
                }
                let icon = if state.prefs.compact { 18. } else { 26. };
                let ix = if state.prefs.compact { 30. } else { 14. };
                r.brand(&service.kind.id, ix, y + (row_h - icon) * 0.5, icon, th);
                let nx = ix + icon + 10.;
                let label = truncate(&service.kind.name, 20);
                let namew = (label.chars().count() as f32 * 6.8 + 4.).min(135.);
                let firstline = if state.prefs.compact { y + 3. } else { y + 1. };
                r.txt(
                    &label,
                    &r.normal,
                    rect(nx, firstline, nx + namew + 6., firstline + 19.),
                    th.ink,
                );
                let mut px = nx + namew + 4.;
                let endpoints = service
                    .endpoints
                    .iter()
                    .filter(|p| p.protocol == "TCP")
                    .map(|p| p.port)
                    .collect::<std::collections::BTreeSet<_>>();
                let shown = if endpoints.len() > 2 {
                    1
                } else {
                    endpoints.len()
                };
                for port in endpoints.iter().take(shown) {
                    let text = format!(":{port}");
                    let pw = text.len() as f32 * 6.5 + 10.;
                    if px + pw < w - 94. {
                        let pill = rect(px, firstline + 2., px + pw, firstline + 17.);
                        r.box_round(pill, 5., th.card);
                        r.txt(
                            &text,
                            &r.mono,
                            rect(px + 5., firstline + 1., px + pw, firstline + 18.),
                            if hover { th.ink } else { th.muted },
                        );
                        state.hits.push(Hit {
                            r: pill,
                            click: Click::Port(k, *port),
                        });
                        px += pw + 4.;
                    }
                }
                if endpoints.len() > shown {
                    let more = format!("+{}", endpoints.len() - shown);
                    r.txt(
                        &more,
                        &r.small,
                        rect(px, firstline, px + 28., firstline + 19.),
                        th.subtle,
                    );
                    px += 28.;
                }
                let mut tx = nx;
                let cy = if state.prefs.compact {
                    firstline
                } else {
                    y + 19.
                };
                if state.prefs.compact {
                    tx = px;
                }
                if let Some(issue) = snapshot.issues.get(&k).filter(|i| i.any()) {
                    r.dot(tx + 3., cy + 9., 3., th.amber);
                    if !state.prefs.compact {
                        let label = if issue.not_responding {
                            "Not responding"
                        } else if issue.high_cpu {
                            "High CPU"
                        } else {
                            "Detached"
                        };
                        let width = (label.chars().count() as f32 * 6.8 + 13.)
                            .min((w - tx - 112.).max(26.));
                        r.txt(
                            label,
                            &r.small,
                            rect(tx + 10., cy, tx + width, cy + 18.),
                            th.amber,
                        );
                        tx += width + 3.;
                    } else {
                        tx += 10.;
                    }
                }
                let mut trailing = w - 62.;
                if state.prefs.show_memory && w >= 400. {
                    trailing -= 58.;
                    r.txt(
                        &format!("{:.1} MB", service.memory as f64 / 1048576.),
                        &r.small,
                        rect(trailing, y + 3., trailing + 57., y + row_h - 3.),
                        th.subtle,
                    );
                }
                if state.prefs.show_sparkline && w >= 440. {
                    if let Some(hist) = snapshot.history.get(&k) {
                        if hist.len() > 1 {
                            trailing -= 46.;
                            let max = hist.iter().copied().fold(100f32, f32::max);
                            let step = 40. / (hist.len() - 1) as f32;
                            for (i, (a, b)) in hist.iter().zip(hist.iter().skip(1)).enumerate() {
                                r.line(
                                    trailing + step * i as f32,
                                    y + row_h / 2. + 7. - 14. * a / max,
                                    trailing + step * (i + 1) as f32,
                                    y + row_h / 2. + 7. - 14. * b / max,
                                    th.muted,
                                    1.,
                                );
                            }
                        }
                    }
                }
                if state.prefs.show_command && trailing > tx + 12. {
                    let text = if service.root.command.is_empty() {
                        service.root.name.clone()
                    } else {
                        service
                            .root
                            .args
                            .iter()
                            .map(|a| a.rsplit(['\\', '/']).next().unwrap_or(a))
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    r.txt(
                        &text,
                        &r.mono,
                        rect(tx, cy, trailing - 4., cy + 18.),
                        th.muted,
                    );
                }
                if hover {
                    let open = rect(w - 55., y + 4., w - 33., y + row_h - 4.);
                    let stop = rect(w - 32., y + 4., w - 10., y + row_h - 4.);
                    if !endpoints.is_empty() {
                        r.txt(
                            "↗",
                            &r.normal,
                            rect(open.left + 5., open.top, open.right, open.bottom),
                            th.muted,
                        );
                        state.hits.push(Hit {
                            r: open,
                            click: Click::Port(k, *endpoints.iter().next().unwrap()),
                        });
                    }
                    if crate::control::allowed(service) {
                        r.txt(
                            "×",
                            &r.title,
                            rect(stop.left + 6., stop.top, stop.right, stop.bottom),
                            0xff5c57,
                        );
                        state.hits.push(Hit {
                            r: stop,
                            click: Click::Stop(k),
                        });
                    }
                } else if state.prefs.show_uptime {
                    r.txt(
                        &short_time(service.root.start_100ns),
                        &r.mono,
                        rect(w - 55., y + 3., w - 10., y + row_h - 3.),
                        th.subtle,
                    );
                }
                // Specific port/action hit zones take priority over the full row's drawer toggle.
                state.hits.insert(
                    0,
                    Hit {
                        r: row,
                        click: Click::Service(k),
                    },
                );
            }
            y += row_h;
            if expanded {
                let dx = 44.;
                let right = w - 16.;
                if snapshot.issues.get(&k).is_some_and(|i| i.any()) {
                    r.dot(dx + 3., y + 8., 3., th.amber);
                    r.txt(
                        &snapshot.issues.get(&k).copied().unwrap_or_default().label(),
                        &r.small,
                        rect(dx + 11., y, right, y + 18.),
                        th.muted,
                    );
                    y += 19.;
                }
                // Four stats tiles in the inline drawer, same hierarchy as the Mac source.
                let values = [
                    ("CPU", format!("{:.0}%", service.cpu_percent)),
                    (
                        "MEMORY",
                        format!("{:.1} MB", service.memory as f64 / 1048576.),
                    ),
                    ("UPTIME", short_time(service.root.start_100ns)),
                    ("PROCS", service.members.len().to_string()),
                ];
                let tw = (right - dx - 18.) / 4.;
                for (i, (label, value)) in values.iter().enumerate() {
                    let x = dx + i as f32 * (tw + 6.);
                    r.box_round(rect(x, y, x + tw, y + 43.), 6., th.card);
                    r.txt(
                        label,
                        &r.small,
                        rect(x + 8., y + 2., x + tw - 3., y + 19.),
                        th.subtle,
                    );
                    r.txt(
                        value,
                        &r.normal,
                        rect(x + 8., y + 17., x + tw - 2., y + 40.),
                        th.ink,
                    );
                }
                y += 50.;
                let launched = service
                    .launchers
                    .first()
                    .map(|p| p.command.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Unavailable".into());
                let endpoints = service
                    .endpoints
                    .iter()
                    .map(|p| format!("{} {}:{}", p.protocol, p.address, p.port))
                    .collect::<Vec<_>>()
                    .join("  |  ");
                let fields = [
                    (
                        "Directory",
                        service
                            .root
                            .cwd
                            .as_ref()
                            .map(|p| pretty_path(p))
                            .unwrap_or_else(|| "Unavailable".into()),
                    ),
                    ("Started by", launched),
                    (
                        "Owner",
                        service
                            .root
                            .owner
                            .clone()
                            .unwrap_or_else(|| "Unavailable".into()),
                    ),
                    ("Started", start_utc(service.root.start_100ns)),
                    ("Command", service.root.command.clone()),
                    (
                        "PID",
                        format!(
                            "{}  +{} children",
                            service.root.pid,
                            service.members.len().saturating_sub(1)
                        ),
                    ),
                    ("Bound", endpoints),
                    (
                        "Status",
                        snapshot
                            .issues
                            .get(&k)
                            .copied()
                            .filter(|i| i.any())
                            .map(|i| i.label())
                            .unwrap_or_else(|| "Running".into()),
                    ),
                    ("Local URL", url(service).unwrap_or_else(|| "—".into())),
                    (
                        "LAN URL",
                        portbar_core::issue::lan_urls(service, &snapshot.lan)
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "Local only / unavailable".into()),
                    ),
                    (
                        "Exposure",
                        if service.endpoints.iter().all(|p| local_only(&p.address)) {
                            "Local only".into()
                        } else {
                            "LAN / bound interface".into()
                        },
                    ),
                    (
                        "Repository",
                        service
                            .location
                            .as_ref()
                            .map(|l| pretty_path(&l.repo))
                            .unwrap_or_else(|| "Other".into()),
                    ),
                    (
                        "Worktree",
                        service
                            .location
                            .as_ref()
                            .map(|l| pretty_path(&l.worktree))
                            .unwrap_or_else(|| "—".into()),
                    ),
                    (
                        "Branch",
                        service
                            .location
                            .as_ref()
                            .map(|l| l.branch.clone())
                            .unwrap_or_else(|| "—".into()),
                    ),
                ];
                for (label, value) in fields {
                    let labelx = dx;
                    let valuex = dx + 77.;
                    r.txt(
                        label,
                        &r.small,
                        rect(labelx, y, valuex - 6., y + 18.),
                        th.subtle,
                    );
                    if label == "Command" {
                        let begin = y;
                        let text: Vec<_> = value.chars().collect();
                        let max = ((right - valuex) / 6.8).max(12.) as usize;
                        let total = text.chunks(max).len();
                        let lines = if state.full_cmd == Some(k) {
                            total.min(120)
                        } else {
                            total.min(2)
                        };
                        for (i, line) in text.chunks(max).take(lines).enumerate() {
                            let mut line = line.iter().collect::<String>();
                            if i + 1 == lines && lines < total {
                                line.push('…');
                            }
                            r.txt(&line, &r.mono, rect(valuex, y, right, y + 18.), th.muted);
                            y += 18.;
                        }
                        if lines == 0 {
                            y += 18.;
                        }
                        state.hits.push(Hit {
                            r: rect(valuex, begin, right, y),
                            click: Click::Command(k),
                        });
                    } else {
                        r.txt(&value, &r.mono, rect(valuex, y, right, y + 18.), th.muted);
                        y += 18.;
                    }
                }
                y += 6.;
                let btns = [
                    ("↗", Click::Open(k)),
                    ("⛓", Click::CopyUrl(k)),
                    ("▱", Click::Folder(k)),
                    ("LAN", Click::Lan(k)),
                    ("Log", Click::ManagedLog(k)),
                    ("↻", Click::ManagedRestart(k)),
                ];
                let mut bx = dx;
                for (label, click) in btns {
                    if (matches!(click, Click::Open(_) | Click::CopyUrl(_))
                        && url(service).is_none())
                        || (matches!(click, Click::Folder(_))
                            && service.root.cwd.is_none()
                            && service.location.is_none())
                        || (matches!(click, Click::Lan(_))
                            && portbar_core::issue::lan_urls(service, &snapshot.lan).is_empty())
                        || (matches!(click, Click::ManagedLog(_) | Click::ManagedRestart(_))
                            && managed_run(&snapshot, service).is_none())
                    {
                        continue;
                    }
                    let hitrect = rect(bx, y, bx + 29., y + 23.);
                    r.box_round(
                        hitrect,
                        5.,
                        if matches!(click, Click::Open(_)) {
                            th.accent
                        } else {
                            th.card
                        },
                    );
                    r.txt(
                        label,
                        &r.normal,
                        rect(bx + 8., y, bx + 29., y + 23.),
                        if matches!(click, Click::Open(_)) {
                            0xffffff
                        } else {
                            th.ink
                        },
                    );
                    state.hits.push(Hit { r: hitrect, click });
                    bx += 34.;
                }
                if crate::control::allowed(service) {
                    if bx > right - 86. {
                        y += 29.;
                    }
                    let stop = rect(right - 82., y, right - 32., y + 23.);
                    let force = rect(right - 30., y, right, y + 23.);
                    r.box_round(stop, 5., th.card);
                    r.box_round(force, 5., th.card);
                    r.txt(
                        "Stop",
                        &r.section,
                        rect(stop.left + 7., y, stop.right, y + 23.),
                        0xff5c57,
                    );
                    r.txt(
                        "▼",
                        &r.small,
                        rect(force.left + 9., y, force.right, y + 23.),
                        0xff5c57,
                    );
                    state.hits.push(Hit {
                        r: stop,
                        click: Click::Stop(k),
                    });
                    state.hits.push(Hit {
                        r: force,
                        click: Click::Force(k),
                    });
                }
                y += 32.;
            }
        }
        for stopped in snapshot
            .stopped
            .iter()
            .filter(|item| match (&item.project, &path) {
                (Some(a), Some(b)) => same_path(a, b),
                (None, None) => true,
                _ => false,
            })
            .filter(|item| {
                state.query.is_empty()
                    || format!("{} {:?}", item.name, item.ports)
                        .to_lowercase()
                        .contains(&state.query.to_lowercase())
            })
            .take(20)
        {
            r.dot(27., y + 14., 3., th.subtle);
            r.txt(
                &truncate(&stopped.name, 30),
                &r.small,
                rect(39., y + 1., w - 150., y + 29.),
                th.subtle,
            );
            let ports = stopped
                .ports
                .iter()
                .take(3)
                .map(|n| format!(":{n}"))
                .collect::<Vec<_>>()
                .join(" ");
            r.txt(
                &ports,
                &r.mono,
                rect(w - 150., y + 1., w - 66., y + 29.),
                th.subtle,
            );
            r.txt(
                "Stopped",
                &r.small,
                rect(w - 64., y + 1., w - 12., y + 29.),
                th.subtle,
            );
            y += 29.;
        }
    }
    r.target.PopAxisAlignedClip();
    let natural = y + state.scroll + 8.;
    state.limit = (natural - footer).max(0.);
    state.scroll = state.scroll.clamp(0., state.limit);
    if issues > 0 || snapshot.action.is_some() {
        r.line(0., footer, w, footer, th.divider, 1.);
        let label = snapshot
            .action
            .unwrap_or_else(|| format!("{issues} need attention"));
        r.txt("▲", &r.small, rect(14., footer + 5., 28., h - 4.), th.amber);
        r.txt(
            &label,
            &r.small,
            rect(31., footer + 3., w - 14., h - 3.),
            th.muted,
        );
    }
    r.target.EndDraw(None, None)?;
    let desired = (natural + if issues > 0 || had_footer { 33. } else { 0. })
        .clamp(126., state.prefs.panel_height.clamp(240, 900) as f32);
    if (desired - h).abs() > 3. {
        let _ = PostMessageW(
            hwnd,
            WM_FIT,
            WPARAM((desired * GetDpiForWindow(hwnd).max(96) as f32 / 96.) as usize),
            LPARAM(0),
        );
    }
    Ok(())
}

fn tray_key(s: &State, snapshot: &Snapshot) -> crate::tray_icon::IconKey {
    let mut dots = [0u8; 4];
    let mut group = std::collections::BTreeMap::<String, u8>::new();
    for service in snapshot.services.iter() {
        let project = service
            .location
            .as_ref()
            .map(|l| portbar_core::windows_path_key(&l.repo))
            .or_else(|| {
                service
                    .root
                    .cwd
                    .as_ref()
                    .map(|p| portbar_core::windows_path_key(p))
            })
            .unwrap_or_else(|| format!("other:{}", service.root.pid));
        let issue = snapshot.issues.get(&key(service)).is_some_and(|i| i.any());
        group
            .entry(project)
            .and_modify(|v| *v = (*v).max(if issue { 3 } else { 2 }))
            .or_insert(if issue { 3 } else { 2 });
    }
    for run in snapshot
        .runs
        .iter()
        .filter(|r| r.active() || r.status == "crashed")
    {
        let k = portbar_core::windows_path_key(&run.script.cwd);
        let v = if run.status == "crashed" { 3 } else { 2 };
        group.entry(k).and_modify(|a| *a = (*a).max(v)).or_insert(v);
    }
    let mut fill = 0;
    for p in s.prefs.pinned.iter().take(4) {
        let k = portbar_core::windows_path_key(p);
        dots[fill] = group.remove(&k).unwrap_or(1);
        fill += 1;
    }
    for (_, status) in group.into_iter().take(4 - fill) {
        dots[fill] = status;
        fill += 1;
    }
    crate::tray_icon::IconKey {
        mode: s.prefs.tray_mode.clone(),
        dots,
        count: if s.prefs.tray_mode == "count" {
            snapshot.services.len()
        } else {
            0
        },
    }
}
unsafe fn notify(hwnd: HWND, state: &mut State) {
    state.icon.hWnd = hwnd;
    let snapshot = snap(state);
    let count = snapshot.services.len();
    let label = wide(&format!(
        "Portbar — {count} running services{}",
        if !state.hotkey_registered {
            " · hotkey unavailable"
        } else {
            ""
        }
    ));
    state.icon.szTip = [0; 128];
    let n = label.len().min(128);
    state.icon.szTip[..n].copy_from_slice(&label[..n]);
    let new_key = tray_key(state, &snapshot);
    if state.icon_key.as_ref() != Some(&new_key) {
        let dynamic = if new_key.mode == "plain" {
            None
        } else {
            crate::tray_icon::render(&new_key)
        };
        let new_icon = dynamic.unwrap_or(state.default_icon);
        let prior = state.owned_icon;
        let old = state.icon.hIcon;
        state.icon.hIcon = new_icon;
        if Shell_NotifyIconW(NIM_MODIFY, &state.icon).as_bool() {
            state.owned_icon = dynamic;
            state.icon_key = Some(new_key);
            if let Some(h) = prior {
                let _ = DestroyIcon(h);
            }
        } else {
            state.icon.hIcon = old;
            if let Some(h) = dynamic {
                let _ = DestroyIcon(h);
            }
        }
    } else {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &state.icon);
    }
    let crashed = snapshot
        .runs
        .iter()
        .filter(|r| r.status == "crashed")
        .map(|r| r.id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let not_responding = snapshot
        .issues
        .iter()
        .filter(|(_, i)| i.not_responding)
        .map(|(k, _)| *k)
        .collect::<std::collections::BTreeSet<_>>();
    if state.notifications_ready && state.prefs.notifications {
        let alert = if let Some(id) = crashed.difference(&state.notified_runs).next() {
            state.last_alert = Some(id.clone());
            snapshot
                .runs
                .iter()
                .find(|r| &r.id == id)
                .map(|r| format!("{} crashed. Click to open its log.", r.script.name))
        } else if let Some(k) = not_responding.difference(&state.notified_services).next() {
            state.last_alert = None;
            snapshot
                .services
                .iter()
                .find(|s| key(s) == *k)
                .map(|s| format!("{} is not responding. Click to open Portbar.", s.kind.name))
        } else {
            None
        };
        if let Some(alert) = alert {
            let mut balloon = state.icon;
            balloon.uFlags = NIF_INFO;
            balloon.dwInfoFlags = NIIF_WARNING;
            let caption = wide("Portbar issue");
            let msg = wide(&truncate(&alert, 240));
            balloon.szInfoTitle = [0; 64];
            balloon.szInfoTitle[..caption.len()].copy_from_slice(&caption);
            balloon.szInfo = [0; 256];
            let n = msg.len().min(255);
            balloon.szInfo[..n].copy_from_slice(&msg[..n]);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &balloon);
        }
    }
    state.notified_runs = crashed;
    state.notified_services = not_responding;
    state.notifications_ready = true;
}

fn rgbref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
}
unsafe fn place_search(hwnd: HWND) {
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_err() {
        return;
    }
    let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
    if let Some(edit) = with_state(|s| s.search) {
        let _ = SetWindowPos(
            edit,
            HWND::default(),
            (40. * dpi) as i32,
            (49. * dpi) as i32,
            (rc.right - (75. * dpi) as i32).max(40),
            (21. * dpi) as i32,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}
unsafe fn install_hotkey(hwnd: HWND, text: &str) -> bool {
    let Some((mods, vk)) = portbar_core::issue::parse_hotkey(text) else {
        return false;
    };
    RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk).is_ok()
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
        let (pw, ph) = with_state(|s| {
            (
                s.prefs.panel_width.clamp(320, 650),
                s.prefs.panel_height.clamp(240, 900),
            )
        })
        .unwrap_or((440, 600));
        let w = (pw as f32 * dpi) as i32;
        let h = ((ph as f32 * dpi) as i32).min(info.rcWork.bottom - info.rcWork.top - 20);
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
        s.panel_visible.store(true, Ordering::Release);
        s.renderer = None;
    });
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    place_search(hwnd);
    if let Some(edit) = with_state(|s| s.search) {
        let _ = SetFocus(edit);
    }
    let _ = InvalidateRect(hwnd, None, false);
}
unsafe fn hide(hwnd: HWND) {
    with_state(|s| {
        s.opened = false;
        s.panel_visible.store(false, Ordering::Release);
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
    s.hits
        .iter()
        .rev()
        .find(|h| {
            (matches!(h.click, Click::Menu | Click::Add | Click::SearchClear)
                || (y >= 76. && y <= s.content_bottom))
                && h.has(x, y)
        })
        .map(|h| h.click)
}
unsafe fn copy_text(hwnd: HWND, s: &str) -> Result<(), String> {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        },
    };
    let ws = wide(s);
    OpenClipboard(hwnd).map_err(|e| e.to_string())?;
    let result = (|| {
        EmptyClipboard().map_err(|e| e.to_string())?;
        let h = GlobalAlloc(GMEM_MOVEABLE, ws.len() * 2).map_err(|e| e.to_string())?;
        let buf = GlobalLock(h);
        if buf.is_null() {
            let _ = GlobalFree(h);
            return Err("Clipboard allocation failed".into());
        }
        std::ptr::copy_nonoverlapping(ws.as_ptr(), buf.cast(), ws.len());
        let _ = GlobalUnlock(h);
        if let Err(e) = SetClipboardData(13, HANDLE(h.0)) {
            let _ = GlobalFree(h);
            return Err(e.to_string());
        }
        Ok(())
    })();
    let _ = CloseClipboard();
    result
}
unsafe fn choose_folder(hwnd: HWND) -> Option<std::path::PathBuf> {
    use windows::Win32::{
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
            SIGDN_FILESYSPATH,
        },
    };
    let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    if initialized.is_err() {
        return None;
    }
    let result = (|| {
        let dlg: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dlg.SetOptions(dlg.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        dlg.SetTitle(w!("Add a project")).ok()?;
        dlg.Show(hwnd).ok()?;
        let item = dlg.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok().map(std::path::PathBuf::from);
        CoTaskMemFree(Some(raw.0.cast()));
        path
    })();
    CoUninitialize();
    result
}

unsafe fn choose_icon(hwnd: HWND) -> Option<std::path::PathBuf> {
    use windows::Win32::{
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
            SIGDN_FILESYSPATH,
        },
    };
    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
        return None;
    }
    let selected = (|| {
        let dlg: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dlg.SetOptions(dlg.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .ok()?;
        dlg.SetTitle(w!("Choose a project icon")).ok()?;
        dlg.Show(hwnd).ok()?;
        let raw = dlg
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let p = raw.to_string().ok().map(std::path::PathBuf::from);
        CoTaskMemFree(Some(raw.0.cast()));
        p
    })();
    CoUninitialize();
    selected
}
unsafe fn reveal(hwnd: HWND, p: &std::path::Path) {
    let v = wide(&p.display().to_string());
    let _ = ShellExecuteW(
        hwnd,
        w!("open"),
        PCWSTR(v.as_ptr()),
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
}
unsafe fn terminal(hwnd: HWND, p: &std::path::Path) {
    let v = wide(&p.display().to_string());
    let _ = ShellExecuteW(
        hwnd,
        w!("open"),
        w!("cmd.exe"),
        PCWSTR::null(),
        PCWSTR(v.as_ptr()),
        SW_SHOWNORMAL,
    );
}
unsafe fn popup(hwnd: HWND, menu: HMENU) -> i32 {
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd);
    let id = TrackPopupMenu(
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
    id
}

fn managed_run<'a>(snapshot: &'a Snapshot, s: &Service) -> Option<&'a crate::runs::Run> {
    snapshot.runs.iter().find(|r| {
        r.active()
            && s.launchers
                .iter()
                .any(|p| p.pid == r.helper_pid && p.start_100ns == Some(r.helper_started))
    })
}
fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    portbar_core::windows_path_key(a) == portbar_core::windows_path_key(b)
}
fn project_scripts(
    path: &std::path::Path,
    p: &crate::prefs::Prefs,
) -> Vec<portbar_core::scripts::Script> {
    let mut result = portbar_core::scripts::package_scripts(path);
    result.extend(
        p.custom_scripts
            .iter()
            .filter(|s| same_path(&s.cwd, path))
            .cloned(),
    );
    result
}

const QR_CLASS: PCWSTR = w!("Portbar.Native.QR");
struct QrState {
    hwnd: HWND,
    url: String,
    code: qrcode::QrCode,
    renderer: Option<Renderer>,
}
thread_local! {static QR:RefCell<Option<QrState>>=const{RefCell::new(None)};}
unsafe fn show_lan(hwnd: HWND, service: &Service) {
    let urls = portbar_core::issue::lan_urls(service, &crate::lan::local_ipv4());
    if urls.is_empty() {
        show_message(hwnd,"LAN unavailable","This service is local-only or has no suitable IPv4 listener. Portbar does not change its bindings or firewall.",false);
        return;
    }
    let url = if urls.len() == 1 {
        urls[0].clone()
    } else {
        let Ok(m) = CreatePopupMenu() else {
            return;
        };
        with_state(|s| s.modal = true);
        for (i, url) in urls.iter().enumerate().take(32) {
            let b = wide(url);
            let _ = AppendMenuW(m, MF_STRING, i + 1, PCWSTR(b.as_ptr()));
        }
        let choice = popup(hwnd, m);
        if choice < 1 {
            return;
        }
        let Some(u) = urls.get(choice as usize - 1) else {
            return;
        };
        u.clone()
    };
    open_qr(hwnd, url);
}
unsafe fn open_qr(owner: HWND, url: String) {
    let Ok(code) = qrcode::QrCode::new(url.as_bytes()) else {
        return;
    };
    if let Some(h) = QR.with(|q| {
        let mut q = q.borrow_mut();
        q.as_mut().map(|s| {
            s.url = url.clone();
            s.code = qrcode::QrCode::new(url.as_bytes()).unwrap();
            s.hwnd
        })
    }) {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        let _ = InvalidateRect(h, None, false);
        return;
    }
    let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
        return;
    };
    let inst = HINSTANCE(module.0);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        hInstance: inst,
        lpszClassName: QR_CLASS,
        lpfnWndProc: Some(qr_proc),
        hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassExW(&wc);
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(monitor, &mut mi);
    let w = 350;
    let h = 390;
    let x = (mi.rcWork.left + mi.rcWork.right - w) / 2;
    let y = (mi.rcWork.top + mi.rcWork.bottom - h) / 2;
    let Ok(h) = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        QR_CLASS,
        w!("Portbar — open on phone"),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        w,
        h,
        HWND::default(),
        None,
        inst,
        None,
    ) else {
        return;
    };
    QR.with(|q| {
        *q.borrow_mut() = Some(QrState {
            hwnd: h,
            url,
            code,
            renderer: None,
        })
    });
    let _ = ShowWindow(h, SW_SHOW);
    let _ = SetForegroundWindow(h);
    let _ = InvalidateRect(h, None, false);
    let _ = owner;
}
unsafe extern "system" fn qr_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            QR.with(|q| {
                if let Some(s) = q.borrow_mut().as_mut() {
                    if s.renderer.is_none() {
                        s.renderer = Renderer::new(hwnd, false).ok();
                    }
                    if let Some(r) = s.renderer.as_ref() {
                        let th = theme();
                        r.target.BeginDraw();
                        r.target.Clear(Some(&color(th.bg)));
                        r.txt(
                            "Scan on your phone",
                            &r.title,
                            rect(15., 10., r.width - 15., 37.),
                            th.ink,
                        );
                        let n = s.code.width();
                        let scale = ((r.width - 45.).min(r.height - 125.) / (n + 8) as f32)
                            .floor()
                            .max(1.);
                        let size = (n + 8) as f32 * scale;
                        let x = ((r.width - size) / 2.).floor();
                        let y = 43.;
                        if let (Ok(white), Ok(black)) = (
                            r.target.CreateSolidColorBrush(&color(0xffffff), None),
                            r.target.CreateSolidColorBrush(&color(0x000000), None),
                        ) {
                            r.target
                                .FillRectangle(&rect(x, y, x + size, y + size), &white);
                            for row in 0..n {
                                for col in 0..n {
                                    if s.code[(col, row)] == qrcode::Color::Dark {
                                        let a = x + (col + 4) as f32 * scale;
                                        let b = y + (row + 4) as f32 * scale;
                                        r.target.FillRectangle(
                                            &rect(a, b, a + scale, b + scale),
                                            &black,
                                        );
                                    }
                                }
                            }
                        }
                        r.txt(
                            &s.url,
                            &r.mono,
                            rect(12., y + size + 5., r.width - 12., y + size + 28.),
                            th.ink,
                        );
                        r.box_round(
                            rect(18., r.height - 46., r.width - 18., r.height - 14.),
                            6.,
                            th.accent,
                        );
                        r.txt(
                            "Copy LAN URL",
                            &r.title,
                            rect(
                                r.width / 2. - 46.,
                                r.height - 45.,
                                r.width - 20.,
                                r.height - 14.,
                            ),
                            0xffffff,
                        );
                        if r.target.EndDraw(None, None).is_err() {
                            s.renderer = None;
                        }
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONUP => {
            let (_, y) = mouse(l, GetDpiForWindow(hwnd).max(96) as f32);
            QR.with(|q| {
                if let Some(s) = q.borrow().as_ref() {
                    if s.renderer.as_ref().is_some_and(|r| y >= r.height - 46.) {
                        let _ = copy_text(hwnd, &s.url);
                    }
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if w.0 == 27 {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_SIZE | WM_SETTINGCHANGE | WM_DPICHANGED => {
            QR.with(|q| {
                if let Some(s) = q.borrow_mut().as_mut() {
                    s.renderer = None
                }
            });
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            QR.with(|q| *q.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
unsafe fn show_message(hwnd: HWND, title: &str, message: &str, error: bool) {
    let title = wide(title);
    let message = wide(message);
    with_state(|s| s.modal = true);
    MessageBoxW(
        hwnd,
        PCWSTR(message.as_ptr()),
        PCWSTR(title.as_ptr()),
        MB_OK
            | if error {
                MB_ICONERROR
            } else {
                MB_ICONINFORMATION
            },
    );
    with_state(|s| s.modal = false);
}
unsafe fn start_script(hwnd: HWND, script: portbar_core::scripts::Script) {
    let text = wide(&format!(
        "Run '{}' in {}?\n\n{}",
        script.name,
        pretty_path(&script.cwd),
        truncate(&script.command, 500)
    ));
    with_state(|s| s.modal = true);
    let answer = MessageBoxW(
        hwnd,
        PCWSTR(text.as_ptr()),
        w!("Run project script"),
        MB_YESNO | MB_ICONQUESTION,
    );
    with_state(|s| s.modal = false);
    if answer != IDYES {
        return;
    }
    let cwd = script.cwd.clone();
    match crate::runs::start(script) {
        Ok(_) => {
            with_state(|s| {
                s.prefs.pin(cwd);
                let _ = s.prefs.save();
            });
        }
        Err(e) => show_message(hwnd, "Cannot run script", &e, true),
    }
    let _ = InvalidateRect(hwnd, None, false);
}
unsafe fn play_menu(hwnd: HWND, i: usize) {
    let Some((path, prefs)) =
        with_state(|s| s.paths.get(i).map(|p| (p.clone(), s.prefs.clone()))).flatten()
    else {
        return;
    };
    let scripts = project_scripts(&path, &prefs);
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    with_state(|s| s.modal = true);
    let _ = AppendMenuW(menu, MF_STRING, 1, w!("Add custom command…"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    if scripts.is_empty() {
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            0,
            w!("No package scripts found"),
        );
    }
    let star = CreatePopupMenu().ok();
    let mut count = 0;
    for (j, s) in scripts.iter().enumerate().take(128) {
        let buf = wide(&format!("Run {}", s.name));
        let _ = AppendMenuW(menu, MF_STRING, 100 + j, PCWSTR(buf.as_ptr()));
        count += 1;
        if let Some(star) = star {
            let buf = wide(&s.name);
            let checked = prefs
                .starred
                .iter()
                .any(|(p, name)| same_path(p, &path) && *name == s.name);
            let _ = AppendMenuW(
                star,
                MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED },
                300 + j,
                PCWSTR(buf.as_ptr()),
            );
        }
    }
    if let Some(star) = star {
        if count > 0 {
            let _ = AppendMenuW(menu, MF_POPUP, star.0 as usize, w!("Star / unstar script"));
        } else {
            let _ = DestroyMenu(star);
        }
    }
    match popup(hwnd, menu) {
        1 => {
            with_state(|s| s.modal = true);
            let fields = crate::forms::prompt(
                hwnd,
                "Add custom command",
                &[
                    ("Name", ""),
                    ("Command (PowerShell by default)", ""),
                    ("Stop command (optional PowerShell)", ""),
                    ("Shell: powershell / cmd", "powershell"),
                ],
            );
            with_state(|s| s.modal = false);
            if let Some(v) = fields {
                if v[0].trim().is_empty() || v[1].trim().is_empty() {
                    show_message(
                        hwnd,
                        "Custom command",
                        "Name and command are required.",
                        true,
                    );
                    return;
                }
                let script = portbar_core::scripts::Script {
                    name: v[0].trim().to_owned(),
                    command: v[1].clone(),
                    cwd: path.clone(),
                    kind: if v[3].eq_ignore_ascii_case("cmd") {
                        portbar_core::scripts::ScriptKind::Cmd
                    } else {
                        portbar_core::scripts::ScriptKind::PowerShell
                    },
                    stop: if v[2].trim().is_empty() {
                        None
                    } else {
                        Some(v[2].clone())
                    },
                };
                with_state(|s| {
                    s.prefs
                        .custom_scripts
                        .retain(|z| !(same_path(&z.cwd, &path) && z.name == script.name));
                    s.prefs.custom_scripts.push(script);
                    s.prefs.pin(path);
                    let _ = s.prefs.save();
                });
            }
        }
        j @ 100..=227 => {
            if let Some(s) = scripts.get((j - 100) as usize) {
                start_script(hwnd, s.clone());
            }
        }
        j @ 300..=427 => {
            if let Some(sc) = scripts.get((j - 300) as usize) {
                with_state(|s| {
                    if let Some(k) = s
                        .prefs
                        .starred
                        .iter()
                        .position(|(p, n)| same_path(p, &path) && *n == sc.name)
                    {
                        s.prefs.starred.remove(k);
                    } else {
                        s.prefs.starred.push((path.clone(), sc.name.clone()));
                        s.prefs.pin(path);
                    }
                    let _ = s.prefs.save();
                });
            }
        }
        _ => {}
    }
    let _ = InvalidateRect(hwnd, None, false);
}

const LOG_CLASS: PCWSTR = w!("Portbar.Native.Log");
struct LogState {
    hwnd: HWND,
    id: String,
    name: String,
    scroll: usize,
    renderer: Option<Renderer>,
}
thread_local! {static LOG:RefCell<Option<LogState>>=const{RefCell::new(None)};}
unsafe fn open_log(owner: HWND, id: &str, name: &str) {
    if let Some(hwnd) = LOG.with(|l| {
        let mut l = l.borrow_mut();
        l.as_mut().map(|s| {
            s.id = id.to_owned();
            s.name = name.to_owned();
            s.scroll = 0;
            s.hwnd
        })
    }) {
        let title = wide(&format!("Portbar — {name} log"));
        let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
        return;
    }
    let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
        return;
    };
    let inst = HINSTANCE(module.0);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        hInstance: inst,
        lpszClassName: LOG_CLASS,
        lpfnWndProc: Some(log_proc),
        hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassExW(&wc);
    let title = wide(&format!("Portbar — {name} log"));
    let mut rc = RECT::default();
    let _ = GetWindowRect(owner, &mut rc);
    let monitor = MonitorFromPoint(
        POINT {
            x: rc.left,
            y: rc.top,
        },
        MONITOR_DEFAULTTONEAREST,
    );
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(monitor, &mut info);
    let log_x = (rc.left - 670).clamp(
        info.rcWork.left,
        (info.rcWork.right - 660).max(info.rcWork.left),
    );
    let log_y = rc.top.clamp(
        info.rcWork.top,
        (info.rcWork.bottom - 440).max(info.rcWork.top),
    );
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        LOG_CLASS,
        PCWSTR(title.as_ptr()),
        WS_OVERLAPPEDWINDOW,
        log_x,
        log_y,
        660,
        440,
        HWND::default(),
        None,
        inst,
        None,
    ) else {
        return;
    };
    LOG.with(|l| {
        *l.borrow_mut() = Some(LogState {
            hwnd,
            id: id.to_owned(),
            name: name.to_owned(),
            scroll: 0,
            renderer: None,
        })
    });
    SetTimer(hwnd, 1, 500, None);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = InvalidateRect(hwnd, None, false);
}
unsafe extern "system" fn log_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            LOG.with(|slot| {
                let mut slot = slot.borrow_mut();
                if let Some(s) = slot.as_mut() {
                    if s.renderer.is_none() {
                        s.renderer = Renderer::new(hwnd, false).ok();
                    }
                    if let Some(r) = s.renderer.as_ref() {
                        let th = theme();
                        r.target.BeginDraw();
                        r.target.Clear(Some(&color(th.bg)));
                        r.txt(
                            &format!("{} — live log · Ctrl+C copy · scroll for history", s.name),
                            &r.title,
                            rect(14., 5., r.width - 10., 31.),
                            th.ink,
                        );
                        r.line(8., 33., r.width - 8., 33., th.divider, 1.);
                        let txt = crate::runs::log(&s.id);
                        let lines = txt.lines().collect::<Vec<_>>();
                        let count = ((r.height - 44.) / 16.).max(1.) as usize;
                        let end = lines
                            .len()
                            .saturating_sub(s.scroll.min(lines.len().saturating_sub(count)));
                        let start = end.saturating_sub(count);
                        let mut y = 38.;
                        let pal = [
                            0x333333, 0xef5350, 0x56d364, 0xe3b341, 0x58a6ff, 0xc678dd, 0x56b6c2,
                            0xe0e0e0, 0x999999, 0xff7b72, 0x7ee787, 0xf2cc60, 0xa5d6ff, 0xd2a8ff,
                            0x8bdbdf, 0xffffff,
                        ];
                        for line in &lines[start..end] {
                            let mut x = 12.;
                            for part in portbar_core::scripts::ansi_spans(line) {
                                let text = part.text.replace('\t', "    ");
                                if x >= r.width - 12. {
                                    break;
                                }
                                let n = text.chars().count();
                                let width = n as f32 * 6.65;
                                let c = part
                                    .foreground
                                    .map(|a| pal[a.min(15) as usize])
                                    .unwrap_or(th.ink);
                                r.txt(
                                    &text,
                                    &r.mono,
                                    rect(x, y, (x + width + 2.).min(r.width - 8.), y + 16.),
                                    c,
                                );
                                x += width;
                            }
                            y += 16.;
                        }
                        if lines.is_empty() {
                            r.txt(
                                "Waiting for output…",
                                &r.small,
                                rect(12., 40., r.width - 10., 66.),
                                th.muted,
                            );
                        }
                        if r.target.EndDraw(None, None).is_err() {
                            s.renderer = None;
                        }
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SIZE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            LOG.with(|l| {
                if let Some(s) = l.borrow_mut().as_mut() {
                    s.renderer = None;
                }
            });
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let d = ((w.0 >> 16) as u16 as i16) as i32;
            LOG.with(|l| {
                if let Some(s) = l.borrow_mut().as_mut() {
                    s.scroll = (s.scroll as i32 + d / 120 * 3).clamp(0, 2000) as usize;
                }
            });
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if w.0 == 27 {
                let _ = DestroyWindow(hwnd);
            } else if w.0 == 67
                && windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0
            {
                LOG.with(|l| {
                    if let Some(s) = l.borrow().as_ref() {
                        let txt = crate::runs::log(&s.id);
                        let _ = copy_text(hwnd, &txt);
                    }
                });
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            LOG.with(|l| *l.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
unsafe fn run_menu(hwnd: HWND, id: &str) {
    let Some(run) = crate::runs::list().into_iter().find(|r| r.id == id) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    with_state(|s| s.modal = true);
    let _ = AppendMenuW(menu, MF_STRING, 1, w!("View live log"));
    if run.active() {
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Stop script"));
        let _ = AppendMenuW(menu, MF_STRING, 3, w!("Force stop"));
        let _ = AppendMenuW(menu, MF_STRING, 4, w!("Restart script"));
    } else {
        let _ = AppendMenuW(menu, MF_STRING, 4, w!("Run again"));
    }
    let action = popup(hwnd, menu);
    if action == 1 {
        open_log(hwnd, &run.id, &run.script.name);
        return;
    }
    if action == 4 && !run.active() {
        start_script(hwnd, run.script);
        return;
    }
    managed_action(hwnd, &run, action);
}
unsafe fn managed_action(hwnd: HWND, run: &crate::runs::Run, action: i32) {
    if (2..=4).contains(&action) {
        with_state(|s| s.modal = true);
        let prompt = wide(&format!(
            "{} '{}' and its managed process tree?",
            match action {
                2 => "Stop",
                3 => "Force stop",
                _ => "Restart",
            },
            run.script.name
        ));
        let yes = MessageBoxW(
            hwnd,
            PCWSTR(prompt.as_ptr()),
            w!("Confirm managed script action"),
            MB_YESNO | MB_ICONWARNING,
        ) == IDYES;
        with_state(|s| s.modal = false);
        if yes {
            if let Err(e) = crate::runs::stop(&run.id, action == 3, action == 4) {
                show_message(hwnd, "Script action failed", &e, true);
            }
        }
    }
}

unsafe fn settings(hwnd: HWND) {
    let Some(p) = with_state(|s| s.prefs.clone()) else {
        return;
    };
    let yn = |b| if b { "yes" } else { "no" };
    let width = p.panel_width.to_string();
    let height = p.panel_height.to_string();
    let refresh = p.refresh_secs.to_string();
    let clear = p.clear_minutes.to_string();
    let forget = p.forget_hours.to_string();
    let started = crate::startup::enabled();
    let hidden = p.hidden_patterns.join(";");
    let pinned = p
        .pinned
        .iter()
        .map(|v| pretty_path(v))
        .collect::<Vec<_>>()
        .join("|");
    let general = [
        ("Start with Windows (yes/no)", yn(started)),
        ("Stop scripts on quit (yes/no)", yn(p.stop_on_quit)),
        ("Refresh interval seconds (1–10)", &refresh),
        ("Clear finished logs after minutes (0 = never)", &clear),
        ("Forget stopped services after hours", &forget),
        ("Global hotkey (Ctrl+Alt+P, etc.)", p.hotkey.as_str()),
        (
            "Crash and issue notifications (yes/no)",
            yn(p.notifications),
        ),
        ("Tray icon: grid / plain / count", p.tray_mode.as_str()),
        (
            "Check for GitHub updates daily (yes/no)",
            yn(p.check_updates),
        ),
    ];
    let panel = [
        ("Glassy background (yes/no)", yn(p.glass)),
        ("Compact density (yes/no)", yn(p.compact)),
        ("Show command (yes/no)", yn(p.show_command)),
        ("Show CPU sparkline (yes/no)", yn(p.show_sparkline)),
        ("Show memory (yes/no)", yn(p.show_memory)),
        ("Show uptime (yes/no)", yn(p.show_uptime)),
        ("Show project icons (yes/no)", yn(p.show_project_icons)),
        ("Show Other group (yes/no)", yn(p.show_other)),
        ("Panel width (320–650)", &width),
        ("Maximum panel height (240–900)", &height),
    ];
    let projects: [(&str, &str); 3] = [
        ("Pinned folders in order ( | separated )", &pinned),
        ("Hidden command patterns ( ; separated )", &hidden),
        (
            "Sort unpinned projects by last modified (yes/no)",
            yn(p.sort_recent),
        ),
    ];
    with_state(|s| s.modal = true);
    let result = crate::forms::prompt_tabbed(
        hwnd,
        "Portbar Settings",
        &[
            ("General", &general),
            ("Panel", &panel),
            ("Projects", &projects),
        ],
    );
    with_state(|s| s.modal = false);
    if let Some(v) = result {
        if v.len() != 22 {
            return;
        }
        let flag = |i: usize| v[i].eq_ignore_ascii_case("yes");
        if flag(0) != started {
            if let Err(e) = crate::startup::set_enabled(flag(0)) {
                show_message(hwnd, "Startup settings", &e, true);
            }
        }
        let changed_hotkey = if v[5].trim() != p.hotkey {
            let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
            if install_hotkey(hwnd, v[5].trim()) {
                Some(v[5].trim().to_owned())
            } else {
                let _ = install_hotkey(hwnd, &p.hotkey);
                show_message(
                    hwnd,
                    "Hotkey unavailable",
                    "Invalid or already registered. Previous hotkey retained.",
                    true,
                );
                None
            }
        } else {
            None
        };
        let result = with_state(|s| {
            if let Some(h) = changed_hotkey {
                s.prefs.hotkey = h;
                s.hotkey_registered = true;
            }
            s.prefs.notifications = flag(6);
            s.prefs.check_updates = flag(8);
            s.update_enabled
                .store(s.prefs.check_updates, Ordering::Release);

            s.prefs.tray_mode = if ["grid", "plain", "count"].contains(&v[7].trim()) {
                v[7].trim().to_owned()
            } else {
                p.tray_mode.clone()
            };

            s.prefs.stop_on_quit = flag(1);
            s.prefs.refresh_secs = v[2].parse::<u32>().unwrap_or(p.refresh_secs).clamp(1, 10);
            s.prefs.clear_minutes = v[3].parse::<u32>().unwrap_or(p.clear_minutes).min(10080);
            s.prefs.forget_hours = v[4].parse::<u32>().unwrap_or(p.forget_hours).clamp(1, 720);
            s.prefs.glass = flag(9);
            s.prefs.compact = flag(10);
            s.prefs.show_command = flag(11);
            s.prefs.show_sparkline = flag(12);
            s.prefs.show_memory = flag(13);
            s.prefs.show_uptime = flag(14);
            s.prefs.show_project_icons = flag(15);
            s.prefs.show_other = flag(16);
            s.prefs.panel_width = v[17]
                .parse::<u32>()
                .unwrap_or(p.panel_width)
                .clamp(320, 650);
            s.prefs.panel_height = v[18]
                .parse::<u32>()
                .unwrap_or(p.panel_height)
                .clamp(240, 900);
            s.prefs.pinned.clear();
            for path in v[19]
                .split('|')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .take(128)
            {
                let p = std::path::PathBuf::from(path);
                if p.is_dir() {
                    s.prefs.pin(p);
                }
            }
            s.prefs.hidden_patterns = v[20]
                .split(';')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .take(64)
                .map(str::to_owned)
                .collect();
            s.prefs.sort_recent = flag(21);
            s.refresh.store(s.prefs.refresh_secs, Ordering::Release);
            s.retention.store(s.prefs.clear_minutes, Ordering::Release);
            s.forget.store(s.prefs.forget_hours, Ordering::Release);
            s.renderer = None;
            s.prefs.save()
        });
        if let Some(Err(e)) = result {
            show_message(hwnd, "Settings not saved", &e, true);
        }
        position(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn update_worker(
    shared: Arc<Mutex<Snapshot>>,
    running: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    request: Arc<AtomicBool>,
    hwnd: usize,
) {
    let mut last: Option<Instant> = None;
    while running.load(Ordering::Acquire) {
        if request.swap(false, Ordering::AcqRel)
            || (enabled.load(Ordering::Acquire)
                && last.is_none_or(|t| t.elapsed() >= Duration::from_secs(86400)))
        {
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                s.update_checking = true;
            }
            let result = crate::updater::check();
            last = Some(Instant::now());
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                s.update_checking = false;
                match result {
                    Ok(Some(update)) => {
                        s.update_message = Some(format!("Version {} available", update.label()));
                        s.update = Some(update);
                    }
                    Ok(None) => {
                        s.update = None;
                        s.update_message = Some("You're up to date".into());
                    }
                    Err(e) => {
                        s.update_message = Some(format!("Update check failed: {e}"));
                    }
                }
            }
            unsafe {
                let _ = PostMessageW(HWND(hwnd as *mut _), WM_UPDATE, WPARAM(0), LPARAM(0));
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}
unsafe fn begin_update(hwnd: HWND) {
    let Some((update, shared)) =
        with_state(|s| snap(s).update.map(|v| (v, s.shared.clone()))).flatten()
    else {
        return;
    };
    if crate::runs::list().iter().any(|r| r.active()) {
        show_message(hwnd,"Stop managed scripts first","Portbar cannot replace its executable while a managed supervisor is using it. Stop your managed runs before installing.",false);
        return;
    }
    with_state(|s| s.modal = true);
    let msg=wide(&format!("Install Portbar {} from the official GitHub repository? The executable will be SHA-256 verified, a backup retained, and Portbar restarted.",update.label()));
    let yes = MessageBoxW(
        hwnd,
        PCWSTR(msg.as_ptr()),
        w!("Install Portbar update"),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    ) == IDYES;
    with_state(|s| s.modal = false);
    if !yes {
        return;
    }
    {
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        if g.installing {
            return;
        }
        g.installing = true;
        g.update_message = Some("Downloading verified update…".into());
    }
    let id = hwnd.0 as usize;
    thread::spawn(move || {
        let result = crate::updater::prepare(&update);
        {
            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
            g.installing = false;
            match result {
                Ok(prepared) => {
                    g.prepared = Some(prepared);
                    g.update_message = Some("Verified update ready".into());
                }
                Err(e) => g.update_message = Some(format!("Update failed: {e}")),
            }
        }
        unsafe {
            let _ = PostMessageW(HWND(id as *mut _), WM_UPDATE_READY, WPARAM(0), LPARAM(0));
        }
    });
}
unsafe fn toggles(hwnd: HWND) {
    with_state(|s| s.modal = true);
    let Some(p) = with_state(|s| s.prefs.clone()) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else {
        with_state(|s| s.modal = false);
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, 1, w!("Add a project…"));
    let _ = AppendMenuW(menu, MF_STRING, 3, w!("Settings…"));
    let _ = AppendMenuW(menu, MF_STRING, 4, w!("Clear finished runs"));
    let status = with_state(|s| snap(s)).unwrap_or_default();
    if let Some(update) = status.update.as_ref() {
        let text = wide(&format!("Install update v{}", update.label()));
        let _ = AppendMenuW(
            menu,
            MF_STRING
                | if status.installing {
                    MF_GRAYED
                } else {
                    MF_UNCHECKED
                },
            7,
            PCWSTR(text.as_ptr()),
        );
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING
            | if status.update_checking {
                MF_GRAYED
            } else {
                MF_UNCHECKED
            },
        8,
        w!("Check for updates"),
    );
    if let Some(msg) = status.update_message.as_ref() {
        let text = wide(&truncate(msg, 60));
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(text.as_ptr()));
    }

    let _ = AppendMenuW(menu, MF_STRING, 5, w!("Refresh now"));
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        6,
        if p.sort_recent {
            w!("Sort by name")
        } else {
            w!("Sort by last modified")
        },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    for (id, label, checked) in [
        (11, "Compact density", p.compact),
        (12, "Show command", p.show_command),
        (13, "Show CPU sparkline", p.show_sparkline),
        (14, "Show memory", p.show_memory),
        (15, "Show uptime", p.show_uptime),
        (16, "Show project icons", p.show_project_icons),
        (17, "Show Other group", p.show_other),
        (18, "Glassy background", p.glass),
        (19, "Start with Windows", crate::startup::enabled()),
    ] {
        let buf = wide(label);
        let _ = AppendMenuW(
            menu,
            MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED },
            id,
            PCWSTR(buf.as_ptr()),
        );
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 2, w!("Quit portbar"));
    match popup(hwnd, menu) {
        1 => action(hwnd, Click::Add),
        2 => action(hwnd, Click::Quit),
        3 => settings(hwnd),
        4 => {
            with_state(|s| s.modal = true);
            let yes = MessageBoxW(
                hwnd,
                w!("Remove finished Portbar run records and their saved logs?"),
                w!("Clear finished runs"),
                MB_YESNO | MB_ICONWARNING,
            ) == IDYES;
            with_state(|s| s.modal = false);
            if yes {
                with_state(|s| s.clear_history.store(true, Ordering::Release));
                if let Err(e) = crate::runs::clear_finished() {
                    show_message(hwnd, "Clear runs", &e, true);
                }
            }
        }
        5 => {
            with_state(|s| s.refresh_now.store(true, Ordering::Release));
        }
        6 => {
            with_state(|s| {
                s.prefs.sort_recent = !s.prefs.sort_recent;
                let _ = s.prefs.save();
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        7 => begin_update(hwnd),
        8 => {
            with_state(|s| {
                s.update_now.store(true, Ordering::Release);
            });
        }
        19 => toggle_startup(hwnd),
        id @ 11..=18 => {
            with_state(|s| {
                match id {
                    11 => s.prefs.compact = !s.prefs.compact,
                    12 => s.prefs.show_command = !s.prefs.show_command,
                    13 => s.prefs.show_sparkline = !s.prefs.show_sparkline,
                    14 => s.prefs.show_memory = !s.prefs.show_memory,
                    15 => s.prefs.show_uptime = !s.prefs.show_uptime,
                    16 => s.prefs.show_project_icons = !s.prefs.show_project_icons,
                    17 => s.prefs.show_other = !s.prefs.show_other,
                    18 => {
                        s.prefs.glass = !s.prefs.glass;
                        s.renderer = None;
                    }
                    _ => {}
                }
                let _ = s.prefs.save();
                s.scroll = 0.;
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        _ => {}
    }
}
unsafe fn project_menu(hwnd: HWND, index: usize) {
    let Some((path, pinned)) = with_state(|s| {
        s.paths
            .get(index)
            .map(|p| (p.clone(), s.prefs.is_pinned(p)))
    })
    .flatten() else {
        return;
    };
    with_state(|s| s.modal = true);
    let Ok(menu) = CreatePopupMenu() else {
        with_state(|s| s.modal = false);
        return;
    };
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        1,
        if pinned {
            w!("Unpin")
        } else {
            w!("Pin to Top")
        },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 2, w!("Open folder"));
    let _ = AppendMenuW(menu, MF_STRING, 3, w!("Open in terminal"));
    let _ = AppendMenuW(menu, MF_STRING, 4, w!("Project scripts"));
    let _ = AppendMenuW(menu, MF_STRING, 5, w!("Move pin up"));
    let _ = AppendMenuW(menu, MF_STRING, 6, w!("Move pin down"));
    let _ = AppendMenuW(menu, MF_STRING, 7, w!("Choose custom project icon…"));
    let _ = AppendMenuW(menu, MF_STRING, 8, w!("Use automatic project icon"));
    let _ = AppendMenuW(menu, MF_STRING, 9, w!("Use framework brand icon"));
    let _ = AppendMenuW(menu, MF_STRING, 10, w!("Hide project icon"));
    match popup(hwnd, menu) {
        1 => {
            with_state(|s| {
                if pinned {
                    s.prefs.unpin(&path)
                } else {
                    s.prefs.pin(path)
                }
                let _ = s.prefs.save();
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        2 => reveal(hwnd, &path),
        3 => terminal(hwnd, &path),
        4 => play_menu(hwnd, index),
        n @ 5..=6 => {
            with_state(|s| {
                if let Some(k) = s.prefs.pinned.iter().position(|p| same_path(p, &path)) {
                    let j = if n == 5 {
                        k.saturating_sub(1)
                    } else {
                        (k + 1).min(s.prefs.pinned.len() - 1)
                    };
                    s.prefs.pinned.swap(k, j);
                    let _ = s.prefs.save();
                }
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        7 => {
            with_state(|s| s.modal = true);
            let file = choose_icon(hwnd);
            with_state(|s| s.modal = false);
            if let Some(file) = file {
                with_state(|s| {
                    s.prefs
                        .project_icon_modes
                        .retain(|(p, _)| !same_path(p, &path));
                    s.prefs
                        .project_icon_files
                        .retain(|(p, _)| !same_path(p, &path));
                    s.prefs.project_icon_files.push((path.clone(), file));
                    let _ = s.prefs.save();
                    s.renderer = None;
                });
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        8 => {
            with_state(|s| {
                s.prefs
                    .project_icon_modes
                    .retain(|(p, _)| !same_path(p, &path));
                s.prefs
                    .project_icon_files
                    .retain(|(p, _)| !same_path(p, &path));
                let _ = s.prefs.save();
                s.renderer = None;
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        n @ 9..=10 => {
            with_state(|s| {
                s.prefs
                    .project_icon_modes
                    .retain(|(p, _)| !same_path(p, &path));
                s.prefs.project_icon_modes.push((
                    path.clone(),
                    if n == 9 { "brand".into() } else { "off".into() },
                ));
                let _ = s.prefs.save();
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        _ => {}
    }
}
unsafe fn toggle_startup(hwnd: HWND) {
    if let Err(err) = crate::startup::set_enabled(!crate::startup::enabled()) {
        let msg = wide(&err);
        with_state(|s| s.modal = true);
        MessageBoxW(
            hwnd,
            PCWSTR(msg.as_ptr()),
            w!("Portbar startup"),
            MB_OK | MB_ICONERROR,
        );
        with_state(|s| s.modal = false);
    }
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
        let _ = AppendMenuW(menu, MF_STRING, 7, w!("Copy URL"));
        let _ = AppendMenuW(menu, MF_STRING, 8, w!("Copy PID"));
        let _ = AppendMenuW(menu, MF_STRING, 9, w!("Copy command"));
        let _ = AppendMenuW(menu, MF_STRING, 14, w!("LAN URL / QR"));
        if with_state(|st| managed_run(&snap(st), s).is_some()).unwrap_or(false) {
            let _ = AppendMenuW(menu, MF_STRING, 17, w!("Open managed log"));
            let _ = AppendMenuW(menu, MF_STRING, 18, w!("Restart managed script"));
        }
        let _ = AppendMenuW(menu, MF_STRING, 15, w!("Hide this command"));
        if s.location.is_some() {
            let _ = AppendMenuW(menu, MF_STRING, 16, w!("Pin / unpin project"));
        }
        if s.root.cwd.is_some() {
            let _ = AppendMenuW(menu, MF_STRING, 10, w!("Open folder"));
            let _ = AppendMenuW(menu, MF_STRING, 11, w!("Open in terminal"));
        }
        if crate::control::allowed(s) {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, 3, w!("Stop service"));
            let _ = AppendMenuW(menu, MF_STRING, 4, w!("Force stop"));
        }
    } else {
        let _ = AppendMenuW(menu, MF_STRING, 5, w!("Open Portbar"));
        let _ = AppendMenuW(menu, MF_STRING, 12, w!("Preferences"));
        let _ = AppendMenuW(
            menu,
            MF_STRING
                | if crate::startup::enabled() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            13,
            w!("Start with Windows"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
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
            7 => action(hwnd, Click::CopyUrl(k)),
            8 => {
                let _ = copy_text(hwnd, &s.root.pid.to_string());
            }
            9 => {
                let _ = copy_text(hwnd, &s.root.command);
            }
            10 => action(hwnd, Click::Folder(k)),
            14 => action(hwnd, Click::Lan(k)),
            17 => action(hwnd, Click::ManagedLog(k)),
            18 => action(hwnd, Click::ManagedRestart(k)),
            15 => {
                if !s.root.command.is_empty() {
                    with_state(|state| {
                        if !state.prefs.hidden_patterns.contains(&s.root.command) {
                            state.prefs.hidden_patterns.push(s.root.command.clone());
                            let _ = state.prefs.save();
                        }
                    });
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            16 => {
                if let Some(p) = s.location.as_ref().map(|l| l.repo.clone()) {
                    with_state(|st| {
                        if st.prefs.is_pinned(&p) {
                            st.prefs.unpin(&p)
                        } else {
                            st.prefs.pin(p)
                        }
                        let _ = st.prefs.save();
                    });
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            11 => {
                if let Some(p) = s.root.cwd.as_deref() {
                    terminal(hwnd, p);
                }
            }
            _ => {}
        }
    } else {
        match command {
            5 => show(hwnd),
            12 => {
                show(hwnd);
                toggles(hwnd);
            }
            13 => toggle_startup(hwnd),
            6 => action(hwnd, Click::Quit),
            _ => {}
        }
    }
}
unsafe fn action(hwnd: HWND, c: Click) {
    match c {
        Click::Quit => {
            if with_state(|s| s.prefs.stop_on_quit).unwrap_or(false) {
                let runs = crate::runs::list()
                    .into_iter()
                    .filter(|r| r.active())
                    .collect::<Vec<_>>();
                if !runs.is_empty() {
                    with_state(|s| s.modal = true);
                    let yes = MessageBoxW(
                        hwnd,
                        w!("Stop all Portbar-managed scripts before quitting?"),
                        w!("Confirm quit"),
                        MB_YESNO | MB_ICONWARNING,
                    ) == IDYES;
                    with_state(|s| s.modal = false);
                    if !yes {
                        return;
                    }
                    for r in runs {
                        let _ = crate::runs::stop(&r.id, false, false);
                    }
                }
            }
            let _ = DestroyWindow(hwnd);
        }
        Click::Menu => toggles(hwnd),
        Click::ManagedLog(k) | Click::ManagedRestart(k) => {
            let run = with_state(|s| {
                let snapshot = snap(s);
                service(s, k).and_then(|svc| managed_run(&snapshot, &svc).cloned())
            })
            .flatten();
            if let Some(r) = run {
                if matches!(c, Click::ManagedLog(_)) {
                    open_log(hwnd, &r.id, &r.script.name);
                } else {
                    managed_action(hwnd, &r, 4);
                }
            }
        }
        Click::SearchClear => {
            if let Some(edit) = with_state(|s| s.search) {
                let _ = SetWindowTextW(edit, w!(""));
                let _ = SetFocus(edit);
            }
        }
        Click::Lan(k) => {
            if let Some(s) = with_state(|s| service(s, k)).flatten() {
                show_lan(hwnd, &s);
            }
        }
        Click::Add => {
            with_state(|s| s.modal = true);
            if let Some(path) = choose_folder(hwnd) {
                with_state(|s| {
                    s.prefs.pin(path);
                    let _ = s.prefs.save();
                    s.scroll = 0.;
                });
            }
            with_state(|s| s.modal = false);
            let _ = InvalidateRect(hwnd, None, false);
        }
        Click::Project(i) => project_menu(hwnd, i),
        Click::Play(i) => play_menu(hwnd, i),
        Click::RunMenu(i) => {
            if let Some(id) = with_state(|s| s.run_ids.get(i).cloned()).flatten() {
                run_menu(hwnd, &id);
            }
        }
        Click::Favorite(_, i) => {
            if let Some(script) = with_state(|s| s.favorite_scripts.get(i).cloned()).flatten() {
                start_script(hwnd, script);
            }
        }
        Click::Service(k) | Click::Details(k) => {
            with_state(|s| {
                s.detail = if s.detail == Some(k) { None } else { Some(k) };
                s.full_cmd = None;
            });
            let _ = InvalidateRect(hwnd, None, false);
        }
        Click::Command(k) => {
            with_state(|s| s.full_cmd = if s.full_cmd == Some(k) { None } else { Some(k) });
            let _ = InvalidateRect(hwnd, None, false);
        }
        Click::Folder(k) => {
            if let Some(s) = with_state(|s| service(s, k)).flatten() {
                if let Some(p) = s
                    .location
                    .as_ref()
                    .map(|l| l.worktree.as_path())
                    .or(s.root.cwd.as_deref())
                {
                    reveal(hwnd, p);
                }
            }
        }
        Click::CopyUrl(k) => {
            if let Some(s) = with_state(|s| service(s, k)).flatten() {
                if let Some(u) = url(&s) {
                    let _ = copy_text(hwnd, &u);
                }
            }
        }
        Click::Port(k, port) => {
            if let Some(s) = with_state(|s| service(s, k)).flatten() {
                if let Some(ep) = s
                    .endpoints
                    .iter()
                    .find(|p| p.protocol == "TCP" && p.port == port)
                {
                    let host = if ep.address == "::" || ep.address == "::1" {
                        "[::1]"
                    } else {
                        "localhost"
                    };
                    let u = wide(&format!("http://{host}:{port}"));
                    let _ = ShellExecuteW(
                        hwnd,
                        w!("open"),
                        PCWSTR(u.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
            }
        }
        Click::Open(k) => {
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
                }
            }
        }
        Click::Stop(k) | Click::Force(k) => {
            let run = with_state(|s| {
                let snapshot = snap(s);
                service(s, k).and_then(|svc| managed_run(&snapshot, &svc).cloned())
            })
            .flatten();
            if let Some(run) = run {
                managed_action(hwnd, &run, if matches!(c, Click::Force(_)) { 3 } else { 2 });
                return;
            }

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
                    let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                    g.action = Some("Stopping verified service…".into());
                    g.action_at = Some(Instant::now());
                }
                thread::spawn(move || {
                    let result = crate::control::stop(s, force).unwrap_or_else(|e| e);
                    {
                        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                        g.action = Some(result);
                        g.action_at = Some(Instant::now());
                    }
                    let _ =
                        PostMessageW(HWND(id as *mut _), WM_ACTION_RESULT, WPARAM(0), LPARAM(0));
                });
            }
        }
    }
}
thread_local! {static UI_TEST_RESULT:RefCell<Option<Result<(),String>>>=const{RefCell::new(None)};}
unsafe fn native_ui_test(hwnd: HWND) -> Result<(), String> {
    let (edit, registered, ready, rendered) = with_state(|s| {
        (
            s.search,
            s.hotkey_registered,
            snap(s).ready,
            s.renderer.is_some(),
        )
    })
    .ok_or("UI state unavailable")?;
    if !registered {
        return Err("Global hotkey registration failed (possibly conflict)".into());
    }
    if !ready || !rendered {
        return Err("Scanner or Direct2D panel did not initialize".into());
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return Err("QA panel is not visible".into());
    }
    SetWindowTextW(edit, w!("__portbar_test_search__")).map_err(|e| e.to_string())?;
    if with_state(|s| s.query != "__portbar_test_search__").unwrap_or(true) {
        return Err("Native edit did not deliver search change".into());
    }
    let _ = SetWindowTextW(edit, w!(""));
    let code = qrcode::QrCode::new(b"http://192.168.0.1:3000").map_err(|e| e.to_string())?;
    if code.width() < 21 {
        return Err("QR matrix invalid".into());
    }
    // Exercise the registered hotkey's own message path and panel lifecycle.
    hide(hwnd);
    if IsWindowVisible(hwnd).as_bool() {
        return Err("Panel failed to hide".into());
    }
    show(hwnd);
    if !IsWindowVisible(hwnd).as_bool() {
        return Err("Panel failed to reopen".into());
    }
    let mut acrylic = 0i32;
    let valid = windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        (&mut acrylic as *mut i32).cast(),
        4,
    )
    .is_ok();
    println!("PASS native edit search change, Direct2D paint, hotkey registered, hide/reopen, QR matrix; DWM backdrop={acrylic}, DWM attribute supported={valid}");
    Ok(())
}
pub fn run_ui_test() -> Result<(), String> {
    run_impl(true, false, true)?;
    UI_TEST_RESULT.with(|r| {
        r.borrow_mut()
            .take()
            .unwrap_or(Err("UI test did not complete".into()))
    })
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
        WM_TIMER if w.0 == UI_TEST_TIMER => {
            let _ = KillTimer(hwnd, UI_TEST_TIMER);
            let outcome = native_ui_test(hwnd);
            UI_TEST_RESULT.with(|r| *r.borrow_mut() = Some(outcome));
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_SHOW => {
            show(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if w.0 as i32 == HOTKEY_ID {
                show(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if w.0 & 0xffff == SEARCH_ID && (w.0 >> 16) & 0xffff == EN_CHANGE as usize {
                with_state(|s| {
                    let mut text = [0u16; 257];
                    let n = GetWindowTextW(s.search, &mut text);
                    s.query = String::from_utf16_lossy(&text[..n.max(0) as usize]);
                    s.scroll = 0.;
                });
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let th = theme();
            let dc = HDC(w.0 as *mut _);
            let bg = rgbref(th.card);
            let _ = SetTextColor(dc, rgbref(th.ink));
            let _ = SetBkColor(dc, bg);
            SEARCH_BRUSH.with(|cache| {
                let mut cache = cache.borrow_mut();
                if cache.as_ref().is_none_or(|(old, _)| *old != bg) {
                    if let Some((_, h)) = cache.take() {
                        let _ = DeleteObject(h);
                    }
                    *cache = Some((bg, CreateSolidBrush(bg)));
                }
                LRESULT(cache.as_ref().unwrap().1 .0 as isize)
            })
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
                NIN_BALLOONUSERCLICK => {
                    show(hwnd);
                    if let Some(id) = with_state(|s| s.last_alert.clone()).flatten() {
                        if let Some(run) = crate::runs::list().iter().find(|r| r.id == id) {
                            open_log(hwnd, &run.id, &run.script.name);
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_UPDATE_READY => {
            let prepared = with_state(|s| {
                s.shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .prepared
                    .take()
            })
            .flatten();
            if let Some(p) = prepared {
                if crate::runs::list().iter().any(|r| r.active()) {
                    show_message(hwnd,"Update paused","A managed script started while downloading. Stop managed scripts and retry the update.",false);
                } else {
                    match crate::updater::launch_helper(&p) {
                        Ok(()) => {
                            let _ = DestroyWindow(hwnd);
                        }
                        Err(e) => show_message(hwnd, "Update failed", &e, true),
                    }
                }
            } else if let Some(msg) = with_state(|s| snap(s).update_message).flatten() {
                show_message(hwnd, "Update failed", &msg, true);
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
            place_search(hwnd);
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
        WM_FIT => {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_ok() {
                let pt = POINT {
                    x: r.left,
                    y: r.bottom - 1,
                };
                let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    let height =
                        (w.0 as i32).min((info.rcWork.bottom - info.rcWork.top - 20).max(126));
                    if (r.bottom - r.top - height).abs() > 2 {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            r.left,
                            r.bottom - height,
                            r.right - r.left,
                            height,
                            SWP_NOACTIVATE,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            with_state(|s| {
                s.renderer = None;
                SEARCH_BRUSH.with(|b| {
                    if let Some((_, h)) = b.borrow_mut().take() {
                        let _ = DeleteObject(h);
                    }
                });
            });
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse(l, GetDpiForWindow(hwnd).max(96) as f32);
            let candidate = with_state(|s| {
                if let Some(Click::Project(i)) = hit(s, x, y) {
                    s.paths.get(i).filter(|p| s.prefs.is_pinned(p)).cloned()
                } else {
                    None
                }
            })
            .flatten();
            if let Some(p) = candidate {
                with_state(|s| s.drag_pin = Some((p, y)));
                let _ = SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_state(|s| s.drag_pin = None);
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
            let drag = with_state(|s| s.drag_pin.take()).flatten();
            if let Some((from, begin)) = drag {
                let _ = ReleaseCapture();
                if (y - begin).abs() > 8. {
                    with_state(|s| {
                        if let Some(Click::Project(i)) = hit(s, x, y) {
                            if let Some(to) = s.paths.get(i) {
                                if let (Some(a), Some(b)) = (
                                    s.prefs.pinned.iter().position(|p| same_path(p, &from)),
                                    s.prefs.pinned.iter().position(|p| same_path(p, to)),
                                ) {
                                    let p = s.prefs.pinned.remove(a);
                                    s.prefs.pinned.insert(b, p);
                                    let _ = s.prefs.save();
                                }
                            }
                        }
                    });
                    let _ = InvalidateRect(hwnd, None, false);
                    return LRESULT(0);
                }
            }
            if let Some(c) = with_state(|s| hit(s, x, y)).flatten() {
                action(hwnd, c);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = mouse(l, GetDpiForWindow(hwnd).max(96) as f32);
            let k = with_state(|s| match hit(s, x, y) {
                Some(
                    Click::Service(k)
                    | Click::Details(k)
                    | Click::Port(k, _)
                    | Click::Open(k)
                    | Click::Stop(k),
                ) => Some(k),
                _ => None,
            })
            .flatten();
            if k.is_some() {
                context(hwnd, k);
            } else if let Some(Click::Project(i)) = with_state(|s| hit(s, x, y)).flatten() {
                project_menu(hwnd, i);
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
            let allow = with_state(|s| !s.modal && s.opened && !s.qa).unwrap_or(false);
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
                if let Some(h) = s.owned_icon.take() {
                    let _ = DestroyIcon(h);
                }
                SEARCH_BRUSH.with(|b| {
                    if let Some((_, h)) = b.borrow_mut().take() {
                        let _ = DeleteObject(h);
                    }
                });
            });
            let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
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
fn worker(
    shared: Arc<Mutex<Snapshot>>,
    running: Arc<AtomicBool>,
    refresh: Arc<AtomicU32>,
    retention: Arc<AtomicU32>,
    forget: Arc<AtomicU32>,
    refresh_now: Arc<AtomicBool>,
    clear_history: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    hwnd: usize,
) {
    let mut scanner = portbar_windows::Scanner::default();
    let mut prior = BTreeMap::new();
    let mut last = Instant::now();
    let mut history: BTreeMap<Key, VecDeque<f32>> = BTreeMap::new();
    let mut cpu = portbar_core::issue::CpuTracker::default();
    let mut previous = BTreeMap::<Key, StoppedService>::new();
    let mut stopped = Vec::<StoppedService>::new();
    let mut probes: BTreeMap<SocketAddr, (Key, Instant, bool)> = BTreeMap::new();
    let mut lan = vec![];
    let mut lan_checked: Option<Instant> = None;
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
                // Match the upstream dev-focused panel while leaving the raw scanner complete.
                services.retain(portbar_core::is_panel_candidate);
                let now = Instant::now();
                let mut current = BTreeMap::new();
                let mut modified = BTreeMap::new();
                for s in &services {
                    let project = s.location.as_ref().map(|l| l.repo.clone());
                    if let Some(p) = project.as_ref() {
                        let k = portbar_core::windows_path_key(p);
                        if modified.len() < 128 && !modified.contains_key(&k) {
                            let t = std::fs::metadata(p)
                                .and_then(|m| m.modified())
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|t| t.as_secs())
                                .unwrap_or(0);
                            modified.insert(k, t);
                        }
                    }
                    let ports = s
                        .endpoints
                        .iter()
                        .filter(|e| e.protocol == "TCP")
                        .map(|e| e.port)
                        .take(16)
                        .collect();
                    current.insert(
                        key(s),
                        StoppedService {
                            name: s.kind.name.clone(),
                            project,
                            ports,
                            at: now,
                        },
                    );
                }
                for (key, mut old) in std::mem::take(&mut previous) {
                    if !current.contains_key(&key) {
                        old.at = now;
                        stopped.retain(|p| {
                            !(p.name == old.name
                                && p.project == old.project
                                && p.ports == old.ports)
                        });
                        stopped.push(old);
                    }
                }
                stopped.retain(|old| {
                    !current.values().any(|live| {
                        old.name == live.name
                            && old.project == live.project
                            && old.ports == live.ports
                    })
                });
                previous = current;
                if clear_history.swap(false, Ordering::AcqRel) {
                    stopped.clear();
                }
                stopped.retain(|s| {
                    s.at.elapsed()
                        < Duration::from_secs(
                            forget.load(Ordering::Acquire).clamp(1, 720) as u64 * 3600,
                        )
                });
                if stopped.len() > 128 {
                    stopped.drain(0..stopped.len() - 128);
                }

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
                let high = cpu.step(&services);
                let mut issue_map = BTreeMap::new();
                let panel = visible.load(Ordering::Acquire);
                if panel && lan_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                    lan = crate::lan::local_ipv4();
                    lan_checked = Some(Instant::now());
                }
                let mut budget = 2;
                probes.retain(|_, (_, at, _)| at.elapsed() < Duration::from_secs(120));
                for service in &services {
                    let k = key(service);
                    let mut issue = portbar_core::issue::Issue {
                        detached: service.detached,
                        high_cpu: high.contains(&k),
                        not_responding: false,
                    };
                    for addr in portbar_core::issue::probe_targets(service) {
                        if panel
                            && budget > 0
                            && probes
                                .get(&addr)
                                .is_none_or(|(_, at, _)| at.elapsed() >= Duration::from_secs(60))
                        {
                            let valid = portbar_core::issue::responds(addr);
                            probes.insert(addr, (k, Instant::now(), valid));
                            budget -= 1;
                        }
                        if probes
                            .get(&addr)
                            .is_some_and(|(owner, _, ok)| *owner == k && !*ok)
                        {
                            issue.not_responding = true;
                        }
                    }
                    if issue.any() {
                        issue_map.insert(k, issue);
                    }
                }
                let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                g.stopped = Arc::new(stopped.clone());
                g.modified = Arc::new(modified);
                g.issues = Arc::new(issue_map);
                g.lan = Arc::new(lan.clone());
                if g.action_at
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(8))
                {
                    g.action = None;
                    g.action_at = None;
                }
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
        let keep = retention.load(Ordering::Acquire);
        if keep > 0 {
            let _ = crate::runs::clear_aged(keep);
        }
        let all_runs = crate::runs::list();
        {
            let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
            g.runs = Arc::new(all_runs);
        }
        unsafe {
            let _ = PostMessageW(HWND(hwnd as *mut _), WM_UPDATE, WPARAM(0), LPARAM(0));
        }
        while running.load(Ordering::Acquire)
            && !refresh_now.swap(false, Ordering::AcqRel)
            && cycle.elapsed()
                < Duration::from_secs(refresh.load(Ordering::Acquire).clamp(1, 10) as u64)
        {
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
pub fn run(qa: bool, startup: bool) -> Result<(), String> {
    run_impl(qa, startup, false)
}
fn run_impl(qa: bool, startup: bool, test: bool) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mutex = CreateMutexW(None, false, w!("Local\\Portbar.Native.SingleInstance"))
            .map_err(|e| e.to_string())?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !startup {
                if let Ok(wnd) = FindWindowW(CLASS, PCWSTR::null()) {
                    let _ = PostMessageW(wnd, WM_SHOW, WPARAM(0), LPARAM(0));
                }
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
            style: CS_DROPSHADOW,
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
            if qa {
                WS_EX_APPWINDOW | WS_EX_TOPMOST
            } else {
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST
            },
            CLASS,
            w!("Portbar"),
            WS_POPUP,
            0,
            0,
            440,
            600,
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
        let panel_visible = Arc::new(AtomicBool::new(false));
        let search = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            40,
            49,
            360,
            21,
            hwnd,
            HMENU(SEARCH_ID as *mut _),
            inst,
            None,
        )
        .map_err(|e| e.to_string())?;
        let _ = windows::Win32::UI::Controls::SetWindowTheme(search, w!(""), w!(""));
        let _ = SendMessageW(search, EM_SETLIMITTEXT, WPARAM(256), LPARAM(0));
        let cue = wide("Search port, project or command…");
        let _ = SendMessageW(
            search,
            EM_SETCUEBANNER,
            WPARAM(1),
            LPARAM(cue.as_ptr() as isize),
        );
        let font = GetStockObject(DEFAULT_GUI_FONT);
        let _ = SendMessageW(search, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        let mut prefs = crate::prefs::Prefs::load();
        if test {
            prefs.check_updates = false;
            prefs.notifications = false;
        }
        let refresh = Arc::new(AtomicU32::new(prefs.refresh_secs.clamp(1, 10)));
        let retention = Arc::new(AtomicU32::new(prefs.clear_minutes));
        let forget = Arc::new(AtomicU32::new(prefs.forget_hours));
        let update_enabled = Arc::new(AtomicBool::new(prefs.check_updates));
        let update_now = Arc::new(AtomicBool::new(false));
        let refresh_now = Arc::new(AtomicBool::new(false));
        let clear_history = Arc::new(AtomicBool::new(false));
        STATE.with(|slot| {
            *slot.borrow_mut() = Some(State {
                prefs,
                paths: Vec::new(),
                run_ids: Vec::new(),
                favorite_scripts: Vec::new(),
                qa,
                search,
                query: String::new(),

                panel_visible: panel_visible.clone(),
                notified_runs: Default::default(),
                notified_services: Default::default(),
                notifications_ready: false,
                last_alert: None,
                full_cmd: None,
                content_bottom: 0.,
                shared: shared.clone(),
                running: running.clone(),
                refresh: refresh.clone(),
                retention: retention.clone(),
                forget: forget.clone(),
                refresh_now: refresh_now.clone(),
                clear_history: clear_history.clone(),
                update_enabled: update_enabled.clone(),
                update_now: update_now.clone(),
                hotkey_registered: false,
                renderer: None,
                detail: None,
                scroll: 0.,
                limit: 0.,
                hits: Vec::new(),
                hover: None,
                drag_pin: None,
                icon: nid,
                default_icon: icon,
                owned_icon: None,
                icon_key: None,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                opened: false,
                modal: false,
            })
        });
        let hotkey = with_state(|s| s.prefs.hotkey.clone()).unwrap_or_default();
        let registered = install_hotkey(hwnd, &hotkey);
        with_state(|s| s.hotkey_registered = registered);
        let id = hwnd.0 as usize;
        let updater_shared = shared.clone();
        let updater_running = running.clone();
        let _ = thread::spawn(move || {
            update_worker(
                updater_shared,
                updater_running,
                update_enabled,
                update_now,
                id,
            )
        });
        let task = thread::spawn(move || {
            worker(
                shared,
                running,
                refresh,
                retention,
                forget,
                refresh_now,
                clear_history,
                panel_visible,
                id,
            )
        });
        // Ordinary launches stay hidden in the notification area. QA is explicit.
        if qa {
            show(hwnd);
        }
        if test {
            SetTimer(hwnd, UI_TEST_TIMER, 3000, None);
        }
        let mut m = MSG::default();
        loop {
            let got = GetMessageW(&mut m, HWND::default(), 0, 0).0;
            if got <= 0 {
                break;
            }
            if m.message == WM_KEYDOWN && (m.hwnd == hwnd || m.hwnd == search) {
                if m.wParam.0 == 27 {
                    hide(hwnd);
                    continue;
                }
                if m.wParam.0 == 70
                    && windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0
                {
                    let _ = SetFocus(search);
                    continue;
                }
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
