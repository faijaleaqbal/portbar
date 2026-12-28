//! Small native Win32 modal forms, no GUI runtime. All fields bounded.
use std::{cell::RefCell, os::windows::ffi::OsStrExt};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETLIMITTEXT,
            Input::KeyboardAndMouse::{EnableWindow, SetFocus},
            WindowsAndMessaging::*,
        },
    },
};
const CLASS: PCWSTR = w!("Portbar.Native.Form");
fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}
struct State {
    result: Option<Vec<String>>,
    edits: Vec<(HWND, bool)>,
    pages: Vec<Vec<HWND>>,
    tabs: Vec<HWND>,
    closed: bool,
}
thread_local! {static FORM:RefCell<Option<State>>=const{RefCell::new(None)};}
unsafe extern "system" fn wnd(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = w.0 & 0xffff;
            if id == 1 || id == 2 {
                FORM.with(|f| {
                    if let Some(s) = f.borrow_mut().as_mut() {
                        if id == 1 {
                            s.result = Some(
                                s.edits
                                    .iter()
                                    .map(|&(h, checkbox)| {
                                        if checkbox {
                                            return if SendMessageW(
                                                h,
                                                BM_GETCHECK,
                                                WPARAM(0),
                                                LPARAM(0),
                                            )
                                            .0 == 1
                                            {
                                                "yes".into()
                                            } else {
                                                "no".into()
                                            };
                                        }
                                        let mut b = vec![0u16; 16385];
                                        let n = GetWindowTextW(h, &mut b);
                                        String::from_utf16_lossy(&b[..n.max(0) as usize])
                                    })
                                    .collect(),
                            );
                        }
                        s.closed = true;
                    }
                });
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            } else if (11..=20).contains(&id) {
                FORM.with(|f| {
                    if let Some(s) = f.borrow().as_ref() {
                        let page = id - 11;
                        for (i, controls) in s.pages.iter().enumerate() {
                            for &c in controls {
                                let _ = ShowWindow(c, if i == page { SW_SHOW } else { SW_HIDE });
                            }
                        }
                        for (i, &tab) in s.tabs.iter().enumerate() {
                            let _ = SendMessageW(
                                tab,
                                BM_SETCHECK,
                                WPARAM(usize::from(i == page)),
                                LPARAM(0),
                            );
                        }
                    }
                });
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, w, l)
            }
        }
        WM_CLOSE => {
            FORM.with(|f| {
                if let Some(s) = f.borrow_mut().as_mut() {
                    s.closed = true;
                }
            });
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
pub unsafe fn prompt(owner: HWND, title: &str, fields: &[(&str, &str)]) -> Option<Vec<String>> {
    prompt_tabbed(owner, title, &[("", fields)])
}
pub unsafe fn prompt_tabbed(
    owner: HWND,
    title: &str,
    groups: &[(&str, &[(&str, &str)])],
) -> Option<Vec<String>> {
    if groups.is_empty()
        || groups.len() > 10
        || groups.iter().any(|(_, g)| g.is_empty() || g.len() > 10)
    {
        return None;
    }
    let max_fields = groups.iter().map(|(_, g)| g.len()).max()?;
    let tab_height = if groups.len() > 1 { 39 } else { 0 };
    let inst = HINSTANCE(GetModuleHandleW(PCWSTR::null()).ok()?.0);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        hInstance: inst,
        lpfnWndProc: Some(wnd),
        lpszClassName: CLASS,
        hbrBackground: HBRUSH((COLOR_WINDOW.0 as usize + 1) as *mut _),
        hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).ok()?,
        ..Default::default()
    };
    RegisterClassExW(&wc);
    let mut rc = windows::Win32::Foundation::RECT::default();
    let _ = GetWindowRect(owner, &mut rc);
    let width = 540;
    let height = (max_fields as i32 * 52 + 100 + tab_height).min(770);
    let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut mi).as_bool() {
        rc = mi.rcWork;
    }
    let title = wide(title);
    let hwnd = CreateWindowExW(
        WS_EX_DLGMODALFRAME,
        CLASS,
        PCWSTR(title.as_ptr()),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        ((rc.left + rc.right - width) / 2).max(rc.left),
        ((rc.top + rc.bottom - height) / 2).max(rc.top),
        width,
        height,
        owner,
        None,
        inst,
        None,
    )
    .ok()?;
    let mk = |class: PCWSTR,
              text: &str,
              style: WINDOW_STYLE,
              ex: WINDOW_EX_STYLE,
              x: i32,
              y: i32,
              w: i32,
              h: i32,
              id: usize| {
        let t = wide(text);
        CreateWindowExW(
            ex,
            class,
            PCWSTR(t.as_ptr()),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            w,
            h,
            hwnd,
            HMENU(id as *mut _),
            inst,
            None,
        )
        .ok()
    };
    let mut edits = vec![];
    let mut pages = vec![];
    let mut tabs = vec![];
    if groups.len() > 1 {
        for (index, (name, _)) in groups.iter().enumerate() {
            let h = mk(
                w!("BUTTON"),
                name,
                WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32 | BS_PUSHLIKE as u32),
                WINDOW_EX_STYLE(0),
                15 + index as i32 * 162,
                10,
                156,
                29,
                11 + index,
            )?;
            let _ = SendMessageW(h, BM_SETCHECK, WPARAM(usize::from(index == 0)), LPARAM(0));
            tabs.push(h);
        }
    }
    for (page, (_, fields)) in groups.iter().enumerate() {
        let mut controls = vec![];
        for (i, (label, value)) in fields.iter().enumerate() {
            let y = 12 + tab_height + i as i32 * 52;
            let checkbox = label.contains("(yes/no)");
            let id = 101 + edits.len();
            if checkbox {
                let h = mk(
                    w!("BUTTON"),
                    label.trim_end_matches(" (yes/no)"),
                    WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    WINDOW_EX_STYLE(0),
                    15,
                    y + 10,
                    493,
                    30,
                    id,
                )?;
                let _ = SendMessageW(
                    h,
                    BM_SETCHECK,
                    WPARAM(usize::from(value.eq_ignore_ascii_case("yes"))),
                    LPARAM(0),
                );
                controls.push(h);
                edits.push((h, true));
            } else {
                let label = mk(
                    w!("STATIC"),
                    label,
                    WINDOW_STYLE(0),
                    WINDOW_EX_STYLE(0),
                    15,
                    y,
                    493,
                    20,
                    0,
                )?;
                let h = mk(
                    w!("EDIT"),
                    value,
                    WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    WS_EX_CLIENTEDGE,
                    15,
                    y + 22,
                    493,
                    28,
                    id,
                )?;
                let _ = SendMessageW(h, EM_SETLIMITTEXT, WPARAM(16384), LPARAM(0));
                controls.push(label);
                controls.push(h);
                edits.push((h, false));
            }
        }
        if page != 0 {
            for &h in &controls {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
        pages.push(controls);
    }
    let y = max_fields as i32 * 52 + 16 + tab_height;
    mk(
        w!("BUTTON"),
        "OK",
        WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
        WINDOW_EX_STYLE(0),
        325,
        y,
        85,
        28,
        1,
    );
    mk(
        w!("BUTTON"),
        "Cancel",
        WS_TABSTOP,
        WINDOW_EX_STYLE(0),
        423,
        y,
        85,
        28,
        2,
    );
    FORM.with(|f| {
        *f.borrow_mut() = Some(State {
            result: None,
            edits,
            pages,
            tabs,
            closed: false,
        })
    });
    let _ = EnableWindow(owner, false);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    FORM.with(|f| {
        if let Some(s) = f.borrow().as_ref() {
            let _ = SetFocus(s.edits[0].0);
        }
    });
    let mut m = MSG::default();
    while FORM.with(|f| f.borrow().as_ref().is_some_and(|s| !s.closed)) {
        let code = GetMessageW(&mut m, HWND::default(), 0, 0).0;
        if code <= 0 {
            if code == 0 {
                PostQuitMessage(m.wParam.0 as i32);
            }
            break;
        }
        if !IsDialogMessageW(hwnd, &mut m).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    let _ = EnableWindow(owner, true);
    let _ = SetForegroundWindow(owner);
    FORM.with(|f| f.borrow_mut().take().and_then(|s| s.result))
}
