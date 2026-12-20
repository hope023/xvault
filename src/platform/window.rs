//! 主窗口初始位置：摆到所在显示器的工作区正中（避开任务栏）。
//! 与 `instance.rs` / `capture.rs` 同一哲学：只差两三个常量，不值得为它引 `windows` crate，
//! 手写 `extern "system"` 即可。

/// 屏幕矩形（物理像素）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WinRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// 算出窗口摆进工作区正中后的外框矩形。
/// 窗口比工作区还大时，先缩到工作区四周各留 `margin` 像素。
pub fn centered_in_work_area(work: WinRect, outer: WinRect, margin: i32) -> WinRect {
    let margin = margin.max(0);
    let max_w = (work.width() - margin * 2).max(1);
    let max_h = (work.height() - margin * 2).max(1);
    let w = outer.width().min(max_w);
    let h = outer.height().min(max_h);
    let left = work.left + (work.width() - w) / 2;
    let top = work.top + (work.height() - h) / 2;
    WinRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// 把主窗口挪到当前显示器工作区正中（外框上下留白相等，不会被任务栏压住）；
/// 窗口比工作区大时顺便缩到能放下。已经最大化时不动它。非 Windows 平台直接返回 false。
pub fn center_in_work_area(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Rect {
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        }

        #[repr(C)]
        struct MonitorInfo {
            cb_size: u32,
            rc_monitor: Rect,
            rc_work: Rect,
            dw_flags: u32,
        }

        #[link(name = "user32")]
        extern "system" {
            fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
            fn GetMonitorInfoW(hmon: *mut c_void, info: *mut MonitorInfo) -> i32;
            fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
            fn SetWindowPos(
                hwnd: *mut c_void,
                after: *mut c_void,
                x: i32,
                y: i32,
                cx: i32,
                cy: i32,
                flags: u32,
            ) -> i32;
            fn IsZoomed(hwnd: *mut c_void) -> i32;
        }

        const MONITOR_DEFAULTTONEAREST: u32 = 2;
        const SWP_NOZORDER: u32 = 0x0004;
        const SWP_NOACTIVATE: u32 = 0x0010;
        let zero = Rect { left: 0, top: 0, right: 0, bottom: 0 };

        let h = hwnd as *mut c_void;
        if h.is_null() {
            return false;
        }
        unsafe {
            if IsZoomed(h) != 0 {
                return false;
            }
            let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
            if mon.is_null() {
                return false;
            }
            let mut mi = MonitorInfo {
                cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                rc_monitor: zero,
                rc_work: zero,
                dw_flags: 0,
            };
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return false;
            }
            let mut rc = zero;
            if GetWindowRect(h, &mut rc) == 0 {
                return false;
            }
            let to_rect = |r: Rect| WinRect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            };
            let target = centered_in_work_area(to_rect(mi.rc_work), to_rect(rc), 16);
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                target.left,
                target.top,
                target.width(),
                target.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            ) != 0
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_window_in_work_area() {
        // 3072×1920 @200%，底部任务栏占 96 物理像素；窗口外框约 2400×1620
        let work = WinRect {
            left: 0,
            top: 0,
            right: 3072,
            bottom: 1824,
        };
        let outer = WinRect {
            left: 120,
            top: 400,
            right: 2520,
            bottom: 2020,
        };
        let c = centered_in_work_area(work, outer, 16);
        assert_eq!(c.width(), 2400);
        assert_eq!(c.height(), 1620);
        assert_eq!(c.left, 336);
        assert_eq!(c.top, 102);
    }

    #[test]
    fn shrinks_oversized_window_with_margin() {
        let work = WinRect {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 728,
        };
        let outer = WinRect {
            left: 0,
            top: 0,
            right: 1800,
            bottom: 1200,
        };
        let c = centered_in_work_area(work, outer, 16);
        assert_eq!(c.width(), 1334);
        assert_eq!(c.height(), 696);
        assert_eq!(c.left, 16);
        assert_eq!(c.top, 16);
    }

    #[test]
    fn respects_offset_work_area() {
        let work = WinRect {
            left: 1920,
            top: 40,
            right: 3840,
            bottom: 1040,
        };
        let outer = WinRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 600,
        };
        let c = centered_in_work_area(work, outer, 16);
        assert_eq!(c.left, 1920 + (1920 - 1000) / 2);
        assert_eq!(c.top, 40 + (1000 - 600) / 2);
    }
}