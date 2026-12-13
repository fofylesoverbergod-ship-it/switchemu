// Minimal Win32 window: shows a 0RGB framebuffer and reads keyboard state. No external crates.
#![allow(non_snake_case, clippy::upper_case_acronyms)]
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

type HWND = *mut c_void;
type HANDLE = *mut c_void;

#[repr(C)]
struct WNDCLASSW {
    style: u32,
    lpfnWndProc: extern "system" fn(HWND, u32, usize, isize) -> isize,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: HANDLE,
    hIcon: HANDLE,
    hCursor: HANDLE,
    hbrBackground: HANDLE,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wParam: usize,
    lParam: isize,
    time: u32,
    pt: [i32; 2],
    lPrivate: u32,
}

#[repr(C)]
struct BITMAPINFO {
    biSize: u32,
    biWidth: i32,
    biHeight: i32,
    biPlanes: u16,
    biBitCount: u16,
    biCompression: u32,
    biSizeImage: u32,
    biXPelsPerMeter: i32,
    biYPelsPerMeter: i32,
    biClrUsed: u32,
    biClrImportant: u32,
    bmiColors: [u32; 1],
}

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> HANDLE;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(c: *const WNDCLASSW) -> u16;
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32,
        parent: HWND, menu: HANDLE, inst: HANDLE, param: *mut c_void) -> HWND;
    fn DefWindowProcW(h: HWND, m: u32, w: usize, l: isize) -> isize;
    fn PeekMessageW(msg: *mut MSG, h: HWND, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const MSG) -> i32;
    fn DispatchMessageW(msg: *const MSG) -> isize;
    fn GetDC(h: HWND) -> HANDLE;
    fn ReleaseDC(h: HWND, dc: HANDLE) -> i32;
    fn GetAsyncKeyState(vk: i32) -> i16;
    fn GetForegroundWindow() -> HWND;
    fn AdjustWindowRect(r: *mut RECT, style: u32, menu: i32) -> i32;
    fn GetClientRect(h: HWND, r: *mut RECT) -> i32;
    fn LoadCursorW(inst: HANDLE, name: *const u16) -> HANDLE;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn StretchDIBits(dc: HANDLE, xd: i32, yd: i32, wd: i32, hd: i32, xs: i32, ys: i32, ws: i32, hs: i32,
        bits: *const c_void, bmi: *const BITMAPINFO, usage: u32, rop: u32) -> i32;
}

static CLOSED: AtomicBool = AtomicBool::new(false);

extern "system" fn wndproc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    const WM_CLOSE: u32 = 0x0010;
    if m == WM_CLOSE {
        CLOSED.store(true, Ordering::SeqCst);
        return 0;
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct Window {
    hwnd: HWND,
    w: usize,
    h: usize,
}

pub mod vk {
    pub const ESC: i32 = 0x1B;
    pub const ENTER: i32 = 0x0D;
    pub const BACK: i32 = 0x08;
    pub const LEFT: i32 = 0x25;
    pub const UP: i32 = 0x26;
    pub const RIGHT: i32 = 0x27;
    pub const DOWN: i32 = 0x28;
}

impl Window {
    pub fn new(title: &str, w: usize, h: usize) -> Option<Window> {
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;
        unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let class = wide("switchemu_wnd");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: wndproc,
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: inst,
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            RegisterClassW(&wc);
            let mut r = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, 0);
            let t = wide(title);
            let hwnd = CreateWindowExW(0, class.as_ptr(), t.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100, 100, r.right - r.left, r.bottom - r.top,
                std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null_mut());
            if hwnd.is_null() { None } else { Some(Window { hwnd, w, h }) }
        }
    }

    /// Pump messages; returns false once the window was closed.
    pub fn pump(&mut self) -> bool {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 1) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !CLOSED.load(Ordering::SeqCst)
    }

    pub fn key(&self, vk: i32) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd && (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
    }

    pub fn draw(&mut self, pixels: &[u32]) {
        unsafe {
            let bmi = BITMAPINFO {
                biSize: 40,
                biWidth: self.w as i32,
                biHeight: -(self.h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
                bmiColors: [0],
            };
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetClientRect(self.hwnd, &mut r);
            let dc = GetDC(self.hwnd);
            StretchDIBits(dc, 0, 0, r.right, r.bottom, 0, 0, self.w as i32, self.h as i32,
                pixels.as_ptr() as *const c_void, &bmi, 0, 0x00CC_0020);
            ReleaseDC(self.hwnd, dc);
        }
    }
}
