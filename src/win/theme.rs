// Windows 系统强调色读取
#![allow(dead_code)]

use std::ffi::c_void;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

use crate::model::FALLBACK_ACCENT;
use crate::win::util::wide;

/// 解析注册表 HKCU\Software\Microsoft\Windows\DWM\AccentColor（ABGR 字节序）
pub fn parse_abgr(v: u32) -> (f64, f64, f64) {
    (
        f64::from(v & 0xff) / 255.0,
        f64::from((v >> 8) & 0xff) / 255.0,
        f64::from((v >> 16) & 0xff) / 255.0,
    )
}

/// 解析 DwmGetColorizationColor（ARGB 字节序）
pub fn parse_argb(v: u32) -> (f64, f64, f64) {
    (
        f64::from((v >> 16) & 0xff) / 255.0,
        f64::from((v >> 8) & 0xff) / 255.0,
        f64::from(v & 0xff) / 255.0,
    )
}

/// 读取当前 Windows 系统强调色
pub fn accent() -> (f64, f64, f64) {
    if let Some(c) = accent_from_registry() {
        return c;
    }
    if let Some(c) = accent_from_dwm() {
        return c;
    }
    FALLBACK_ACCENT
}

fn accent_from_registry() -> Option<(f64, f64, f64)> {
    let subkey = wide("Software\\Microsoft\\Windows\\DWM");
    let value = wide("AccentColor");
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if err == ERROR_SUCCESS {
        Some(parse_abgr(data))
    } else {
        None
    }
}

fn accent_from_dwm() -> Option<(f64, f64, f64)> {
    let mut color: u32 = 0;
    let mut opaque = BOOL(0);
    unsafe {
        DwmGetColorizationColor(&mut color, &mut opaque).ok()?;
    }
    Some(parse_argb(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_abgr_and_argb_byte_orders() {
        // R=0x35, G=0x84, B=0xe4
        let abgr = 0xff_e4_84_35;
        let argb = 0xff_35_84_e4;
        let c1 = parse_abgr(abgr);
        let c2 = parse_argb(argb);
        assert!((c1.0 - c2.0).abs() < 1e-6);
        assert!((c1.1 - c2.1).abs() < 1e-6);
        assert!((c1.2 - c2.2).abs() < 1e-6);
        assert!((c1.0 - 0x35 as f64 / 255.0).abs() < 1e-6);
        assert!((c1.2 - 0xe4 as f64 / 255.0).abs() < 1e-6);
    }
}
