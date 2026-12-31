//! Catalog only application identities and physical bounds. Never read window titles.
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::{mem::size_of, path::Path};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::Threading::*,
        UI::WindowsAndMessaging::*,
    },
};

pub type Bounds = [i32; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub id: u32,
    pub pid: u32,
}

#[derive(Clone, Copy)]
pub enum Source {
    Window(Window),
    Display(u32),
}

pub fn hwnd(id: u32) -> HWND {
    HWND(id as usize as _)
}

pub fn monitor(id: u32) -> HMONITOR {
    HMONITOR(id as usize as _)
}

fn bounds(r: RECT) -> Bounds {
    [r.left, r.top, r.right - r.left, r.bottom - r.top]
}

pub fn intersects([l, t, w, h]: Bounds, [x, y, a, b]: Bounds) -> bool {
    l < x + a && x < l + w && t < y + b && y < t + h
}

pub fn class(h: HWND) -> String {
    let mut name = [0; 256];
    let n = unsafe { GetClassNameW(h, &mut name) };
    String::from_utf16_lossy(&name[..n as usize])
}

impl Window {
    pub fn from_id(id: u32) -> Result<Self> {
        ensure!(id != 0 && id != 0xffff && id != u32::MAX, "invalid_window");
        let mut pid = 0;
        let h = hwnd(id);
        unsafe {
            ensure!(
                GetWindowThreadProcessId(h, Some(&mut pid)) != 0
                    && GetAncestor(h, GA_ROOT) == h
                    && IsWindowVisible(h).as_bool(),
                "window_unavailable"
            );
            ensure!(
                !matches!(
                    class(h).as_str(),
                    "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                ),
                "window_unavailable"
            );
        }
        Ok(Self { id, pid })
    }
    pub fn check(self) -> Result<()> {
        ensure!(Self::from_id(self.id)? == self, "window_changed");
        Ok(())
    }
    pub fn bounds(self) -> Result<Bounds> {
        self.check()?;
        let mut r = RECT::default();
        let h = hwnd(self.id);
        unsafe {
            if DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut r as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
            .is_err()
            {
                GetWindowRect(h, &mut r)?;
            }
        }
        ensure!(r.right > r.left && r.bottom > r.top, "window_unavailable");
        Ok(bounds(r))
    }
    pub fn minimized(self) -> bool {
        unsafe { IsIconic(hwnd(self.id)).as_bool() }
    }
    pub fn exact_foreground(self) -> bool {
        unsafe { GetForegroundWindow() == hwnd(self.id) }
    }
    // A hidden pointer near the middle is evidence, not a claim about
    // capture, sensitivity or the application's interpretation of input.
    pub fn hidden_center_cursor(self) -> bool {
        if !self.exact_foreground() { return false; }
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if unsafe { GetCursorInfo(&mut info) }.is_err() || info.flags.0 != 0 { return false; }
        let Ok([x,y,w,h]) = self.bounds() else { return false; };
        let p = info.ptScreenPos;
        (p.x - x - w/2).abs() <= 2 && (p.y - y - h/2).abs() <= 2
    }
    pub fn foreground(self) -> bool {
        unsafe {
            let active = GetForegroundWindow();
            let target = hwnd(self.id);
            active == target
                || (!active.is_invalid()
                    && GetAncestor(active, GA_ROOTOWNER) == GetAncestor(target, GA_ROOTOWNER))
        }
    }
    pub fn on_screen(self) -> bool {
        let mut cloaked = 0u32;
        unsafe {
            let _ = DwmGetWindowAttribute(
                hwnd(self.id),
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                4,
            );
        }
        !self.minimized() && cloaked == 0
    }
    fn app(self) -> Option<String> {
        unsafe {
            let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, self.pid).ok()?;
            let mut name = [0u16; 1024];
            let mut size = name.len() as u32;
            let result = QueryFullProcessImageNameW(
                proc,
                PROCESS_NAME_WIN32,
                PWSTR(name.as_mut_ptr()),
                &mut size,
            );
            let _ = CloseHandle(proc);
            result.ok()?;
            let path = String::from_utf16_lossy(&name[..size as usize]);
            Some(Path::new(&path).file_stem()?.to_string_lossy().into_owned())
        }
    }
}

fn display_info(id: u32) -> Result<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    ensure!(
        unsafe { GetMonitorInfoW(monitor(id), &mut info).as_bool() },
        "display_unavailable"
    );
    Ok(info)
}

impl Source {
    pub fn parse(spec: &str) -> Result<Self> {
        match spec.split(':').collect::<Vec<_>>().as_slice() {
            ["window" | "background-window", id, pid] => {
                let win = Window {
                    id: id.parse()?,
                    pid: pid.parse()?,
                };
                win.check()?;
                ensure!(!win.minimized(), "suspended");
                // Only the explicit temporary browser launch uses this source.
                // Ordinary connects must leave the user's stacking order alone.
                if spec.starts_with("background-window:") {
                    unsafe {
                        SetWindowPos(
                            hwnd(win.id),
                            HWND_BOTTOM,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        )?;
                    }
                }
                Ok(Self::Window(win))
            }
            ["display", id] => {
                let id = id.parse()?;
                display_info(id)?;
                Ok(Self::Display(id))
            }
            _ => bail!("invalid_source"),
        }
    }
    pub fn bounds(self) -> Result<Bounds> {
        match self {
            Self::Window(w) => w.bounds(),
            Self::Display(id) => Ok(bounds(display_info(id)?.rcMonitor)),
        }
    }
    pub fn window(self) -> Option<Window> {
        if let Self::Window(w) = self {
            Some(w)
        } else {
            None
        }
    }
}

unsafe extern "system" fn collect_window(h: HWND, data: LPARAM) -> BOOL {
    let windows = &mut *(data.0 as *mut Vec<u32>);
    if IsWindowVisible(h).as_bool()
        && (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0)
    {
        windows.push(h.0 as u32);
    }
    TRUE
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    (*(data.0 as *mut Vec<u32>)).push(m.0 as u32);
    TRUE
}

pub fn catalog(only: Option<u32>, display: Option<u32>) -> Result<Value> {
    let mut monitors = Vec::<u32>::new();
    let mut ids = Vec::<u32>::new();
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM((&mut monitors as *mut Vec<u32>) as isize),
        )
        .ok()?;
        if let Some(id) = only {
            ids.push(id)
        } else {
            EnumWindows(
                Some(collect_window),
                LPARAM((&mut ids as *mut Vec<u32>) as isize),
            )?;
        }
    }
    let area = display.map(|id| Source::Display(id).bounds()).transpose()?;
    let mut displays = Vec::new();
    let mut screens = Vec::new();
    for id in monitors {
        let info = display_info(id)?;
        let b = bounds(info.rcMonitor);
        displays.push(json!({"display":id,"main":info.dwFlags&1!=0,"bounds":b}));
        screens.push((id, b));
    }
    let windows:Vec<_>=ids.into_iter().filter_map(|id|{
        let win=Window::from_id(id).ok()?;
        let b=win.bounds().ok()?;
        if only.is_none() && (b[2]<16 || b[3]<16) {return None;}
        let on=win.on_screen();
        let hits:Vec<_>=screens.iter().filter(|(_,r)|on&&intersects(*r,b)).map(|(id,_)|*id).collect();
        let app=win.app().unwrap_or_else(||class(hwnd(id)));
        let mut row=json!({"window":id,"pid":win.pid,"app":app,"appName":format!("{app}.exe"),"bounds":b,
            "onScreen":on,"minimized":win.minimized(),"displays":hits});
        if let Some(d)=area {row["onDisplay"]=json!(on && intersects(d,b));}
        Some(row)
    }).collect();
    Ok(json!({"displays":displays,"windows":windows,"display":area}))
}
