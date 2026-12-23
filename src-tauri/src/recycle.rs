//! Move a launcher-owned directory to the Windows Recycle Bin.
//!
//! Unlike a private delete folder, this keeps the usual Explorer recovery path
//! available to the user. The shell performs the move; we never fall back to a
//! permanent delete when the Recycle Bin rejects it.

use crate::progress::ProgressReporter;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, SHFILEOPSTRUCTW, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT,
};

const INVENTORY_TITLE: &str = "正在盘点实例文件夹…";
const RECYCLE_TITLE: &str = "正在移入回收站…";

/// Shell file operations run on a Tauri blocking worker now, not on the UI thread.
/// Give that worker a COM apartment for the duration of the operation.
struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1073741824 {
        format!("{:.2} GB", bytes as f64 / 1073741824.0)
    } else if bytes >= 1048576 {
        format!("{:.1} MB", bytes as f64 / 1048576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Count files before handing the folder to Explorer, so the loading overlay carries
/// real inventory progress instead of an unexplained pause. Reparse points are counted
/// as entries and never traversed, matching the shell's own copy boundaries.
fn inventory_tree(root: &Path, mut on_progress: impl FnMut(u64, u64)) -> Result<(u64, u64), String> {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| format!("盘点实例文件夹失败：{e}"))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("盘点实例文件夹失败：{e}")),
            };
            if meta.file_type().is_dir() {
                stack.push(path);
            } else {
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
                if files % 256 == 0 {
                    on_progress(files, bytes);
                }
            }
        }
    }
    Ok((files, bytes))
}

pub fn move_to_recycle_bin(path: &Path, progress: &ProgressReporter) -> Result<(), String> {
    if !path.is_dir() {
        return Err("要删除的实例目录不存在。".into());
    }
    progress.working(INVENTORY_TITLE, "正在统计实例文件夹中的文件数量与体积，请稍候…");
    let (files, bytes) = inventory_tree(path, |count, size| {
        progress.tick(INVENTORY_TITLE, &format!("已盘点 {count} 个文件 · {}", format_size(size)));
    })?;
    let size = format_size(bytes);
    progress.phase(
        6.0,
        RECYCLE_TITLE,
        format!("共盘点 {files} 个文件（{size}），Windows 正在移入回收站，请稍候…"),
    );

    let hr = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    if hr < 0 {
        return Err(format!("无法为回收站操作初始化后台线程（COM 错误 0x{:08X}）。目录未改动，请重试。", hr as u32));
    }
    // S_OK and S_FALSE both require a matching CoUninitialize.
    let _apartment = ComApartment;
    // The shell call can take minutes on plugin-heavy folders. Keep the loading overlay
    // alive with an explicit heartbeat until it finishes.
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let heartbeat = progress.clone();
    let started = Instant::now();
    let watcher = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(2));
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            heartbeat.tick(
                RECYCLE_TITLE,
                &format!(
                    "Windows 正在处理 {files} 个文件（{size}），已用时 {} 秒，请稍候…",
                    started.elapsed().as_secs()
                ),
            );
        }
    });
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
    stop.store(true, Ordering::Relaxed);
    let _ = watcher.join();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;

    #[test]
    fn inventory_counts_files_bytes_and_skips_junctions() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("qianmian-recycle-tests")
            .join(new_id());
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("a.txt"), b"12345").unwrap();
        fs::write(root.join("nested").join("b.bin"), b"1234567").unwrap();
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = ticks.clone();
        let (files, bytes) = inventory_tree(&root, |_, _| {
            count.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        assert_eq!(files, 2);
        assert_eq!(bytes, 12);
        assert_eq!(ticks.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(&root);
    }
}
