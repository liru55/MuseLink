//! 令牌：43 字符 base64url（32 随机字节），首字符避开 '-'。
//! 与 Python 版同一文件（~/.muse-bridge/token），格式与轮换行为兼容。

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use subtle::ConstantTimeEq;

pub fn generate() -> String {
    loop {
        let mut buf = [0u8; 32];
        getrandom::getrandom(&mut buf).expect("系统随机源不可用");
        let tok = URL_SAFE_NO_PAD.encode(buf);
        if !tok.starts_with('-') {
            return tok; // 恒为 43 字符
        }
    }
}

pub fn load(path: &Path) -> std::io::Result<String> {
    let value = std::fs::read_to_string(path)?.trim().to_string();
    if value.is_empty() {
        return Err(std::io::Error::other("令牌文件为空"));
    }
    Ok(value)
}

/// 轮换：新令牌只写本机文件，绝不通过任何响应返回。
/// On Windows, saving also applies an owner-only DACL; if that fails,
/// the file is removed and the save fails closed.
pub fn save(path: &Path, token: &str) -> std::io::Result<()> {
    super::storage::atomic_write(path, token.as_bytes())?;
    restrict_to_owner(path)
}

#[cfg(windows)]
fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    let result = unsafe { set_owner_only_dacl(path) };
    if result.is_err() {
        // Never leave an unprotected token file behind.
        let _ = std::fs::remove_file(path);
    }
    result
}

#[cfg(not(windows))]
fn restrict_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Sets a DACL with a single ACE granting full control to the current
/// process's user. Inheritance is blocked (PROTECTED) and any existing
/// ACEs are replaced.
#[cfg(windows)]
unsafe fn set_owner_only_dacl(path: &Path) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW, SetNamedSecurityInfoW,
        TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed: u32 = 0;
    GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
    let mut buffer = vec![0u8; needed as usize];
    let ok = GetTokenInformation(
        token,
        TokenUser,
        buffer.as_mut_ptr() as *mut c_void,
        needed,
        &mut needed,
    );
    CloseHandle(token);
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let user = &*(buffer.as_ptr() as *const TOKEN_USER);
    let sid = user.User.Sid;

    let mut access: EXPLICIT_ACCESS_W = std::mem::zeroed();
    access.grfAccessPermissions = FILE_ALL_ACCESS;
    access.grfAccessMode = SET_ACCESS;
    access.grfInheritance = 0;
    access.Trustee = TRUSTEE_W {
        pMultipleTrustee: std::ptr::null_mut(),
        MultipleTrusteeOperation: 0,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: TRUSTEE_IS_USER,
        ptstrName: sid as *mut u16,
    };
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let code = SetEntriesInAclW(1, &access, std::ptr::null_mut(), &mut dacl);
    if code != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let code = SetNamedSecurityInfoW(
        wide.as_ptr(),
        SE_FILE_OBJECT,
        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        dacl,
        std::ptr::null_mut(),
    );
    LocalFree(dacl as *mut c_void);
    if code != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

/// 界面只用文件时间判断试读确认是否过期，无需读取或派生令牌内容。
pub fn file_version(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    let stamp = |time: std::time::SystemTime| {
        time.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|value| value.as_nanos())
    };
    let modified = stamp(metadata.modified().ok()?)?;
    let created = metadata.created().ok().and_then(stamp).unwrap_or_default();
    Some(format!("{modified}:{created}:{}", metadata.len()))
}

/// 常数时间比较（对应 Python hmac.compare_digest）。
/// 长度不同时直接返回 false（与 compare_digest 对字符串的行为一致）。
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.as_bytes().ct_eq(b.as_bytes()).unwrap_u8() == 1
}

/// 校验 Authorization 头。规则与 Python 版一致：必须 "Bearer " 前缀，值 trim 后比较。
pub fn check_auth_header(header_value: Option<&str>, token: &str) -> bool {
    let Some(v) = header_value else { return false };
    let Some(rest) = v.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(rest.trim(), token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_shape() {
        let t = generate();
        assert_eq!(t.len(), 43);
        assert!(!t.starts_with('-'));
        assert!(
            t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
    }

    #[test]
    fn auth_header_rules() {
        assert!(check_auth_header(Some("Bearer abc"), "abc"));
        assert!(
            !check_auth_header(Some("bearer abc"), "abc"),
            "前缀大小写敏感"
        );
        assert!(check_auth_header(Some("Bearer abc "), "abc"), "值会 trim");
        assert!(!check_auth_header(Some("Bearer xyz"), "abc"));
        assert!(!check_auth_header(None, "abc"));
        assert!(!check_auth_header(Some(""), "abc"));
    }
}
