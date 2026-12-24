use base64::Engine;
use sha2::{Digest, Sha512};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

pub fn now_iso() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn now_utc_millis() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn compact_time() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn normalize_path(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = absolute.to_string_lossy().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    // `std::path::absolute` does not always collapse `.` on older toolchains.
    let mut clean = PathBuf::new();
    for c in Path::new(&s).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean.to_string_lossy().replace('/', "\\")
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    normalize_path(a).to_lowercase() == normalize_path(b).to_lowercase()
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let tmp = path.with_extension(format!("{}.tmp", path.extension().and_then(OsStr::to_str).unwrap_or("")));
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败：{e}"))?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| format!("保存文件失败：{e}"))
}

pub fn validate_instance_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    let count = name.chars().count();
    if count == 0 {
        return Err("实例名称不能为空。".into());
    }
    if count > 40 {
        return Err("实例名称最多 40 个字符。".into());
    }
    if name.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c)) {
        return Err("实例名称不能包含 \\ / : * ? \" < > | 或控制字符。".into());
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("实例名称不能以点或空格结尾。".into());
    }
    let upper = name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|x| stem == *x)
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err("实例名称不能使用 Windows 保留设备名。".into());
    }
    Ok(name.to_string())
}

pub fn tail_log(root: &Path, category: &str, message: &str) {
    let _ = fs::create_dir_all(root.join("logs"));
    let path = root.join("logs").join(format!("launcher-{}.log", chrono::Local::now().format("%Y-%m-%d")));
    let line = format!("{} [{category}] {message}\r\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == 259 // STILL_ACTIVE
    }
}

/// A recorded PID can be reused by Windows after the original DSH launcher exits.
/// Only treat it as this instance when the executable image is still its own runtime.
pub fn process_is_instance_runtime(pid: u32, runtime_exe: &str) -> bool {
    if !process_alive(pid) {
        return false;
    }
    let actual = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length);
        CloseHandle(handle);
        if ok == 0 || length == 0 {
            return false;
        }
        PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]))
    };
    let Ok(actual) = fs::canonicalize(actual) else {
        return false;
    };
    let Ok(expected) = fs::canonicalize(runtime_exe) else {
        return false;
    };
    actual
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
}

static mut CLOSE_TARGET_PID: u32 = 0;

unsafe extern "system" fn close_windows_for_pid(hwnd: *mut core::ffi::c_void, _lparam: isize) -> i32 {
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == CLOSE_TARGET_PID {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    1
}

/// Ask the instance's top-level windows to close. It is best-effort: a tray-resident app may refuse.
pub fn request_graceful_close(pid: u32) -> usize {
    let previous = unsafe { CLOSE_TARGET_PID };
    unsafe {
        CLOSE_TARGET_PID = pid;
        let mut count = 0usize;
        // EnumWindows callback cannot capture state; a second pass is not needed for the action itself.
        let _ = &mut count;
        EnumWindows(Some(close_windows_for_pid), 0);
        CLOSE_TARGET_PID = previous;
    }
    // The exact number is not important; callers poll the real process state.
    1
}

pub fn sha512_file(path: &Path) -> Result<(String, String), String> {
    let mut file = File::open(path).map_err(|e| format!("无法读取文件：{e}"))?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("校验读取失败：{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let hex = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok((base64::engine::general_purpose::STANDARD.encode(digest), hex))
}

pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            match fs::metadata(&p) {
                Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
                Ok(m) if m.is_dir() => total = total.saturating_add(dir_size(&p)),
                _ => {}
            }
        }
    }
    total
}

/// Copy a directory tree. Symlinks/junctions are followed as content, with ancestor cycle protection.
pub fn copy_tree<F>(src: &Path, dst: &Path, filter: &F) -> Result<(), String>
where
    F: Fn(&Path) -> bool,
{
    copy_tree_observed(src, dst, filter, &mut |_| {})
}

/// Same copy semantics as `copy_tree`, with a callback after every file lands in the destination.
/// Long-running callers use it to report indeterminate progress without changing what is copied.
pub fn copy_tree_observed<F, O>(src: &Path, dst: &Path, filter: &F, on_file: &mut O) -> Result<(), String>
where
    F: Fn(&Path) -> bool,
    O: FnMut(&Path),
{
    let mut ancestors = Vec::new();
    copy_tree_inner(src, dst, filter, &mut ancestors, 0, on_file)
}

fn copy_tree_inner<F, O>(
    src: &Path,
    dst: &Path,
    filter: &F,
    ancestors: &mut Vec<PathBuf>,
    depth: usize,
    on_file: &mut O,
) -> Result<(), String>
where
    F: Fn(&Path) -> bool,
    O: FnMut(&Path),
{
    if depth > 48 {
        return Err("目录嵌套层级过深，已停止复制以避免循环。".into());
    }
    let canonical = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    if ancestors.iter().any(|p| p == &canonical) {
        return Ok(());
    }
    fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败：{e}", dst.display()))?;
    ancestors.push(canonical);
    let entries = fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败：{e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("读取目录项失败：{e}"))?;
        let from = entry.path();
        if !filter(&from) {
            continue;
        }
        let to = dst.join(entry.file_name());
        let meta = match fs::metadata(&from) {
            Ok(m) => m,
            Err(_) => continue, // dangling link
        };
        if meta.is_dir() {
            copy_tree_inner(&from, &to, filter, ancestors, depth + 1, on_file)?;
        } else if meta.is_file() {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
            }
            fs::copy(&from, &to).map_err(|e| format!("复制 {} 失败：{e}", from.display()))?;
            on_file(&to);
        }
    }
    ancestors.pop();
    Ok(())
}

pub fn remove_dir_checked(root: &Path, target: &Path) -> Result<(), String> {
    let root_norm = normalize_path(root).to_lowercase();
    let target_norm = normalize_path(target).to_lowercase();
    if target_norm == root_norm || !target_norm.starts_with(&(root_norm.clone() + "\\")) {
        return Err("拒绝删除：目标不在允许的数据目录内。".into());
    }
    if target.exists() {
        fs::remove_dir_all(target).map_err(|e| format!("删除目录失败：{e}"))?;
    }
    Ok(())
}

pub fn unix_seconds_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn human_io_error(e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => format!("没有目录写入权限：{e}"),
        io::ErrorKind::NotFound => format!("路径不存在：{e}"),
        _ if e.raw_os_error() == Some(112) => "磁盘空间不足。".into(),
        _ => e.to_string(),
    }
}
