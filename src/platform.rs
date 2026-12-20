//! Desktop integration for Windows. Only explicit local paths and numeric work
//! IDs are passed to the shell.
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HGLOBAL, POINT, RPC_E_CHANGED_MODE},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY},
    System::{
        Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        DataExchange::{
            CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
            IsClipboardFormatAvailable, OpenClipboard,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::CF_UNICODETEXT,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW},
        WindowsAndMessaging::{GetCursorPos, MessageBoxW, MB_ICONERROR, MB_OK, SW_SHOWNORMAL},
    },
};

pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

struct LockedText(HGLOBAL);
impl Drop for LockedText {
    fn drop(&mut self) {
        unsafe {
            GlobalUnlock(self.0);
        }
    }
}

pub fn clipboard() -> Result<String> {
    // A change notification can arrive while the source still holds its lock.
    let mut retries = 3;
    while unsafe { OpenClipboard(null_mut()) } == 0 {
        if retries == 0 {
            bail!("剪贴板正在被占用，请稍后重试")
        }
        retries -= 1;
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    let _clipboard = Clipboard;
    unsafe {
        let format = u32::from(CF_UNICODETEXT);
        if IsClipboardFormatAvailable(format) == 0 {
            return Ok(String::new());
        }
        let mem = GetClipboardData(format);
        ensure!(!mem.is_null(), "无法读取剪贴板文字");
        let size = GlobalSize(mem) / std::mem::size_of::<u16>();
        if size == 0 {
            return Ok(String::new());
        }
        let ptr = GlobalLock(mem).cast::<u16>();
        ensure!(!ptr.is_null(), "无法访问剪贴板文字");
        let _locked = LockedText(mem);
        // Treat clipboard contents as untrusted. Search for the terminator
        // within the reported allocation and copy while both guards are live.
        let text = std::slice::from_raw_parts(ptr, size);
        let end = text.iter().position(|&u| u == 0).unwrap_or(text.len());
        Ok(String::from_utf16_lossy(&text[..end]))
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

struct Shell(bool);
impl Shell {
    fn enter() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        // The caller may already have initialized COM in a different apartment.
        ensure!(
            hr >= 0 || hr == RPC_E_CHANGED_MODE,
            "无法启动 Windows 资源管理器"
        );
        Ok(Self(hr >= 0))
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

fn launch(target: &OsStr) -> Result<()> {
    let _shell = Shell::enter()?;
    let file = wide(target);
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            windows_sys::w!("open"),
            file.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    ensure!((result as isize) > 32, "无法打开该项目，请检查默认应用设置");
    Ok(())
}

// std::fs::canonicalize resolves junctions and file links, but produces an
// extended Win32 path. Explorer consumes conventional drive or UNC paths.
fn shell_path(path: &Path) -> Result<OsString> {
    let path = path
        .canonicalize()
        .context("文件或文件夹已移动、删除或不可访问")?;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        bail!("无效的文件路径");
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(_) => {
            let v = path.as_os_str().encode_wide().skip(4).collect::<Vec<_>>();
            Ok(OsString::from_wide(&v))
        }
        Prefix::VerbatimUNC(..) => {
            let v = r"\\"
                .encode_utf16()
                .chain(path.as_os_str().encode_wide().skip(8))
                .collect::<Vec<_>>();
            Ok(OsString::from_wide(&v))
        }
        Prefix::Disk(_) | Prefix::UNC(..) => Ok(path.into_os_string()),
        _ => bail!("无法在资源管理器中打开此路径"),
    }
}

fn allowed_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4"
            | "m4v"
            | "mkv"
            | "mov"
            | "webm"
            | "avi"
            | "mp3"
            | "m4a"
            | "flac"
            | "ogg"
            | "aac"
            | "wav"
            | "jpg"
            | "jpeg"
            | "jfif"
            | "png"
            | "bmp"
            | "webp"
            | "avif"
            | "heic"
            | "gif"
            | "json"
            | "txt"
    )
}

pub fn open(path: &Path) -> Result<()> {
    let target = shell_path(path)?;
    let resolved = Path::new(&target);
    ensure!(
        resolved.is_dir() || (resolved.is_file() && allowed_file(resolved)),
        "仅可打开保存目录、媒体文件、JSON 或 TXT 文件"
    );
    launch(&target)
}

pub fn locate(path: &Path) -> Result<()> {
    let target = wide(&shell_path(path)?);
    let _shell = Shell::enter()?;
    unsafe {
        let item = ILCreateFromPathW(target.as_ptr());
        ensure!(!item.is_null(), "无法定位该文件");
        // A zero item count selects the fully-qualified item in its parent.
        let result = SHOpenFolderAndSelectItems(item, 0, null(), 0);
        ILFree(item);
        ensure!(result >= 0, "资源管理器无法定位该文件");
    }
    Ok(())
}

fn work_url(id: &str, album: bool) -> Result<String> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "缺少有效的作品 ID"
    );
    let kind = if album { "note" } else { "video" };
    Ok(format!("https://www.douyin.com/{kind}/{id}"))
}

pub fn comment(id: &str, album: bool) -> Result<()> {
    launch(OsStr::new(&work_url(id, album)?))
}

pub fn error(text: &str) {
    let message = wide(OsStr::new(text));
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            windows_sys::w!("抖音视频与图文下载器"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn scaled_size(width: i32, height: i32, dpi: u32) -> [f32; 2] {
    let scale = 96. / dpi.max(1) as f32;
    [
        (width as f32 * scale * 0.90).min(1240.).round(),
        (height as f32 * scale * 0.90).min(940.).round(),
    ]
}

pub fn main_size() -> [f32; 2] {
    unsafe {
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return [1000., 680.];
        }
        let (mut x, mut y) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) < 0 || x == 0 {
            x = 96;
        }
        let r = info.rcWork;
        scaled_size(r.right - r.left, r.bottom - r.top, x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_media_and_data_files() {
        for p in ["视频.MP4", "图文/test.JPG", "作品记录.json", "日志.txt"] {
            assert!(allowed_file(Path::new(p)));
        }
        for p in [
            "test.mp4.exe",
            "demo.lnk",
            "run.cmd",
            "text.url",
            "file.svg",
        ] {
            assert!(!allowed_file(Path::new(p)));
        }
    }
    #[test]
    fn constructs_numeric_douyin_links_only() {
        assert_eq!(
            work_url("1234", true).unwrap(),
            "https://www.douyin.com/note/1234"
        );
        assert_eq!(
            work_url("1234", false).unwrap(),
            "https://www.douyin.com/video/1234"
        );
        for malformed in ["", "abc", "123/456", "123?foo", "１２３"] {
            assert!(work_url(malformed, false).is_err());
        }
    }
    #[test]
    fn main_window_uses_logical_work_area() {
        assert_eq!(scaled_size(1920, 1040, 96), [1240., 936.]);
        assert_eq!(scaled_size(1920, 1040, 144), [1152., 624.]);
        assert_eq!(scaled_size(3840, 2000, 192), [1240., 900.]);
    }
}
