//! A per-pixel-alpha Win32 widget. No webview, timers or polling on the UI thread.
use crate::{config::WinRect, sensors, tray, AppState};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::{AtomicPtr, Ordering},
};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_POP, TTM_SETMAXTIPWIDTH,
    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
};

const REDRAW: u32 = WM_APP + 7;
const VISIBILITY: u32 = WM_APP + 8;
static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
#[derive(Clone, Copy)]
struct Drag {
    start: POINT,
    origin: POINT,
    moved: bool,
}
#[derive(Default, PartialEq)]
struct Values {
    cpu: u8,
    ram: u8,
    used: u16,
    mhz: u32,
    uptime: u64,
    rx: u64,
    tx: u64,
    source: String,
    hw: sensors::Overview,
    size: i32,
}
thread_local! {
    static SURFACE: RefCell<Option<Surface>> = const {RefCell::new(None)};
    static OWNER: OnceCell<AppHandle> = const { OnceCell::new() };
    static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
    static LAST: RefCell<Option<Values>> = const { RefCell::new(None) };
    static TIP: Cell<HWND> = const { Cell::new(null_mut()) };
    static HELP: RefCell<Vec<u16>> = const {RefCell::new(Vec::new())};
}

fn post(kind: u32, param: usize) {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, kind, param, 0);
        }
    }
}
pub fn refresh() {
    post(REDRAW, 0);
}
pub fn show(on: bool) {
    post(VISIBILITY, on as usize);
}
pub fn position() -> Option<WinRect> {
    let hwnd = WINDOW.load(Ordering::Acquire);
    let mut r = RECT::default();
    if hwnd.is_null() || unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
        return None;
    }
    Some(WinRect {
        x: r.left,
        y: r.top,
        w: (r.right - r.left) as u32,
        h: (r.bottom - r.top) as u32,
    })
}

pub fn start(app: AppHandle, pos: Option<WinRect>) -> std::io::Result<()> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("catmon-ball".into())
        .spawn(move || unsafe {
            OWNER.with(|a| {
                let _ = a.set(app);
            });
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(null()),
                hCursor: LoadCursorW(null_mut(), IDC_HAND),
                lpszClassName: w!("CatMonNativeBall"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                let _ = tx.send(Err(std::io::Error::last_os_error()));
                return;
            }
            let (x, y) = pos.map(|r| (r.x, r.y)).unwrap_or((
                GetSystemMetrics(SM_CXSCREEN) - 230,
                GetSystemMetrics(SM_CYSCREEN) - 300,
            ));
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!("CatMon · 性能胶囊"),
                WS_POPUP,
                x,
                y,
                W,
                H,
                null_mut(),
                null_mut(),
                class.hInstance,
                null(),
            );
            if hwnd.is_null() {
                let _ = tx.send(Err(std::io::Error::last_os_error()));
                return;
            }
            WINDOW.store(hwnd, Ordering::Release);
            let tip = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                hwnd,
                null_mut(),
                class.hInstance,
                null(),
            );
            if !tip.is_null() {
                TIP.set(tip);
                SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, 620);
                tooltip(hwnd, "点击查看传感器 · 拖动调整位置 · 右键隐藏", true);
            }
            move_to(hwnd, x, y);
            let _ = tx.send(Ok(()));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            WINDOW.store(null_mut(), Ordering::Release);
        })?;
    rx.recv()
        .map_err(|_| std::io::Error::other("Native widget unavailable"))?
}

unsafe fn tooltip(hwnd: HWND, caption: &str, add: bool) {
    let tip = TIP.get();
    if tip.is_null() {
        return;
    }
    let mut text: Vec<u16> = caption.encode_utf16().chain(Some(0)).collect();
    let data = TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd,
        uId: hwnd as usize,
        lpszText: text.as_mut_ptr(),
        ..Default::default()
    };
    SendMessageW(
        tip,
        if add {
            TTM_ADDTOOLW
        } else {
            TTM_UPDATETIPTEXTW
        },
        0,
        &data as *const _ as isize,
    );
    HELP.with(|v| *v.borrow_mut() = text);
}

unsafe fn side(hwnd: HWND) -> i32 {
    ((W as u32 * GetDpiForWindow(hwnd).clamp(96, 480) + 48) / 96) as i32
}
fn height(width: i32) -> i32 {
    (width * H + W / 2) / W
}
unsafe fn move_to(hwnd: HWND, x: i32, y: i32) {
    let n = side(hwnd);
    let h = height(n);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = MonitorFromPoint(
        POINT {
            x: x + n / 2,
            y: y + h / 2,
        },
        MONITOR_DEFAULTTONEAREST,
    );
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return;
    }
    let r = info.rcWork;
    let edge = (n / 14).min(((r.right - r.left - n).min(r.bottom - r.top - h) / 2).max(0));
    let left = x.clamp(r.left + edge, (r.right - n - edge).max(r.left));
    let top = y.clamp(r.top + edge, (r.bottom - h - edge).max(r.top));
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        left,
        top,
        n,
        h,
        SWP_NOACTIVATE | SWP_NOOWNERZORDER,
    );
}
fn on_ui(action: fn(&AppHandle)) {
    OWNER.with(|owner| {
        if let Some(a) = owner.get() {
            let h = a.clone();
            let _ = a.run_on_main_thread(move || action(&h));
        }
    });
}

// Mouse input can arrive in a batch over Remote Desktop. A live cursor query
// may already point to the end of a short drag when the press is dispatched.
fn input_position() -> POINT {
    let pt = unsafe { GetMessagePos() };
    POINT {
        x: pt as u16 as i16 as i32,
        y: (pt >> 16) as u16 as i16 as i32,
    }
}
fn drag_position(d: &mut Drag, cur: POINT, limit: i32) -> Option<POINT> {
    let (dx, dy) = (cur.x - d.start.x, cur.y - d.start.y);
    if !d.moved && dx.abs().max(dy.abs()) <= limit {
        return None;
    }
    d.moved = true;
    Some(POINT {
        x: d.origin.x + dx,
        y: d.origin.y + dy,
    })
}
unsafe fn update_drag(hwnd: HWND) {
    if let Some(mut d) = DRAG.get() {
        if let Some(p) = drag_position(&mut d, input_position(), side(hwnd) / 22) {
            DRAG.set(Some(d));
            move_to(hwnd, p.x, p.y);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        VISIBILITY => {
            if wp != 0 {
                if let Some(p) = position() {
                    move_to(hwnd, p.x, p.y);
                }
                LAST.with(|last| last.take());
                paint(hwnd);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                ShowWindow(hwnd, SW_HIDE);
            }
        }
        REDRAW => {
            if IsWindowVisible(hwnd) != 0 {
                paint(hwnd);
            }
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if let Some(p) = position() {
                move_to(hwnd, p.x, p.y);
            }
            LAST.with(|last| last.take());
            refresh();
        }
        WM_LBUTTONDOWN => {
            let cur = input_position();
            if !TIP.get().is_null() {
                SendMessageW(TIP.get(), TTM_POP, 0, 0);
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) != 0 {
                SetCapture(hwnd);
                DRAG.set(Some(Drag {
                    start: cur,
                    origin: POINT {
                        x: rect.left,
                        y: rect.top,
                    },
                    moved: false,
                }));
            }
        }
        WM_MOUSEMOVE => update_drag(hwnd),
        WM_LBUTTONUP => {
            // The final move may be coalesced into the release.
            update_drag(hwnd);
            let drag = DRAG.take();
            ReleaseCapture();
            if let Some(d) = drag {
                if d.moved {
                    on_ui(tray::save_ball_rect)
                } else {
                    on_ui(tray::toggle_window)
                }
            }
        }
        WM_CAPTURECHANGED => DRAG.set(None),
        WM_RBUTTONUP | WM_CLOSE => on_ui(|a| tray::set_float_ball(a, false)),
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

// The shell, fades and dividers are cached per DPI. Only text, compact
// usage bars and the two temperature traces change from one tick to the next.
const W: i32 = 116;
const H: i32 = 340;
const CYAN: u32 = 0x62e3ff;
const LILAC: u32 = 0xc3a6ff;
const MINT: u32 = 0x71e5bf;
const AMBER: u32 = 0xffc08f;
const WHITE: u32 = 0xf3f8ff;
const MUTED: u32 = 0xa4b6cd;
const PALE: u32 = 0xd6e2f0;

// Own all native resources on the window thread. Rebuild after a DPI
// transition only. A retained DIB avoids touching fresh pages each tick.
struct Surface {
    size: i32,
    dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u32,
    fonts: [HFONT; 5],
    base: Vec<u32>,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.prev);
            DeleteObject(self.bitmap);
            for f in self.fonts {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            DeleteDC(self.dc);
        }
    }
}
impl Surface {
    unsafe fn new(size: i32) -> Option<Self> {
        let height = height(size);
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        };
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            DeleteDC(dc);
            return None;
        }
        let prev = SelectObject(dc, bitmap);
        if prev.is_null() {
            DeleteObject(bitmap);
            DeleteDC(dc);
            return None;
        }
        let mut fonts = [null_mut(); 5];
        for (i, (em, weight)) in [(11, 700), (13, 600), (21, 700), (12, 600), (10, 600)]
            .into_iter()
            .enumerate()
        {
            fonts[i] = CreateFontW(
                -((em * size + W / 2) / W),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
        }
        let mut base = vec![0; (size * height) as usize];
        Canvas::new(&mut base, size).shell();
        Some(Self {
            size,
            dc,
            bitmap,
            prev,
            bits: bits.cast(),
            fonts,
            base,
        })
    }
    unsafe fn present(&mut self, hwnd: HWND, values: &Values) -> bool {
        let size = self.size;
        let len = self.base.len();
        let pixels = std::slice::from_raw_parts_mut(self.bits, len);
        pixels.copy_from_slice(&self.base);
        Canvas::new(pixels, size).live(values);
        labels(self.dc, values, &self.fonts);
        // GDI clears alpha on text. Flush before CPU access, then restore
        // just the opaque central text region. Never touch the curved ends.
        GdiFlush();
        let scale = |n: i32| ((n * size + W / 2) / W) as usize;
        let (left, right) = (scale(15), scale(101));
        let data = std::slice::from_raw_parts_mut(self.bits, len);
        for y in scale(28)..scale(305) {
            let off = y * size as usize;
            for px in &mut data[off + left..off + right] {
                *px |= 0xff000000;
            }
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            null_mut(),
            null(),
            &SIZE {
                cx: size,
                cy: height(size),
            },
            self.dc,
            &POINT { x: 0, y: 0 },
            0,
            &blend,
            ULW_ALPHA,
        ) != 0
    }
}

unsafe fn paint(hwnd: HWND) {
    let size = side(hwnd);
    let Some(values) = OWNER.with(|owner| {
        let a = owner.get()?;
        let st = a.state::<AppState>();
        let mut v = Values {
            size,
            hw: sensors::overview(a),
            ..Default::default()
        };
        let guard = st.latest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = guard.as_ref() {
            v.cpu = s.cpu.round().clamp(0., 100.) as u8;
            v.ram = (s.mem_used as f64 * 100. / s.mem_total.max(1) as f64)
                .round()
                .clamp(0., 100.) as u8;
            v.used = (s.mem_used as f64 / 1073741824. * 10.).round() as u16;
            v.mhz = s.core_mhz.iter().copied().max().unwrap_or_default();
            v.uptime = s.uptime / 60;
            v.rx = s.rx.round() as u64;
            v.tx = s.tx.round() as u64;
            v.source = s.net_source.clone();
        }
        Some(v)
    }) else {
        return;
    };
    if LAST.with(|last| last.borrow().as_ref() == Some(&values)) {
        return;
    }
    let ok = SURFACE.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        if slot.as_ref().is_none_or(|s| s.size != size) {
            *slot = Surface::new(size);
        }
        slot.as_mut().is_some_and(|s| s.present(hwnd, &values))
    });
    if ok {
        let hw = values.hw;
        let mut tt = format!(
            "CPU  {}% · {}    GPU  {} · {}\r\n内存 {:.1} GiB · {}%\r\n网络  {}\r\n",
            values.cpu,
            temp(hw.cpu),
            percent(hw.gpu_load),
            temp(hw.gpu),
            values.used as f64 / 10.,
            values.ram,
            values.source
        );
        if hw.disks[0].is_some() {
            tt.push_str(&format!(
                "磁盘温度  {} / {}\r\n",
                temp(hw.disks[0]),
                temp(hw.disks[1])
            ));
        }
        if hw.fans[0].is_some() {
            tt.push_str(&format!(
                "风扇转速  {} / {} RPM\r\n",
                reading(hw.fans[0]),
                reading(hw.fans[1])
            ));
        }
        tt.push_str("点击查看详情 · 拖动调整位置 · 右键隐藏");
        LAST.with(|last| last.replace(Some(values)));
        if HELP.with(|p| {
            !p.borrow()
                .iter()
                .copied()
                .eq(tt.encode_utf16().chain(Some(0)))
        }) {
            tooltip(hwnd, &tt, false);
        }
    }
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let k = (t.clamp(0., 1.) * 256.) as u32;
    let f =
        |shift: u32| ((((a >> shift) & 255) * (256 - k) + ((b >> shift) & 255) * k) >> 8) << shift;
    f(16) | f(8) | f(0)
}
struct Canvas<'a> {
    px: &'a mut [u32],
    width: usize,
    z: f32,
}
impl<'a> Canvas<'a> {
    fn new(px: &'a mut [u32], w: i32) -> Self {
        Self {
            px,
            width: w as usize,
            z: w as f32 / W as f32,
        }
    }
    fn shell(&mut self) {
        let z = self.z;
        for (row, pixels) in self.px.chunks_mut(self.width).enumerate() {
            let y = (row as f32 + 0.5) / z;
            let dy = y - y.clamp(58., H as f32 - 58.);
            for (i, dst) in pixels.iter_mut().enumerate() {
                let x = (i as f32 + 0.5) / z;
                let dx = x - 58.;
                let dist = 54. - (dx * dx + dy * dy).sqrt();
                let a = (0.5 + dist * z).clamp(0., 1.);
                let shadow = (1. + dist / 4.).clamp(0., 1.);
                if a == 0. {
                    *dst = ((shadow * shadow * 96.) as u32) << 24;
                    continue;
                }
                let mut c = mix(0x172338, 0x0c1421, (y + x * 0.3) / 245.);
                let glow = |cx: f32, cy: f32, r: f32| {
                    (1. - ((x - cx).powi(2) + (y - cy).powi(2)) / (r * r))
                        .max(0.)
                        .powi(2)
                };
                c = mix(c, 0x145068, 0.48 * glow(16., 15., 106.));
                c = mix(c, 0x382b61, 0.36 * glow(108., 121., 91.));
                c = mix(c, 0x12453b, 0.32 * glow(12., 313., 103.));
                let edge = mix(0x4e819b, 0x465271, (y / 125.).min(1.));
                c = mix(c, edge, (0.5 + (0.96 - dist) * z).clamp(0., 1.));
                *dst = (((a * 255. + (1. - a) * 80.) as u32) << 24) | mix(0, c, a);
            }
        }
        self.line(33., 19., 43., 19., 1., 0x536579);
        self.line(73., 19., 83., 19., 1., 0x536579);
        for (i, h) in [2., 5., 8., 4., 2.].into_iter().enumerate() {
            let x = 48. + i as f32 * 5.;
            self.line(x, 19. - h * 0.55, x, 19. + h * 0.55, 2.4, CYAN);
        }
        for y in [196., 256.] {
            self.line(18., y, 98., y, 0.8, 0x304054);
        }
        for (y, col) in [(210., AMBER), (228., AMBER)] {
            // Storage icons
            self.line(19., y - 3., 28., y - 3., 1.2, col);
            self.line(19., y + 3., 28., y + 3., 1.2, col);
            self.line(19., y - 3., 19., y + 3., 1.2, col);
            self.line(28., y - 3., 28., y + 3., 1.2, col);
            self.line(22., y, 22., y, 1.7, col);
        }
        for (y, dir, col) in [(273., 1., MINT), (295., -1., LILAC)] {
            self.line(25., y - 5., 25., y + 5., 1.6, col);
            self.line(21., y + dir, 25., y + 5. * dir, 1.6, col);
            self.line(29., y + dir, 25., y + 5. * dir, 1.6, col);
        }
        for x in [51., 58., 65.] {
            self.line(x, 320., x, 320., 2.7, 0x8598b2);
        }
    }
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, size: f32, color: u32) {
        let z = self.z;
        let (x0, y0, x1, y1) = (x0 * z, y0 * z, x1 * z, y1 * z);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = (dx * dx + dy * dy).max(0.0001);
        let r = size * z * 0.5 + 0.5;
        let (left, right) = (
            (x0.min(x1) - r) as usize,
            ((x0.max(x1) + r).ceil() as usize).min(self.width),
        );
        let (top, bottom) = (
            (y0.min(y1) - r) as usize,
            ((y0.max(y1) + r).ceil() as usize).min(self.px.len() / self.width),
        );
        for y in top..bottom {
            let py = y as f32 + 0.5 - y0;
            for x in left..right {
                let px = x as f32 + 0.5 - x0;
                let t = ((px * dx + py * dy) / len).clamp(0., 1.);
                let cover = r - ((px - dx * t).powi(2) + (py - dy * t).powi(2)).sqrt();
                if cover > 0. {
                    let p = &mut self.px[y * self.width + x];
                    *p = 0xff000000 | mix(*p, color, cover)
                }
            }
        }
    }
    fn trace(&mut self, pts: &[u16; 24], cy: f32, ink: u32) {
        let Some(low) = pts.iter().copied().filter(|&v| v > 0).min() else {
            return;
        };
        let high = pts.iter().copied().max().unwrap_or(low);
        let mid = (low as f32 + high as f32) * 0.5;
        let span = ((high - low) as f32 + 12.).max(40.);
        let mut prev = None;
        for (i, &v) in pts.iter().enumerate() {
            if v == 0 {
                prev = None;
                continue;
            }
            let x = 64. + 33. * i as f32 / 23.;
            let y = cy - (v as f32 - mid) * 18. / span;
            if let Some((px, py)) = prev {
                self.line(px, py, x, y, 1.35, ink);
            }
            prev = Some((x, y));
        }
        if let Some((x, y)) = prev {
            self.line(x, y, x, y, 3.3, ink);
        }
    }
    fn live(&mut self, v: &Values) {
        let hw = v.hw;
        for (y, amount, ink) in [
            (75., v.cpu, CYAN),
            (132., hw.gpu_load.unwrap_or(0), LILAC),
            (184., v.ram, MINT),
        ] {
            self.line(19., y, 97., y, 3., 0x334153);
            if amount > 0 {
                self.line(19., y, 19. + 78. * amount as f32 / 100., y, 3., ink);
            }
        }
        if hw.fans[0].is_some() {
            self.line(23., 244., 23., 244., 2.2, 0x9cb3df);
            for (a, b) in [(1., 0.), (-1., 0.), (0., 1.), (0., -1.)] {
                self.line(
                    23. + a * 2.4,
                    244. + b * 2.4,
                    23. + 4. * a - 1.8 * b,
                    244. + 4. * b + 1.8 * a,
                    2.6,
                    0x9cb3df,
                );
            }
        }
        self.trace(&hw.cpu_points, 57., CYAN);
        self.trace(&hw.gpu_points, 114., LILAC);
    }
}
fn temp(v: Option<i32>) -> String {
    v.map_or_else(|| "—".into(), |v| format!("{v}°C"))
}
fn reading(v: Option<i32>) -> String {
    v.map_or_else(|| "—".into(), |v| v.to_string())
}
fn percent(v: Option<u8>) -> String {
    v.map_or_else(|| "—".into(), |v| format!("{v}%"))
}
fn rate(bytes: u64) -> String {
    let mut f = bytes as f64;
    let mut u = 0;
    while f >= 1024. && u < 3 {
        f /= 1024.;
        u += 1
    }
    let unit = ["B/s", "KiB/s", "MiB/s", "GiB/s"][u];
    if f >= 100. || u == 0 {
        format!("{f:.0} {unit}")
    } else {
        format!("{f:.1} {unit}")
    }
}
unsafe fn labels(dc: HDC, v: &Values, fonts: &[HFONT; 5]) {
    let scale = |n: i32| (n * v.size + W / 2) / W;
    SetBkMode(dc, TRANSPARENT as i32);
    let text = |s: &str, left: i32, right: i32, cy: i32, f: usize, ink: u32, align: u32| {
        if fonts[f].is_null() {
            return;
        }
        let prev = SelectObject(dc, fonts[f]);
        let mut bytes = [0u16; 32];
        let mut count = 0;
        for code in s.encode_utf16().take(bytes.len()) {
            bytes[count] = code;
            count += 1;
        }
        let mut rect = RECT {
            left: scale(left),
            right: scale(right),
            top: scale(cy - 14),
            bottom: scale(cy + 14),
        };
        SetTextColor(
            dc,
            ((ink & 255) << 16) | (ink & 0xff00) | ((ink >> 16) & 255),
        );
        DrawTextW(
            dc,
            bytes.as_ptr(),
            count as i32,
            &mut rect,
            align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(dc, prev);
    };
    let hw = v.hw;
    for (y, name, usage, ink) in [
        (37, "CPU", Some(v.cpu), CYAN),
        (94, "GPU", hw.gpu_load, LILAC),
        (152, "RAM", Some(v.ram), MINT),
    ] {
        text(name, 17, 55, y, 0, ink, DT_LEFT);
        text(&percent(usage), 55, 99, y, 1, WHITE, DT_RIGHT);
    }
    for (t, y) in [(hw.cpu, 56), (hw.gpu, 113)] {
        if t.is_none() && y == 56 && v.mhz > 0 {
            text(
                &format!("Max {:.2} GHz", v.mhz as f32 / 1000.),
                17,
                99,
                y,
                3,
                PALE,
                DT_LEFT,
            );
            continue;
        }
        let label = reading(t);
        let wide = t.is_some_and(|x| x >= 100);
        text(&label, 16, if wide { 52 } else { 43 }, y, 2, WHITE, DT_LEFT);
        if t.is_some() {
            text(
                "°C",
                if wide { 50 } else { 42 },
                65,
                y - 3,
                0,
                PALE,
                DT_LEFT,
            );
        }
    }
    text(
        &format!("{:.1} GiB", v.used as f32 / 10.),
        17,
        66,
        169,
        0,
        PALE,
        DT_LEFT,
    );
    text(&temp(hw.dimm), 62, 99, 169, 3, MINT, DT_RIGHT);
    for i in 0..2 {
        let cy = 210 + 18 * i as i32;
        let drive = hw.drive_numbers[i].map_or_else(|| "Disk".to_owned(), |n| format!("Disk {n}"));
        text(&drive, 34, 68, cy, 4, MUTED, DT_LEFT);
        text(&temp(hw.disks[i]), 66, 99, cy, 3, AMBER, DT_RIGHT);
    }
    if let Some(fan) = hw.fans[0] {
        let caption = hw.fans[1].map_or_else(|| format!("{fan} RPM"), |b| format!("{fan} / {b}"));
        text(&caption, 30, 99, 244, 0, PALE, DT_RIGHT);
    } else {
        text(
            &format!("Up {}h {:02}m", v.uptime / 60, v.uptime % 60),
            17,
            99,
            244,
            0,
            PALE,
            DT_RIGHT,
        );
    }
    for (amount, cy) in [(v.rx, 273), (v.tx, 295)] {
        let s = rate(amount);
        let font = if s.len() > 9 { 0 } else { 3 };
        text(&s, 31, 98, cy, font, WHITE, DT_RIGHT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn paint_hidden_capsule_at_two_scales() {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                W,
                H,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!hwnd.is_null());
            for size in [W, W * 2] {
                let mut surface = Surface::new(size).unwrap();
                let values = Values {
                    size,
                    cpu: 34,
                    ram: 56,
                    used: 179,
                    rx: 12_800_000,
                    tx: 350_000,
                    hw: sensors::Overview {
                        cpu: Some(56),
                        gpu: Some(48),
                        gpu_load: Some(19),
                        dimm: Some(37),
                        disks: [Some(40), Some(39)],
                        drive_numbers: [Some(1), Some(2)],
                        fans: [Some(1250), Some(920)],
                        cpu_points: [
                            490, 520, 555, 530, 524, 510, 520, 566, 553, 536, 547, 569, 549, 555,
                            566, 560, 580, 540, 566, 577, 560, 550, 544, 560,
                        ],
                        gpu_points: [
                            440, 451, 456, 469, 460, 441, 480, 454, 466, 480, 477, 500, 432, 445,
                            490, 478, 500, 510, 480, 475, 467, 470, 485, 480,
                        ],
                    },
                    ..Default::default()
                };
                assert!(surface.present(hwnd, &values));
                let pixels = std::slice::from_raw_parts(surface.bits, surface.base.len());
                assert_eq!(pixels[0] >> 24, 0);
                assert_eq!(pixels[pixels.len() / 2 + size as usize / 2] >> 24, 255);
            }
            DestroyWindow(hwnd);
        }
    }
    #[test]
    fn rates_always_show_bytes_and_units() {
        assert_eq!(rate(0), "0 B/s");
        assert_eq!(rate(1024 * 1536), "1.5 MiB/s");
        assert_eq!(rate(999 * 1024), "999 KiB/s");
        assert_eq!(rate(1024 * 1024 * 1024), "1.0 GiB/s");
    }
    #[test]
    fn coalesced_drag_is_not_a_click() {
        let mut d = Drag {
            origin: POINT { x: 100, y: 200 },
            start: POINT { x: 150, y: 230 },
            moved: false,
        };
        assert!(drag_position(&mut d, POINT { x: 153, y: 228 }, 10).is_none());
        assert!(!d.moved);
        let end = drag_position(&mut d, POINT { x: 118, y: 230 }, 10).unwrap();
        assert_eq!((end.x, end.y), (68, 200));
        assert!(d.moved);
        let back = drag_position(&mut d, POINT { x: 150, y: 230 }, 10).unwrap();
        assert_eq!((back.x, back.y), (100, 200));
        assert!(d.moved);
    }
}
