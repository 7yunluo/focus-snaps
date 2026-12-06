// Windows 配置持久化（%APPDATA%\FocusSnapS\config.ini）、开机自启注册表与快捷键解析/格式化
#![allow(dead_code)]

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_CONTROL,
    VK_DELETE, VK_END, VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB,
};

use crate::win::util::{default_save_dir, from_wide, roaming_app_data_dir, wide};

pub const DEFAULT_HOTKEY_SNAP: &str = "Alt+Shift+S";
pub const DEFAULT_HOTKEY_FULL: &str = "Alt+Shift+F";
pub const DEFAULT_HOTKEY_COPY_FULL: &str = "";

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "FocusSnapS";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub hotkey_snap: String,
    pub hotkey_full: String,
    pub hotkey_copy_full: String,
    pub save_dir: String,
    pub include_cursor: bool,
    pub show_notifications: bool,
    pub default_width: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey_snap: DEFAULT_HOTKEY_SNAP.to_string(),
            hotkey_full: DEFAULT_HOTKEY_FULL.to_string(),
            hotkey_copy_full: DEFAULT_HOTKEY_COPY_FULL.to_string(),
            save_dir: String::new(),
            include_cursor: false,
            show_notifications: true,
            default_width: 4,
        }
    }
}

pub fn config_path() -> PathBuf {
    roaming_app_data_dir().join("FocusSnapS").join("config.ini")
}

impl Config {
    pub fn load() -> Self {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        }
        std::fs::write(&path, self.serialize()).map_err(|e| format!("保存配置失败: {e}"))
    }

    pub fn serialize(&self) -> String {
        format!(
            "# FocusSnapS Windows 配置文件\n\
             hotkey_snap={}\n\
             hotkey_full={}\n\
             hotkey_copy_full={}\n\
             save_dir={}\n\
             include_cursor={}\n\
             show_notifications={}\n\
             default_width={}\n",
            self.hotkey_snap.trim(),
            self.hotkey_full.trim(),
            self.hotkey_copy_full.trim(),
            self.save_dir.trim(),
            self.include_cursor,
            self.show_notifications,
            self.default_width.clamp(1, 24),
        )
    }

    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "hotkey_snap" => cfg.hotkey_snap = v.to_string(),
                "hotkey_full" => cfg.hotkey_full = v.to_string(),
                "hotkey_copy_full" => cfg.hotkey_copy_full = v.to_string(),
                "save_dir" => cfg.save_dir = v.to_string(),
                "include_cursor" => cfg.include_cursor = matches!(v, "1" | "true" | "True" | "TRUE"),
                "show_notifications" => {
                    cfg.show_notifications = matches!(v, "1" | "true" | "True" | "TRUE")
                }
                "default_width" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.default_width = n.clamp(1, 24);
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// 实际使用的截图保存目录（FOCUSSNAPS_DIR 环境变量 > 配置 save_dir > 系统 Pictures\Screenshots）
    pub fn effective_save_dir(&self) -> PathBuf {
        if let Ok(env_dir) = std::env::var("FOCUSSNAPS_DIR") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        if !self.save_dir.trim().is_empty() {
            return PathBuf::from(self.save_dir.trim());
        }
        default_save_dir()
    }
}

/// 读取当前用户注册表是否启用开机自启
pub fn is_auto_start_enabled() -> bool {
    let subkey = wide(RUN_SUBKEY);
    let value = wide(RUN_VALUE);
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    err == ERROR_SUCCESS && !from_wide(&buf).is_empty()
}

/// 写入或移除当前用户的开机自启动项
pub fn set_auto_start(enabled: bool) -> Result<(), String> {
    let subkey = wide(RUN_SUBKEY);
    let value = wide(RUN_VALUE);
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("打开开机启动注册表项失败: {err:?}"));
    }
    let res = if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("获取可执行文件路径失败: {e}"))?;
        let cmd = format!("\"{}\" --tray", exe.display());
        let wcmd = wide(&cmd);
        let bytes = unsafe {
            std::slice::from_raw_parts(wcmd.as_ptr() as *const u8, wcmd.len() * 2)
        };
        let set_err = unsafe {
            RegSetValueExW(hkey, PCWSTR(value.as_ptr()), None, REG_SZ, Some(bytes))
        };
        if set_err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("写入开机启动项失败: {set_err:?}"))
        }
    } else {
        let del_err = unsafe { RegDeleteValueW(hkey, PCWSTR(value.as_ptr())) };
        // ERROR_FILE_NOT_FOUND = 2，原本就不存在视为成功
        if del_err == ERROR_SUCCESS || del_err.0 == 2 {
            Ok(())
        } else {
            Err(format!("删除开机启动项失败: {del_err:?}"))
        }
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

/// 判断是否纯修饰键（录制快捷键时忽略单独按下）
pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk as u16,
        x if x == VK_SHIFT.0
            || x == VK_LSHIFT.0
            || x == VK_RSHIFT.0
            || x == VK_CONTROL.0
            || x == VK_LCONTROL.0
            || x == VK_RCONTROL.0
            || x == VK_MENU.0
            || x == VK_LMENU.0
            || x == VK_RMENU.0
            || x == VK_LWIN.0
            || x == VK_RWIN.0
    )
}

/// 解析热键字符串（空串返回 Ok(None) 表示禁用）
pub fn parse_hotkey(spec: &str) -> Result<Option<(HOT_KEY_MODIFIERS, u32)>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed == "未设置" || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let mut mods = MOD_NOREPEAT;
    let mut key: Option<u32> = None;

    for raw in trimmed.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            _ => {
                if key.is_some() {
                    return Err(format!("热键包含多个主键: {spec}"));
                }
                let vk = parse_vk(&lower).ok_or_else(|| format!("不支持的热键主键: {raw}"))?;
                key = Some(vk);
            }
        }
    }
    let vk = key.ok_or_else(|| format!("热键缺少主键: {spec}"))?;
    Ok(Some((mods, vk)))
}

fn parse_vk(lower: &str) -> Option<u32> {
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(u32::from(b.to_ascii_uppercase()));
        }
        if b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }
    if let Some(num) = lower.strip_prefix('f') {
        if let Ok(n) = num.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(u32::from(VK_F1.0) + n - 1);
            }
        }
    }
    match lower {
        "printscreen" | "prtsc" | "prntscrn" | "snapshot" => Some(u32::from(VK_SNAPSHOT.0)),
        "space" => Some(u32::from(VK_SPACE.0)),
        "tab" => Some(u32::from(VK_TAB.0)),
        "insert" | "ins" => Some(u32::from(VK_INSERT.0)),
        "delete" | "del" => Some(u32::from(VK_DELETE.0)),
        "home" => Some(u32::from(VK_HOME.0)),
        "end" => Some(u32::from(VK_END.0)),
        "pageup" | "pgup" => Some(u32::from(VK_PRIOR.0)),
        "pagedown" | "pgdn" => Some(u32::from(VK_NEXT.0)),
        ";" | "semicolon" => Some(u32::from(VK_OEM_1.0)),
        "=" | "plus" | "equal" => Some(u32::from(VK_OEM_PLUS.0)),
        "," | "comma" => Some(u32::from(VK_OEM_COMMA.0)),
        "-" | "minus" => Some(u32::from(VK_OEM_MINUS.0)),
        "." | "period" => Some(u32::from(VK_OEM_PERIOD.0)),
        "/" | "slash" => Some(u32::from(VK_OEM_2.0)),
        "`" | "grave" | "tilde" => Some(u32::from(VK_OEM_3.0)),
        "[" | "lbracket" => Some(u32::from(VK_OEM_4.0)),
        "\\" | "backslash" => Some(u32::from(VK_OEM_5.0)),
        "]" | "rbracket" => Some(u32::from(VK_OEM_6.0)),
        "'" | "quote" => Some(u32::from(VK_OEM_7.0)),
        _ => None,
    }
}

/// 将修饰键与虚拟键码格式化为标准热键字符串
pub fn format_hotkey(mods: HOT_KEY_MODIFIERS, vk: u32) -> Option<String> {
    let key_name = format_vk(vk)?;
    let mut parts = Vec::new();
    if (mods.0 & MOD_CONTROL.0) != 0 {
        parts.push("Ctrl".to_string());
    }
    if (mods.0 & MOD_ALT.0) != 0 {
        parts.push("Alt".to_string());
    }
    if (mods.0 & MOD_SHIFT.0) != 0 {
        parts.push("Shift".to_string());
    }
    if (mods.0 & MOD_WIN.0) != 0 {
        parts.push("Win".to_string());
    }
    parts.push(key_name);
    Some(parts.join("+"))
}

pub fn format_vk(vk: u32) -> Option<String> {
    let u = vk as u16;
    if (b'A' as u16..=b'Z' as u16).contains(&u) || (b'0' as u16..=b'9' as u16).contains(&u) {
        return Some((u as u8 as char).to_string());
    }
    if u >= VK_F1.0 && u < VK_F1.0 + 12 {
        return Some(format!("F{}", u - VK_F1.0 + 1));
    }
    let name = match u {
        x if x == VK_SNAPSHOT.0 => "PrintScreen",
        x if x == VK_SPACE.0 => "Space",
        x if x == VK_TAB.0 => "Tab",
        x if x == VK_INSERT.0 => "Insert",
        x if x == VK_DELETE.0 => "Delete",
        x if x == VK_HOME.0 => "Home",
        x if x == VK_END.0 => "End",
        x if x == VK_PRIOR.0 => "PageUp",
        x if x == VK_NEXT.0 => "PageDown",
        x if x == VK_OEM_1.0 => "Semicolon",
        x if x == VK_OEM_PLUS.0 => "Equal",
        x if x == VK_OEM_COMMA.0 => "Comma",
        x if x == VK_OEM_MINUS.0 => "Minus",
        x if x == VK_OEM_PERIOD.0 => "Period",
        x if x == VK_OEM_2.0 => "Slash",
        x if x == VK_OEM_3.0 => "Grave",
        x if x == VK_OEM_4.0 => "LBracket",
        x if x == VK_OEM_5.0 => "Backslash",
        x if x == VK_OEM_6.0 => "RBracket",
        x if x == VK_OEM_7.0 => "Quote",
        _ => return None,
    };
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_preserves_fields() {
        let cfg = Config {
            hotkey_snap: "Ctrl+Alt+A".into(),
            hotkey_full: "PrintScreen".into(),
            hotkey_copy_full: "Ctrl+Shift+C".into(),
            save_dir: "D:\\Screenshots".into(),
            include_cursor: true,
            show_notifications: false,
            default_width: 9,
        };
        let text = cfg.serialize();
        let parsed = Config::parse(&text);
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn parses_and_formats_hotkeys() {
        let (m1, vk1) = parse_hotkey("Alt+Shift+S").unwrap().unwrap();
        assert!((m1.0 & MOD_ALT.0) != 0);
        assert!((m1.0 & MOD_SHIFT.0) != 0);
        assert_eq!(vk1, u32::from(b'S'));
        assert_eq!(format_hotkey(m1, vk1).as_deref(), Some("Alt+Shift+S"));

        let (m2, vk2) = parse_hotkey("Ctrl+F1").unwrap().unwrap();
        assert_eq!(format_hotkey(m2, vk2).as_deref(), Some("Ctrl+F1"));

        let (m3, vk3) = parse_hotkey("PrintScreen").unwrap().unwrap();
        assert_eq!(format_hotkey(m3, vk3).as_deref(), Some("PrintScreen"));

        assert_eq!(parse_hotkey("").unwrap(), None);
        assert_eq!(parse_hotkey("未设置").unwrap(), None);
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert!(parse_hotkey("Alt+Shift").is_err());
        assert!(parse_hotkey("Alt+A+B").is_err());
        assert!(parse_hotkey("Ctrl+UnknownKey").is_err());
    }
}
