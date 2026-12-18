//! Toast notifications: a borderless, click-through, never-activating layered window on its own
//! thread, excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`) so toasts never end up in clips.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, ReleaseDC, SelectObject,
};
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

const WM_TOAST: u32 = WM_APP + 1;
/// Posted by a second instance: show "already running".
pub const WM_ALREADY_RUNNING: u32 = WM_APP + 2;
const CLASS: PCWSTR = w!("StreakToastWnd");
const TIMER: usize = 1;
const SHOW_FOR: Duration = Duration::from_millis(2500);
const FADE_IN: f32 = 0.16;
const FADE_OUT: f32 = 0.28;
const PAD: i32 = 14; // shadow margin around the card (logical px)
const CARD_W: i32 = 360;
const CARD_H: i32 = 72;
const PIXEL_FORMAT_PARGB: i32 = 0x000E_200B;
use std::result::Result::{Err, Ok};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Saved,
    Failed,
    Info,
}

pub struct Toast {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// Clip to open in the editor when the toast is clicked (toast is click-through if `None`).
    pub open: Option<std::path::PathBuf>,
}

/// Handle to the toast thread.
pub struct ToastHost {
    tx: Sender<(Toast, String)>,
    hwnd: &'static AtomicIsize,
}

static HWND_VALUE: AtomicIsize = AtomicIsize::new(0);

impl ToastHost {
    pub fn spawn() -> ToastHost {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("toast".into())
            .spawn(move || run(rx))
            .expect("spawn toast thread");
        ToastHost {
            tx,
            hwnd: &HWND_VALUE,
        }
    }

    /// Shows a toast on the monitor with GDI device name `monitor` (primary if unknown).
    pub fn show(&self, toast: Toast, monitor: &str) {
        let h = self.hwnd.load(Ordering::Acquire);
        if h == 0 {
            tracing::warn!("toast window not ready");
            return;
        }
        if self.tx.send((toast, monitor.to_string())).is_ok() {
            // SAFETY: posting to a window owned by the toast thread.
            let _ = unsafe {
                PostMessageW(Some(HWND(h as *mut c_void)), WM_TOAST, WPARAM(0), LPARAM(0))
            };
        }
    }
}

/// Called by a second instance: asks the running one to show a toast. True if a running instance was found.
pub fn notify_running_instance() -> bool {
    // SAFETY: FindWindowW/PostMessageW with static strings.
    unsafe {
        match FindWindowW(CLASS, PCWSTR::null()) {
            Ok(h) if !h.0.is_null() => {
                PostMessageW(Some(h), WM_ALREADY_RUNNING, WPARAM(0), LPARAM(0)).is_ok()
            }
            _ => false,
        }
    }
}

struct Active {
    started: Instant,
    dc: HDC,
    bmp: HBITMAP,
    size: SIZE,
    open: Option<std::path::PathBuf>,
    pos: POINT, // final top-left in screen px
    slide: i32,
}

struct State {
    rx: Receiver<(Toast, String)>,
    token: usize,
    active: Option<Active>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn run(rx: Receiver<(Toast, String)>) {
    // SAFETY: standard window-class registration and message loop on this thread.
    unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != Status(0) {
            tracing::error!("GdiplusStartup failed; toasts disabled");
            return;
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            CLASS,
            w!("Streak toast"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("toast window creation failed: {e}");
                return;
            }
        };
        match SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            Ok(()) => {
                let mut aff = 0u32;
                let _ = GetWindowDisplayAffinity(hwnd, &mut aff);
                if aff == WDA_EXCLUDEFROMCAPTURE.0 {
                    tracing::info!(
                        "toast window: WDA_EXCLUDEFROMCAPTURE verified (affinity {aff:#x})"
                    );
                } else {
                    tracing::error!(
                        "toast window: display affinity is {aff:#x}, toast may be captured"
                    );
                }
            }
            Err(e) => tracing::error!("SetWindowDisplayAffinity failed: {e}; toasts disabled"),
        }
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                rx,
                token,
                active: None,
            });
        });
        HWND_VALUE.store(hwnd.0 as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the toast thread.
    unsafe {
        match msg {
            WM_TOAST => {
                let next = STATE.with(|s| s.borrow().as_ref().and_then(|s| s.rx.try_iter().last()));
                if let Some((toast, mon)) = next {
                    start(hwnd, &toast, &mon);
                }
                LRESULT(0)
            }
            WM_ALREADY_RUNNING => {
                tracing::info!("second instance started; showing 'already running' toast");
                start(
                    hwnd,
                    &Toast {
                        kind: Kind::Info,
                        title: "Streak is already running".into(),
                        subtitle: "Look for the icon in the tray".into(),
                        open: None,
                    },
                    "",
                );
                LRESULT(0)
            }
            WM_TIMER => {
                tick(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let open = STATE.with(|s| {
                    s.borrow_mut()
                        .as_mut()
                        .and_then(|s| s.active.as_mut())
                        .and_then(|a| a.open.take())
                });
                if let Some(p) = open {
                    crate::open_ui_with_clip(&p);
                    // Dismiss immediately.
                    STATE.with(|s| {
                        if let Some(a) = s.borrow_mut().as_mut().and_then(|s| s.active.as_mut()) {
                            a.started = Instant::now() - SHOW_FOR;
                        }
                    });
                    tick(hwnd);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let clickable = STATE.with(|s| {
                    s.borrow()
                        .as_ref()
                        .and_then(|s| s.active.as_ref())
                        .is_some_and(|a| a.open.is_some())
                });
                if clickable {
                    SetCursor(LoadCursorW(None, IDC_HAND).ok());
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

struct MonitorGeom {
    work: RECT,
    dpi: u32,
}

fn find_monitor(name: &str) -> MonitorGeom {
    struct Ctx {
        name: String,
        found: Option<(RECT, HMONITOR)>,
        primary: Option<(RECT, HMONITOR)>,
    }
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Ctx passed below.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: mi is correctly sized.
        if unsafe { GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
            let n = &mi.szDevice;
            let len = n.iter().position(|&c| c == 0).unwrap_or(n.len());
            let dev = String::from_utf16_lossy(&n[..len]);
            let entry = (mi.monitorInfo.rcWork, h);
            if mi.monitorInfo.dwFlags & 1 != 0 {
                ctx.primary = Some(entry);
            }
            if dev.eq_ignore_ascii_case(&ctx.name) {
                ctx.found = Some(entry);
            }
        }
        BOOL::from(true)
    }
    let mut ctx = Ctx {
        name: name.to_string(),
        found: None,
        primary: None,
    };
    // SAFETY: callback only dereferences ctx during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    match ctx.found.or(ctx.primary) {
        Some((work, h)) => {
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: valid out pointers.
            unsafe {
                let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            MonitorGeom {
                work,
                dpi: dx.max(96),
            }
        }
        None => MonitorGeom {
            work: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            dpi: 96,
        },
    }
}

unsafe fn start(hwnd: HWND, toast: &Toast, monitor: &str) {
    let geom = find_monitor(monitor);
    let scale = geom.dpi as f32 / 96.0;
    // SAFETY: rendering and window calls on the toast thread.
    unsafe {
        let Some((dc, bmp, size)) = render(toast, scale) else {
            tracing::warn!("toast render failed");
            return;
        };
        let margin = (12.0 * scale) as i32;
        let pos = POINT {
            x: geom.work.right - size.cx - margin + (PAD as f32 * scale) as i32,
            y: geom.work.top + margin - (PAD as f32 * scale) as i32,
        };
        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                if let Some(old) = st.active.take() {
                    let _ = DeleteObject(HGDIOBJ(old.bmp.0));
                    let _ = DeleteDC(old.dc);
                }
                st.active = Some(Active {
                    started: Instant::now(),
                    dc,
                    bmp,
                    size,
                    open: toast.open.clone(),
                    pos,
                    slide: (28.0 * scale) as i32,
                });
            }
        });
        // Clickable toasts must receive mouse input; the rest stay click-through.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let tr = WS_EX_TRANSPARENT.0 as isize;
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            if toast.open.is_some() {
                ex & !tr
            } else {
                ex | tr
            },
        );
        tick(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER, 16, None);
    }
}

unsafe fn tick(hwnd: HWND) {
    // SAFETY: window calls on the toast thread; DCs/bitmaps are owned by the active toast.
    unsafe {
        let done = STATE.with(|s| {
            let s = s.borrow();
            let Some(a) = s.as_ref().and_then(|s| s.active.as_ref()) else {
                return true;
            };
            let t = a.started.elapsed();
            if t >= SHOW_FOR {
                return true;
            }
            let secs = t.as_secs_f32();
            let total = SHOW_FOR.as_secs_f32();
            let fin = (secs / FADE_IN).min(1.0);
            let fout = ((total - secs) / FADE_OUT).clamp(0.0, 1.0);
            let alpha = (fin.min(fout) * 255.0) as u8;
            let ease = 1.0 - (1.0 - fin).powi(3);
            let pt = POINT {
                x: a.pos.x + ((1.0 - ease) * a.slide as f32) as i32,
                y: a.pos.y,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let screen = GetDC(None);
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&pt),
                Some(&a.size),
                Some(a.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen);
            false
        });
        if done {
            let _ = KillTimer(Some(hwnd), TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut()
                    && let Some(old) = st.active.take()
                {
                    let _ = DeleteObject(HGDIOBJ(old.bmp.0));
                    let _ = DeleteDC(old.dc);
                }
            });
        }
    }
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (u32::from(a) << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Renders the toast into a premultiplied 32-bit DIB selected into a memory DC.
unsafe fn render(toast: &Toast, scale: f32) -> Option<(HDC, HBITMAP, SIZE)> {
    let s = |v: f32| v * scale;
    let w = ((CARD_W + 2 * PAD) as f32 * scale).ceil() as i32;
    let h = ((CARD_H + 2 * PAD) as f32 * scale).ceil() as i32;
    // SAFETY: GDI/GDI+ calls; every created object is released before returning.
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        SelectObject(dc, HGDIOBJ(bmp.0));

        let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
        GdipCreateBitmapFromScan0(
            w,
            h,
            w * 4,
            PIXEL_FORMAT_PARGB,
            Some(bits.cast()),
            &mut bitmap,
        );
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipGetImageGraphicsContext(bitmap.cast(), &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);

        let rounded = |x: f32, y: f32, wd: f32, ht: f32, r: f32| -> *mut GpPath {
            let mut p: *mut GpPath = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            let d = r * 2.0;
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + wd - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + wd - d, y + ht - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + ht - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
            p
        };
        let fill = |path: *mut GpPath, color: u32| {
            let mut b: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillPath(g, b.cast(), path);
            GdipDeleteBrush(b.cast());
        };

        let (cx, cy, cw, ch, r) = (
            s(PAD as f32),
            s(PAD as f32),
            s(CARD_W as f32),
            s(CARD_H as f32),
            s(20.0),
        );
        // Soft shadow: stacked translucent rounded rects.
        for i in 0..6 {
            let e = s(i as f32 * 1.6);
            let p = rounded(cx - e, cy - e + s(4.0), cw + 2.0 * e, ch + 2.0 * e, r + e);
            fill(p, argb(9, 0, 0, 0));
            GdipDeletePath(p);
        }
        // Card body.
        let card = rounded(cx, cy, cw, ch, r);
        let mut body: *mut GpLineGradient = std::ptr::null_mut();
        GdipCreateLineBrushI(
            &Point { X: 0, Y: cy as i32 },
            &Point {
                X: 0,
                Y: (cy + ch) as i32,
            },
            argb(244, 56, 60, 80),
            argb(244, 26, 28, 40),
            WrapModeTileFlipXY,
            &mut body,
        );
        GdipFillPath(g, body.cast(), card);
        GdipDeleteBrush(body.cast());
        let mut pen: *mut GpPen = std::ptr::null_mut();
        GdipCreatePen1(argb(78, 255, 255, 255), scale.max(1.0), UnitPixel, &mut pen);
        GdipDrawPath(g, pen, card);
        GdipDeletePen(pen);
        GdipDeletePath(card);

        // Icon tile.
        let (tx, ty, tw) = (cx + s(12.0), cy + s(14.0), s(44.0));
        let tile = rounded(tx, ty, tw, tw, s(13.0));
        let (c1, c2) = match toast.kind {
            Kind::Failed => (argb(255, 255, 140, 150), argb(255, 238, 138, 147)),
            _ => (argb(255, 255, 255, 255), argb(255, 213, 220, 235)),
        };
        let mut tb: *mut GpLineGradient = std::ptr::null_mut();
        GdipCreateLineBrushI(
            &Point { X: 0, Y: ty as i32 },
            &Point {
                X: 0,
                Y: (ty + tw) as i32,
            },
            c1,
            c2,
            WrapModeTileFlipXY,
            &mut tb,
        );
        GdipFillPath(g, tb.cast(), tile);
        GdipDeleteBrush(tb.cast());
        GdipDeletePath(tile);

        // Glyph in the tile (dark ink).
        let mut gp: *mut GpPen = std::ptr::null_mut();
        GdipCreatePen1(argb(255, 11, 14, 22), s(3.0), UnitPixel, &mut gp);
        GdipSetPenStartCap(gp, LineCapRound);
        GdipSetPenEndCap(gp, LineCapRound);
        GdipSetPenLineJoin(gp, LineJoinRound);
        let (mx, my) = (tx + tw / 2.0, ty + tw / 2.0);
        match toast.kind {
            Kind::Saved => {
                GdipDrawLine(g, gp, mx - s(8.0), my + s(0.5), mx - s(2.5), my + s(6.0));
                GdipDrawLine(g, gp, mx - s(2.5), my + s(6.0), mx + s(8.5), my - s(6.0));
            }
            Kind::Failed => {
                GdipDrawLine(g, gp, mx - s(6.5), my - s(6.5), mx + s(6.5), my + s(6.5));
                GdipDrawLine(g, gp, mx + s(6.5), my - s(6.5), mx - s(6.5), my + s(6.5));
            }
            Kind::Info => {
                GdipDrawLine(g, gp, mx, my - s(1.0), mx, my + s(7.0));
                GdipDrawLine(g, gp, mx, my - s(7.0), mx, my - s(6.9));
            }
        }
        GdipDeletePen(gp);

        // Text.
        let mut fam: *mut GpFontFamily = std::ptr::null_mut();
        GdipCreateFontFamilyFromName(w!("Segoe UI"), std::ptr::null_mut(), &mut fam);
        let draw = |text: &str, px: f32, style: i32, color: u32, y: f32| {
            let mut font: *mut GpFont = std::ptr::null_mut();
            GdipCreateFont(fam, s(px), style, UnitPixel, &mut font);
            let mut br: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut br);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let rect = RectF {
                X: cx + s(68.0),
                Y: y,
                Width: cw - s(68.0 + 14.0),
                Height: s(24.0),
            };
            GdipDrawString(
                g,
                PCWSTR(wide.as_ptr()),
                wide.len() as i32,
                font,
                &rect,
                std::ptr::null_mut(),
                br.cast(),
            );
            GdipDeleteBrush(br.cast());
            GdipDeleteFont(font);
        };
        draw(
            &toast.title,
            14.5,
            1,
            argb(255, 245, 246, 252),
            cy + s(15.0),
        );
        draw(
            &toast.subtitle,
            12.0,
            0,
            argb(255, 168, 171, 192),
            cy + s(37.0),
        );
        GdipDeleteFontFamily(fam);

        GdipDeleteGraphics(g);
        GdipDisposeImage(bitmap.cast());
        Some((dc, bmp, SIZE { cx: w, cy: h }))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: token came from GdiplusStartup.
        unsafe { GdiplusShutdown(self.token) };
    }
}
