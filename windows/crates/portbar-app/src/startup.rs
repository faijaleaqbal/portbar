//! Current-user optional startup registration. Never modifies machine-wide settings.
use std::os::windows::ffi::OsStrExt;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
            RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
            REG_SZ, RRF_RT_REG_SZ,
        },
    },
};
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("Portbar");

fn command(path: &std::path::Path) -> Vec<u16> {
    let mut s = vec![b'"' as u16];
    s.extend(path.as_os_str().encode_wide());
    s.extend("\" --startup\0".encode_utf16());
    s
}

pub fn enabled() -> bool {
    // Check the actual Run entry, not a stale preference.
    let mut len = 0;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut len),
        )
    };
    result == ERROR_SUCCESS && len > 2
}

pub fn set_enabled(enable: bool) -> Result<(), String> {
    let value = if enable {
        Some(command(
            &std::env::current_exe().map_err(|e| e.to_string())?,
        ))
    } else {
        None
    };
    unsafe {
        let mut key = HKEY::default();
        let opened = if enable {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN,
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_SET_VALUE, &mut key)
        };
        if !enable && opened == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if opened != ERROR_SUCCESS {
            return Err(format!("Cannot access startup settings ({opened:?})"));
        }
        let result = match value {
            Some(v) => {
                let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), v.len() * 2);
                RegSetValueExW(key, NAME, 0, REG_SZ, Some(bytes))
            }
            None => RegDeleteValueW(key, NAME),
        };
        let _ = RegCloseKey(key);
        if result == ERROR_SUCCESS || (!enable && result == ERROR_FILE_NOT_FOUND) {
            Ok(())
        } else {
            Err(format!("Could not change startup setting ({result:?})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_executable_for_paths_with_spaces() {
        let value = command(std::path::Path::new(
            r"C:\Program Files\Portbar\portbar.exe",
        ));
        assert_eq!(
            String::from_utf16(&value).unwrap(),
            "\"C:\\Program Files\\Portbar\\portbar.exe\" --startup\0"
        );
    }
}
