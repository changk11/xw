//! Platform integration helpers: open URL in default browser, Windows autostart, relative time.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Human-friendly relative time in Chinese.
pub fn format_relative_time(ts_secs: i64, now_secs: i64) -> String {
    if ts_secs <= 0 {
        return "时间未知".into();
    }
    let diff = now_secs - ts_secs;
    if diff < -120 {
        return "刚刚".into();
    }
    if diff < 60 {
        return "刚刚".into();
    }
    if diff < 3600 {
        return format!("{} 分钟前", diff / 60);
    }
    if diff < 86_400 {
        // Check if it falls on yesterday calendar day in local time (UTC+8 or system local)
        let ts_local = chrono::DateTime::from_timestamp(ts_secs, 0).map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        });
        let now_local = chrono::DateTime::from_timestamp(now_secs, 0).map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        });
        if let (Some(t), Some(n)) = (ts_local, now_local) {
            let td = &t[..10];
            let nd = &n[..10];
            if td != nd && diff >= 3600 {
                // Same calendar day check: if ts's calendar day < now's calendar day and hour
                if diff < 20 * 3600 {
                    return format!("{} 小时前", diff / 3600);
                }
                return format!("昨天 {}", &t[11..16]);
            }
        }
        return format!("{} 小时前", diff / 3600);
    }
    if diff < 2 * 86_400 {
        if let Some(t) =
            chrono::DateTime::from_timestamp(ts_secs, 0).map(|d| d.with_timezone(&chrono::Local))
        {
            return format!("昨天 {}", t.format("%H:%M"));
        }
        return "昨天".into();
    }
    if let Some(t) =
        chrono::DateTime::from_timestamp(ts_secs, 0).map(|d| d.with_timezone(&chrono::Local))
    {
        if now_secs - ts_secs < 30 * 86_400 {
            return t.format("%m-%d %H:%M").to_string();
        }
        return t.format("%Y-%m-%d").to_string();
    }
    "较早".into()
}

/// Open URL with the OS default browser. Only http/https are allowed.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("链接无效: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("仅允许在浏览器中打开 http/https 链接".into());
    }

    #[cfg(target_os = "windows")]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lpoperation: *const u16,
                lpfile: *const u16,
                lpparameters: *const u16,
                lpdirectory: *const u16,
                nshowcmd: i32,
            ) -> isize;
        }
        let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = OsStr::new(trimmed).encode_wide().chain(Some(0)).collect();
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        if result <= 32 {
            return Err(format!("无法调用系统浏览器 (ShellExecute 返回 {result})"));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开浏览器: {e}"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开浏览器: {e}"))
    }
}

/// Windows per-user autostart via HKCU Run key (no admin needed; off by default).
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        const VALUE_NAME: &str = "Xw";
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .map_err(|e| format!("无法访问注册表启动项: {e}"))?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {e}"))?;
            let val = format!("\"{}\"", exe.display());
            key.set_value(VALUE_NAME, &val)
                .map_err(|e| format!("写入启动项失败: {e}"))?;
        } else {
            match key.delete_value(VALUE_NAME) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("删除启动项失败: {e}")),
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_formatting() {
        let now = 1_800_000_000;
        assert_eq!(format_relative_time(now - 10, now), "刚刚");
        assert_eq!(format_relative_time(now - 300, now), "5 分钟前");
        assert_eq!(format_relative_time(now - 7_200, now), "2 小时前");
        assert_eq!(format_relative_time(0, now), "时间未知");
    }

    #[test]
    fn open_in_browser_rejects_non_http() {
        assert!(open_in_browser("file:///C:/Windows/System32/cmd.exe").is_err());
        assert!(open_in_browser("javascript:alert(1)").is_err());
        assert!(open_in_browser("not a url").is_err());
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn autostart_toggles_hkcu_run_key_and_restores_original_state() {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        const VALUE_NAME: &str = "Xw";
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .expect("open HKCU Run key");
        // Snapshot original value (usually absent because launch_on_startup defaults to false).
        let original: Option<String> = key.get_value(VALUE_NAME).ok();

        set_autostart(true).expect("enable autostart");
        let written: String = key
            .get_value(VALUE_NAME)
            .expect("value exists after enabling");
        assert!(written.starts_with('"') && written.ends_with('"'));
        assert!(written.contains("xw") || written.ends_with(".exe\""));

        set_autostart(false).expect("disable autostart");
        let after_disable: Result<String, _> = key.get_value(VALUE_NAME);
        assert!(after_disable.is_err(), "value removed after disabling");

        // Restore original state so tests never leave autostart enabled on a developer machine.
        match &original {
            Some(v) => key
                .set_value(VALUE_NAME, v)
                .expect("restore original value"),
            None => set_autostart(false).expect("keep disabled"),
        }
        assert_eq!(key.get_value::<String, _>(VALUE_NAME).ok(), original);
    }
}
