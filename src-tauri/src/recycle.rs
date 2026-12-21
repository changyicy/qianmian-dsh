//! Move a launcher-owned directory to the Windows Recycle Bin.
//!
//! Unlike a private delete folder, this keeps the usual Explorer recovery path
//! available to the user. The shell performs the move; we never fall back to a
//! permanent delete when the Recycle Bin rejects it.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, SHFILEOPSTRUCTW, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT,
};

/// Shell file operations run on a Tauri blocking worker now, not on the UI thread.
/// Give that worker a COM apartment for the duration of the operation.
struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err("要删除的实例目录不存在。".into());
    }
    let hr = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    if hr < 0 {
        return Err(format!("无法为回收站操作初始化后台线程（COM 错误 0x{:08X}）。目录未改动，请重试。", hr as u32));
    }
    // S_OK and S_FALSE both require a matching CoUninitialize.
    let _apartment = ComApartment;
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
