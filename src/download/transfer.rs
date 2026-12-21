//! Transfer into an adjacent temporary directory, then publish without replacing siblings.
use super::{
    animation, check, client, links,
    variants::{self, Stream},
    Info,
};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{ACCEPT_ENCODING, CONTENT_RANGE, LOCATION, RANGE, REFERER, USER_AGENT},
};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::{MoveFileW, FILE_ATTRIBUTE_REPARSE_POINT};

type Report<'a> = dyn Fn(&str, f32) + 'a;

mod bgm;
pub use bgm::save_bgm;

pub fn fetch_image(raw: &str) -> Result<Vec<u8>> {
    ensure!(links::image_url(raw), "非官方图片地址");
    let response = client(9)?
        .get(raw)
        .header(REFERER, "https://www.douyin.com/")
        .send()
        .context("获取图片失败")?;
    let data = read_image(
        response,
        8 * 1024 * 1024,
        &AtomicBool::new(false),
        &|_, _| {},
    )?;
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(&data))
        .with_guessed_format()?
        .into_dimensions()?;
    ensure!(u64::from(w) * u64::from(h) <= 24_000_000, "图片尺寸超限");
    Ok(data)
}

fn read_image(
    mut response: Response,
    max: usize,
    cancel: &AtomicBool,
    report: &Report,
) -> Result<Vec<u8>> {
    ensure!(
        response.status().as_u16() == 200,
        "获取图片失败 (HTTP {})",
        response.status().as_u16()
    );
    let size = response.content_length().unwrap_or(0);
    ensure!(size <= max as u64, "图片文件过大");
    let mut bytes = Vec::new();
    let mut block = vec![0u8; 131072];
    let mut last = Instant::now();
    loop {
        check(cancel)?;
        let n = response.read(&mut block).context("图片下载中断")?;
        if n == 0 {
            break;
        }
        ensure!(bytes.len() + n <= max, "图片文件过大");
        bytes.extend_from_slice(&block[..n]);
        if size != 0 && last.elapsed() >= Duration::from_millis(160) {
            report("图片", (0.9 * bytes.len() as f32 / size as f32).min(0.9));
            last = Instant::now()
        }
    }
    ensure!(
        !bytes.is_empty() && (size == 0 || size == bytes.len() as u64),
        "图片文件不完整"
    );
    image::guess_format(&bytes).context("未收到有效图片")?;
    Ok(bytes)
}

struct Transfer<'a> {
    http: Client,
    info: &'a Info,
    ffmpeg: &'a Path,
    cancel: &'a AtomicBool,
}
impl Transfer<'_> {
    fn request(&self, url: &str) -> RequestBuilder {
        let mut req = self
            .http
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .header(REFERER, &self.info.referer);
        if !self.info.user_agent.is_empty() {
            req = req.header(USER_AGENT, &self.info.user_agent);
        }
        req
    }
    fn media_response(
        &self,
        url: &str,
        offset: Option<u64>,
        allowed: fn(&str) -> bool,
    ) -> Result<Response> {
        let mut u = url.to_owned();
        for _ in 0..4 {
            check(self.cancel)?;
            ensure!(allowed(&u), "无效的媒体源");
            let mut request = self.request(&u);
            if let Some(offset) = offset {
                request = request.header(RANGE, format!("bytes={offset}-"));
            }
            let response = request.send().context("媒体连接失败")?;
            if !response.status().is_redirection() {
                return Ok(response);
            }
            let next = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .context("媒体源跳转无效")?;
            u = response
                .url()
                .join(next)
                .context("无效的媒体地址")?
                .to_string();
        }
        bail!("媒体源跳转次数过多")
    }

    fn fetch_video(&self, raw: &str, dest: &Path, label: &str, report: &Report) -> Result<()> {
        let mut total = None;
        let mut offset = 0u64;
        let mut header = Vec::new();
        let mut block = vec![0u8; 131072];
        let mut attempt = 0;
        let mut last = Instant::now();
        loop {
            check(self.cancel)?;
            let result = (|| -> Result<bool> {
                let mut response =
                    self.media_response(raw, Some(offset), |u| variants::source(u).is_some())?;
                let expected = match response.status().as_u16() {
                    200 => {
                        offset = 0;
                        header.clear();
                        total = response.content_length();
                        total
                    }
                    206 => {
                        let range = response
                            .headers()
                            .get(CONTENT_RANGE)
                            .and_then(|h| h.to_str().ok())
                            .unwrap_or_default();
                        let (end, size) =
                            content_range(range, offset, total).context("媒体分段范围无效")?;
                        total = Some(size);
                        Some(end)
                    }
                    code if matches!(code, 408 | 429 | 500 | 502 | 503 | 504) => {
                        bail!("媒体下载中断 (HTTP {code})")
                    }
                    code => bail!("媒体地址不可用 (HTTP {code})"),
                };
                let before = offset;
                let mut output = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(offset > 0)
                    .truncate(offset == 0)
                    .open(dest)
                    .context("无法创建下载临时文件")?;
                loop {
                    check(self.cancel)?;
                    let n = response.read(&mut block).context("媒体下载中断")?;
                    if n == 0 {
                        break;
                    }
                    if header.len() < 8 {
                        header.extend_from_slice(&block[..n.min(8 - header.len())]);
                        ensure!(
                            header.len() < 8 || &header[4..8] == b"ftyp",
                            "媒体源未返回有效的 MP4"
                        );
                    }
                    ensure!(
                        expected.is_none_or(|end| offset + n as u64 <= end),
                        "媒体文件与分段大小不符"
                    );
                    output
                        .write_all(&block[..n])
                        .context("写入失败，请检查磁盘空间")?;
                    offset += n as u64;
                    if offset == n as u64
                        || last.elapsed() >= Duration::from_millis(130)
                        || total == Some(offset)
                    {
                        let mut msg = format!("{label}   {:.1} MB", offset as f64 / 1048576.);
                        if let Some(size) = total {
                            msg.push_str(&format!(" / {:.1} MB", size as f64 / 1048576.));
                        }
                        report(
                            &msg,
                            total.map_or(-1., |bytes| offset as f32 / bytes as f32),
                        );
                        last = Instant::now();
                    }
                }
                ensure!(
                    offset > before && expected.is_none_or(|end| end == offset),
                    "媒体下载中断"
                );
                if total.is_none_or(|size| offset == size) {
                    ensure!(header.len() == 8, "媒体文件不完整");
                    return Ok(true);
                }
                Ok(false)
            })();
            match result {
                Ok(true) => return Ok(()),
                Ok(false) => continue,
                Err(err) => {
                    check(self.cancel)?;
                    attempt += 1;
                    if attempt > 2
                        || !err.chain().any(|e| e.is::<reqwest::Error>())
                            && !err.to_string().starts_with("媒体下载中断")
                    {
                        return Err(err);
                    }
                    report(&format!("{label}中断，正在重试 {attempt}/2"), -1.);
                    for _ in 0..attempt * 8 {
                        check(self.cancel)?;
                        thread::sleep(Duration::from_millis(100))
                    }
                }
            }
        }
    }

    fn mirrors(
        &self,
        urls: &[String],
        dest: &Path,
        label: &str,
        start: f32,
        end: f32,
        report: &Report,
    ) -> Result<()> {
        let mut error = anyhow::anyhow!("未找到{label}下载地址");
        for (i, url) in urls.iter().take(3).enumerate() {
            check(self.cancel)?;
            if i > 0 {
                report(&format!("切换备用{label}源 {i}"), start)
            }
            match self.fetch_video(url, dest, label, &|message, f| {
                report(
                    message,
                    if f < 0. {
                        -1.
                    } else {
                        start + (end - start) * f
                    },
                )
            }) {
                Ok(()) => return Ok(()),
                Err(e) => error = e,
            }
        }
        Err(error)
    }

    fn stream(&self, stream: &Stream, tmp: &Path, report: &Report) -> Result<PathBuf> {
        let video = tmp.join("video.mp4");
        let audio = tmp.join("audio.mp4");
        let merged = tmp.join("merged.mp4");
        self.mirrors(
            &stream.urls,
            &video,
            "视频",
            0.,
            if stream.audio.is_empty() { 0.99 } else { 0.83 },
            report,
        )?;
        if stream.audio.is_empty() {
            return Ok(video);
        }
        self.mirrors(&stream.audio, &audio, "音频", 0.83, 0.97, report)?;
        check(self.cancel)?;
        report("正在无损合并音视频", 0.98);
        let mut cmd = ffmpeg(self.ffmpeg)?;
        for track in [video, audio] {
            cmd.args(["-protocol_whitelist", "file", "-f", "mov", "-i"])
                .arg(track);
        }
        cmd.args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
        ])
        .arg(&merged);
        run(&mut cmd, self.cancel).context("音视频合并失败")?;
        ensure!(merged.metadata()?.len() > 0, "音视频合并没有生成文件");
        Ok(merged)
    }

    fn album(&self, folder: &Path, author: &str, report: &Report) -> Result<PathBuf> {
        let n = self.info.slides.len();
        let limit = 230usize.saturating_sub(
            folder.as_os_str().encode_wide().count() + author.encode_utf16().count() + 14,
        ) / 2;
        ensure!(limit >= 5, "图文保存路径过长");
        let title = clean_name(&self.info.title, &self.info.id, limit);
        let tmp = tempfile::Builder::new().prefix(".dy-").tempdir_in(folder)?;
        let stage = tmp.path().join("album");
        fs::create_dir(&stage)?;
        for (i, slide) in self.info.slides.iter().enumerate() {
            let index = i + 1;
            let name = format!(
                "{index:0width$} {title} - {author}",
                width = n.to_string().len().max(2)
            );
            let part = |msg: &str, ratio: f32| {
                report(
                    &format!("第 {index}/{n} 项   {msg}"),
                    (i as f32 + ratio.max(0.)) / n as f32,
                )
            };
            part(
                if slide.motion {
                    "实况视频"
                } else {
                    "图片"
                },
                0.,
            );
            if slide.motion {
                self.mirrors(
                    &slide.urls,
                    &stage.join(format!("{name}.mp4")),
                    "实况视频",
                    0.,
                    1.,
                    &part,
                )?;
            } else {
                let mut result = Err(anyhow::anyhow!("未找到有效的图片地址"));
                for (j, url) in slide.urls.iter().take(3).enumerate() {
                    check(self.cancel)?;
                    if j != 0 {
                        part("切换备用图片源", 0.)
                    }
                    result = (|| -> Result<()> {
                        ensure!(links::image_url(url), "图片地址无效");
                        let response = self.request(url).send().context("图片连接失败")?;
                        let bytes = read_image(response, 96 * 1024 * 1024, self.cancel, &part)?;
                        part("处理图片", 0.90);
                        animation::write(&bytes, &stage, &name, self.ffmpeg, self.cancel)
                    })();
                    if result.is_ok() {
                        break;
                    }
                }
                result.with_context(|| format!("第 {index}/{n} 项图片保存失败"))?;
            }
        }
        if self.info.has_bgm() {
            report("正在保存图文背景音乐", 1.);
            if save_bgm(self.info, &stage, self.ffmpeg, self.cancel).is_err() {
                check(self.cancel)?;
                report("背景音乐暂时不可用，继续保存图文", 1.);
            }
        }
        check(self.cancel)?;
        publish(&stage, folder, &title, "")
    }
}

fn content_range(header: &str, offset: u64, previous: Option<u64>) -> Option<(u64, u64)> {
    let (range, size) = header.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = end.parse::<u64>().ok()?;
    let size = size.parse::<u64>().ok()?;
    (start == offset && start <= end && end < size && previous.is_none_or(|n| n == size))
        .then(|| (end + 1, size))
}

pub(super) fn ffmpeg(program: &Path) -> Result<Command> {
    ensure!(
        program.is_absolute() && program.is_file(),
        "找不到 ffmpeg.exe，请检查软件目录"
    );
    let mut cmd = Command::new(program);
    cmd.creation_flags(0x08000000)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-xerror"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}
pub(super) fn run(cmd: &mut Command, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let mut child = cmd.spawn().context("无法运行 FFmpeg")?;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "FFmpeg 处理失败");
            return Ok(());
        }
        if check(cancel).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("已取消")
        }
        thread::sleep(Duration::from_millis(90));
    }
}

fn clean_name(raw: &str, fallback: &str, limit: usize) -> String {
    for candidate in [raw, fallback, "未命名"] {
        let clean = candidate
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), "");
        let mut units = 0;
        let trimmed: String = clean
            .trim_matches(['.', ' '])
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= limit
            })
            .collect();
        let name = trimmed.trim_end_matches(['.', ' ']);
        if name.is_empty() {
            continue;
        }
        let base = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        if matches!(
            base.as_str(),
            "AUX" | "NUL" | "CON" | "PRN" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"]
            .iter()
            .filter_map(|p| base.strip_prefix(p))
            .any(|n| {
                n.chars().count() == 1
                    && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
            })
        {
            return format!("_{name}");
        }
        return name.into();
    }
    "_".into()
}

// Windows std::fs::rename can overwrite existing files. MoveFileW cannot, even between workers.
fn publish(source: &Path, folder: &Path, stem: &str, extension: &str) -> Result<PathBuf> {
    let wide = |s: &OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let src = wide(source.as_os_str());
    for index in 1..=100_000 {
        let suffix = if index == 1 {
            String::new()
        } else {
            format!(" ({index})")
        };
        let target = folder.join(format!("{stem}{suffix}{extension}"));
        if target.try_exists()? {
            continue;
        }
        let dst = wide(target.as_os_str());
        // SAFETY: both pointers refer to owned, NUL-terminated buffers for the duration of the call.
        if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } != 0 {
            return Ok(target);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists && !target.try_exists()? {
            return Err(error).context("发布下载文件失败");
        }
    }
    bail!("同名文件过多，无法分配文件名")
}

pub fn save(
    info: &Info,
    folder: &Path,
    ffmpeg: &Path,
    cancel: &AtomicBool,
    report: &Report,
) -> Result<PathBuf> {
    check(cancel)?;
    ensure!(
        folder.is_absolute()
            && folder.is_dir()
            && folder.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "作者目录无效或指向其他位置"
    );
    let job = Transfer {
        info,
        http: client(100)?,
        ffmpeg,
        cancel,
    };
    let author = clean_name(&info.author, "未知作者", 48);
    if !info.slides.is_empty() {
        let out = job.album(folder, &author, report)?;
        report("图文已保存", 1.);
        return Ok(out);
    }
    let limit = 242usize.saturating_sub(
        folder
            .join(format!(" - {author}.mp4"))
            .as_os_str()
            .encode_wide()
            .count(),
    );
    ensure!(limit >= 8, "视频保存路径过长");
    let stem = format!(
        "{} - {author}",
        clean_name(&info.title, &info.id, limit.min(140))
    );
    let mut error = anyhow::anyhow!("未找到视频源");
    for (i, stream) in info.streams.iter().enumerate() {
        check(cancel)?;
        let progress = |msg: &str, f: f32| {
            if stream.label.is_empty() {
                report(msg, f)
            } else {
                report(&format!("{}   ·   {msg}", stream.label), f)
            }
        };
        if i == 0 {
            progress("连接视频源", 0.)
        } else {
            progress(&format!("切换视频源 {}/{}", i + 1, info.streams.len()), 0.)
        }
        let tmp = tempfile::Builder::new()
            .prefix(".dy-")
            .tempdir_in(folder)
            .context("无法创建临时目录")?;
        match job.stream(stream, tmp.path(), &progress) {
            Ok(result) => {
                check(cancel)?;
                let out = publish(&result, folder, &stem, ".mp4")?;
                report("视频已保存", 1.);
                return Ok(out);
            }
            Err(e) => error = e,
        }
    }
    check(cancel)?;
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resumes_only_matching_ranges() {
        assert_eq!(
            content_range("bytes 50-99/100", 50, Some(100)),
            Some((100, 100))
        );
        for bad in [
            "bytes 0-99/100",
            "bytes 50-100/100",
            "bytes 50-90/91",
            "bytes 50-49/100",
            "bytes 50-99/*",
            "garbage",
        ] {
            assert_eq!(content_range(bad, 50, Some(100)), None)
        }
    }
    #[test]
    fn files_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("part");
        let existing = tmp.path().join("作品.mp4");
        fs::write(&existing, b"old").unwrap();
        fs::write(&src, b"new").unwrap();
        let out = publish(&src, tmp.path(), "作品", ".mp4").unwrap();
        assert_eq!(out.file_name().unwrap(), "作品 (2).mp4");
        assert_eq!(fs::read(existing).unwrap(), b"old");
        assert_eq!(fs::read(out).unwrap(), b"new");
        assert_eq!(clean_name("..CON.txt", "x", 20), "_CON.txt");
        assert_eq!(clean_name(" /\\<>:*?", "回退", 20), "回退");
        assert_eq!(clean_name("aa🥰", "x", 3), "aa");
    }
}
