//! Only index direct children of an author directory. Never follow Windows junctions.
use crate::model::{AlbumPage, Task};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::path::{Path, PathBuf};

pub(super) const BGM: &str = "BGM.m4a";

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('0')
        && id.len() <= 25
        && id.bytes().all(|b| b.is_ascii_digit())
}

fn illegal(c: char) -> bool {
    c.is_control() || r#"<>:"/\|?*"#.contains(c)
}

fn reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    ["CON", "AUX", "PRN", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(*p)
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        })
}

pub(super) fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.ends_with([' ', '.']) && !name.chars().any(illegal) && !reserved(name)
}

pub(super) fn nickname(name: &str) -> String {
    let mut base = String::new();
    let mut units = 0;
    for c in name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !illegal(*c))
    {
        units += c.len_utf16();
        if units > 48 {
            break;
        }
        base.push(c);
    }
    let base = base.trim_matches([' ', '.']);
    if base.is_empty() {
        "未知作者".to_owned()
    } else if reserved(base) {
        format!("_{base}")
    } else {
        base.to_owned()
    }
}

pub(super) fn relative(root: &Path, path: &Path) -> Result<String> {
    let raw = path
        .strip_prefix(root)?
        .to_str()
        .context("文件路径包含无效字符")?;
    ensure!(
        path_from(root, raw) == Some(path.to_owned()),
        "保存位置无效"
    );
    Ok(raw.to_owned())
}

pub(super) fn path_from(root: &Path, raw: &str) -> Option<PathBuf> {
    let mut names = raw.split(['/', '\\']);
    let folder = names.next()?;
    let file = names.next()?;
    if !plain_name(folder) || !plain_name(file) || names.next().is_some() {
        return None;
    }
    let parent = root.join(folder);
    let full = parent.join(file);
    // An absent file remains visible as a missing task. An unsafe path is never clickable.
    if !plain_or_missing(&parent, true) || !plain_or_missing(&full, false) {
        return None;
    }
    Some(full)
}

pub(super) fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn plain_or_missing(path: &Path, directory: bool) -> bool {
    match path.symlink_metadata() {
        Ok(m) => !linked(&m) && (!directory || m.is_dir()),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

pub(super) fn plain(path: &Path) -> Result<Metadata> {
    let m = path.symlink_metadata()?;
    ensure!(!linked(&m), "目录包含链接或重定向，已跳过操作");
    Ok(m)
}

pub(super) fn plain_dir(path: &Path) -> Result<()> {
    ensure!(plain(path)?.is_dir(), "作者路径已被占用");
    Ok(())
}

pub(super) fn ensure_dir(path: &Path) -> Result<()> {
    if !present(path)? {
        fs::create_dir(path)?;
    }
    plain_dir(path)
}

pub(super) fn no_replace(from: &Path, to: &Path) -> Result<()> {
    ensure!(!present(to)?, "目标位置已被占用");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
        }
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let a = wide(from);
        let b = wide(to);
        // std::fs::rename uses MOVEFILE_REPLACE_EXISTING on Windows.
        if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(windows))]
    fs::rename(from, to)?;
    Ok(())
}

pub(super) fn entry_name(path: &Path) -> Result<&str> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("路径无效")?;
    ensure!(plain_name(name), "文件名无效");
    Ok(name)
}

pub(super) fn file_identity(path: &Path) -> Result<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandle(file: *mut std::ffi::c_void, out: *mut u32) -> i32;
        }
        let file = File::open(path)?;
        // BY_HANDLE_FILE_INFORMATION consists of 13 DWORDs, including the FILETIMEs.
        let mut info = [0u32; 13];
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(info[10] == 1, "文件有多个硬链接，已跳过操作");
        Ok((info[7] as u64, ((info[11] as u64) << 32) | info[12] as u64))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = plain(path)?;
        ensure!(m.nlink() == 1, "文件有多个硬链接");
        Ok((m.dev(), m.ino()))
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct Snapshot {
    pub sizes: Value,
    identities: BTreeMap<String, FileId>,
}

type FileId = (u64, u64, std::time::SystemTime);

fn inspect_file(path: &Path) -> Result<(u64, FileId)> {
    let m = plain(path)?;
    ensure!(m.is_file() && m.len() > 0, "文件不完整");
    let (volume, id) = file_identity(path)?;
    Ok((m.len(), (volume, id, m.modified()?)))
}

impl Snapshot {
    pub(super) fn add_bgm(&mut self, staged: &Path) -> Result<()> {
        let (len, id) = inspect_file(staged)?;
        self.sizes[BGM] = Value::from(len);
        self.identities.insert(BGM.into(), id);
        Ok(())
    }

    pub(super) fn same_bgm(&self, path: &Path) -> bool {
        inspect_file(path)
            .is_ok_and(|(len, id)| self.sizes[BGM] == len && self.identities.get(BGM) == Some(&id))
    }
}

pub(super) fn snapshot(path: &Path) -> Result<Snapshot> {
    plain_dir(path.parent().context("作品没有父目录")?)?;
    let meta = plain(path)?;
    let mut identities = BTreeMap::new();
    let mut inspect = |p: &Path| -> Result<u64> {
        let (len, id) = inspect_file(p)?;
        identities.insert(entry_name(p)?.to_owned(), id);
        Ok(len)
    };
    let sizes = if meta.is_dir() {
        let mut sizes = serde_json::Map::new();
        for item in fs::read_dir(path)? {
            let file = item?.path();
            sizes.insert(entry_name(&file)?.to_owned(), Value::from(inspect(&file)?));
        }
        ensure!(!sizes.is_empty(), "图集为空");
        Value::Object(sizes)
    } else {
        ensure!(
            entry_name(path)?.to_ascii_lowercase().ends_with(".mp4"),
            "作品文件扩展名无效"
        );
        Value::from(inspect(path)?)
    };
    Ok(Snapshot { sizes, identities })
}

pub(super) fn verify(path: &Path, expected: &Value) -> Result<Snapshot> {
    let found = snapshot(path)?;
    ensure!(
        found.sizes == *expected,
        "文件与下载记录不一致，请检查文件大小和图集内容"
    );
    Ok(found)
}

pub(super) fn bytes(sizes: &Value) -> u64 {
    if let Some(n) = sizes.as_u64() {
        return n;
    }
    sizes
        .as_object()
        .map(|m| {
            m.values()
                .filter_map(Value::as_u64)
                .fold(0u64, u64::saturating_add)
        })
        .unwrap_or(0)
}

fn page_name(name: &str) -> bool {
    plain_name(name)
        && Path::new(name)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "mp4" | "jpg" | "jpeg" | "mpo" | "png" | "webp" | "gif"
                )
            })
}

/// Use the recorded filenames so missing pages retain their positions and
/// unrelated files added to the directory never become part of the album.
pub(super) fn album_pages(sizes: &Value) -> Vec<AlbumPage> {
    let Some(files) = sizes.as_object() else {
        return vec![];
    };
    let mut pages: Vec<_> = files
        .iter()
        .filter(|(name, _)| page_name(name))
        .filter_map(|(name, n)| {
            Some(AlbumPage {
                name: name.clone(),
                bytes: n.as_u64().filter(|&n| n > 0)?,
            })
        })
        .collect();
    // The legacy database may have unpadded numbers. Keep filename order for ties.
    pages.sort_by_key(|page| {
        let digits = page.name.bytes().take_while(u8::is_ascii_digit).count();
        page.name[..digits].parse::<u64>().unwrap_or(u64::MAX)
    });
    pages
}

fn checked_album_file(album: &Path, name: &str, bytes: u64) -> Option<PathBuf> {
    if bytes == 0 {
        return None;
    }
    plain_dir(album.parent()?).ok()?;
    plain_dir(album).ok()?;
    let path = album.join(name);
    let (len, _) = inspect_file(&path).ok()?;
    (len == bytes).then_some(path)
}

impl AlbumPage {
    /// Recheck the parent directories and this file just before opening it.
    pub fn checked_path(&self, album: &Path) -> Option<PathBuf> {
        if !page_name(&self.name) {
            return None;
        }
        checked_album_file(album, &self.name, self.bytes)
    }
}

impl Task {
    pub fn page_path(&self, index: usize) -> Option<PathBuf> {
        if !self.album {
            return None;
        }
        self.pages.get(index)?.checked_path(self.path.as_deref()?)
    }

    pub fn bgm_path(&self) -> Option<PathBuf> {
        if !self.album {
            return None;
        }
        checked_album_file(self.path.as_deref()?, BGM, self.bgm_bytes)
    }
}

/// Compatible with the previous app's exclusive .dy-*.lock files.
pub(super) struct Reservation {
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn reserve(root: &Path, id: &str, author: bool) -> Result<Reservation> {
    if !valid_id(id) {
        bail!("无效的作品或作者编号");
    }
    let kind = if author { "author-" } else { "" };
    let path = root.join(format!(".dy-{kind}{id}.lock"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0400_0000).share_mode(0); // FILE_FLAG_DELETE_ON_CLOSE
    }
    let file = options
        .open(&path)
        .context("作者目录或作品正忙，稍后重试")?;
    Ok(Reservation {
        _file: file,
        #[cfg(not(windows))]
        path,
    })
}
