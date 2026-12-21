//! Move a launcher-owned directory to the Windows Recycle Bin.
//!
//! Unlike a private delete folder, this keeps the usual Explorer recovery path
//! available to the user. The shell performs the move; we never fall back to a
//! permanent delete when the Recycle Bin rejects it.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, SHFILEOPSTRUCTW, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT,
};

pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err("要删除的实例目录不存在。".into());
    }
    // The API expects a double-NUL-terminated list of absolute paths.
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.extend([0, 0]);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(format!(
            "Windows 未能把实例移入回收站（错误 {code}）。目录仍在原处；请关闭占用它的程序后重试。"
        ));
    }
    if operation.fAnyOperationsAborted != 0 || path.exists() {
        return Err("移入回收站的操作被中止，实例目录仍在原处。".into());
    }
    Ok(())
}
