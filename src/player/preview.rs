//! Only the two adjacent local clips need a first frame. A single worker owns
//! the decoder process; a new selection replaces pending work and cancels the
//! current extraction without waiting for a process or file on the UI thread.
use crate::model::{AlbumPage, Task};
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use rusqlite::{params, Connection, OpenFlags};
use std::{
    fs::Metadata,
    io::{Cursor, Read, Seek},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const STABLE: Duration = Duration::from_millis(150);
const LIMIT: Duration = Duration::from_secs(3);
const SIDE: u32 = 1080;

struct Clip {
    id: i64,
    path: PathBuf,
    bytes: u64,
    first_page: Option<AlbumPage>,
    aspect: Option<(u32, u32)>,
}

struct Batch {
    revision: u64,
    due: Instant,
    clips: Vec<Clip>,
}

struct Preview<T> {
    id: i64,
    frame: T,
    background: T,
}

#[derive(Default)]
struct State {
    closed: bool,
    batch: Option<Batch>,
    outstanding: usize,
    ready: Vec<Preview<ColorImage>>,
}

#[derive(Default)]
struct Worker {
    revision: AtomicU64,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
pub(super) struct Previews {
    worker: Option<Arc<Worker>>,
    textures: Vec<Preview<TextureHandle>>,
}

impl Previews {
    pub(super) fn prepare(&mut self, next: Option<&Task>, previous: Option<&Task>) {
        self.textures.clear();
        let mut clips = Vec::<Clip>::with_capacity(2);
        for task in [next, previous].into_iter().flatten() {
            let Some(path) = task.path.as_ref() else {
                continue;
            };
            if clips.iter().any(|clip| clip.id == task.id) {
                continue;
            }
            let first_page = if task.album {
                let Some(page) = task.pages.first() else {
                    continue;
                };
                Some(page.clone())
            } else if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
            {
                None
            } else {
                continue;
            };
            clips.push(Clip {
                id: task.id,
                path: path.clone(),
                bytes: task.bytes,
                first_page,
                aspect: task
                    .resolution
                    .split_once(['×', 'x', 'X'])
                    .and_then(|(w, h)| {
                        let size = (
                            w.trim().parse::<u16>().ok()? as u32,
                            h.trim().parse::<u16>().ok()? as u32,
                        );
                        (size.0 > 0 && size.1 > 0).then_some(size)
                    }),
            });
        }
        if self.worker.is_none() && !clips.is_empty() {
            let worker = Arc::new(Worker::default());
            let decoder = worker.clone();
            if thread::Builder::new()
                .name("neighbor-preview".into())
                .spawn(move || {
                    let Some(root) = std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(Path::to_owned))
                    else {
                        return;
                    };
                    decoder.run(&root, &root.join("ffmpeg.exe"));
                })
                .is_ok()
            {
                self.worker = Some(worker);
            }
        }
        let Some(worker) = &self.worker else { return };
        let revision = worker
            .revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let mut state = worker.state.lock().unwrap();
        state.ready.clear();
        state.outstanding = clips.len();
        state.batch = (!clips.is_empty()).then(|| Batch {
            revision,
            due: Instant::now() + STABLE,
            clips,
        });
        worker.wake.notify_one();
    }

    pub(super) fn texture(&mut self, ctx: &Context, id: i64) -> Option<TextureHandle> {
        let (image, pending) = {
            let mut state = self.worker.as_ref()?.state.lock().ok()?;
            let frame = state
                .ready
                .iter()
                .position(|item| item.id == id)
                .map(|i| state.ready.swap_remove(i));
            (frame, state.outstanding != 0)
        };
        if pending {
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        if let Some(image) = image {
            // Don't update an existing handle in place. A transition may
            // still be painting the old cached cover while the first frame arrives.
            let frame = ctx.load_texture(
                format!("adjacent-frame-{id}"),
                image.frame,
                TextureOptions::LINEAR,
            );
            let background = ctx.load_texture(
                format!("adjacent-bg-{id}"),
                image.background,
                TextureOptions::LINEAR,
            );
            self.textures.retain(|item| item.id != id);
            self.textures.push(Preview {
                id,
                frame,
                background,
            });
        }
        self.textures
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.frame.clone())
    }

    pub(super) fn background(&self, id: i64) -> Option<TextureHandle> {
        self.textures
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.background.clone())
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.revision.fetch_add(1, Ordering::Relaxed);
            worker.state.lock().unwrap().closed = true;
            worker.wake.notify_one();
        }
    }
}

impl Worker {
    fn next(&self) -> Option<Batch> {
        let mut state = self.state.lock().ok()?;
        while !state.closed {
            if let Some(batch) = state.batch.take() {
                return Some(batch);
            }
            state = self.wake.wait(state).ok()?;
        }
        None
    }

    fn run(&self, root: &Path, ffmpeg: &Path) {
        while let Some(batch) = self.next() {
            let cancelled = || self.revision.load(Ordering::Relaxed) != batch.revision;
            let has_decoder = plain(ffmpeg).is_some_and(|m| m.is_file());
            // Read both covers immediately. If selection stabilizes, upgrade
            // both to the full, uncropped video frames on the same worker.
            for decode in [false, true] {
                if cancelled() || (decode && !has_decoder) {
                    break;
                }
                if decode {
                    let delay = batch.due.saturating_duration_since(Instant::now());
                    let state = self.state.lock().unwrap();
                    drop(
                        self.wake
                            .wait_timeout_while(state, delay, |_| !cancelled())
                            .unwrap(),
                    );
                }
                for clip in &batch.clips {
                    if cancelled() {
                        break;
                    }
                    let image =
                        load(root, decode.then_some(ffmpeg), clip, &cancelled).map(|frame| {
                            let background = super::blurred_backdrop(&frame);
                            Preview {
                                id: clip.id,
                                frame,
                                background,
                            }
                        });
                    let mut state = self.state.lock().unwrap();
                    if cancelled() {
                        break;
                    }
                    if let Some(item) = image {
                        state.ready.retain(|old| old.id != clip.id);
                        state.ready.push(item);
                    }
                    if decode || !has_decoder {
                        state.outstanding -= 1;
                    }
                }
            }
        }
    }
}

fn plain(path: &Path) -> Option<Metadata> {
    let m = path.symlink_metadata().ok()?;
    if m.is_symlink() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    Some(m)
}

fn version(clip: &Clip) -> Option<String> {
    let m = plain(&clip.path)?;
    if clip.first_page.is_some() {
        if !m.is_dir() {
            return None;
        }
    } else if !m.is_file() || m.len() == 0 || (clip.bytes != 0 && clip.bytes != m.len()) {
        return None;
    }
    let ns = m
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{ns}:{}", m.len()))
}

fn load(
    root: &Path,
    ffmpeg: Option<&Path>,
    clip: &Clip,
    cancelled: &impl Fn() -> bool,
) -> Option<ColorImage> {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let Some(Component::Prefix(drive)) = root.components().next() else {
            return None;
        };
        if !matches!(drive.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
    }
    let relative = clip.path.strip_prefix(root).ok()?;
    let mut parts = relative.components();
    if !matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(Component::Normal(_)), Some(Component::Normal(_)), None)
    ) || relative.to_str()?.contains(':')
        || !plain(root)?.is_dir()
        || !plain(clip.path.parent()?)?.is_dir()
    {
        return None;
    }
    let stamp = version(clip)?;
    if cancelled() {
        return None;
    }
    let path = match &clip.first_page {
        Some(page) => page.checked_path(&clip.path)?,
        None => clip.path.clone(),
    };
    let frame = match (&clip.first_page, ffmpeg) {
        // Decode a still once in the first pass even without an FFmpeg runtime.
        (Some(page), _) if !page.motion() => {
            if ffmpeg.is_some() {
                return None;
            }
            still_frame(&path, SIDE)
        }
        (_, Some(program)) => first_frame(program, &path, cancelled),
        (_, None) => cached(root, relative.to_str()?, &stamp, clip.aspect),
    }?;
    if cancelled() || version(clip)? != stamp {
        return None;
    }
    Some(frame)
}

/// Decode on a worker, respecting the downloader's image size limits and EXIF rotation.
pub(super) fn still_frame(path: &Path, side: u32) -> Option<ColorImage> {
    let meta = plain(path)?;
    if !meta.is_file() || meta.len() > 96 << 20 || side == 0 {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(192 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !(1..=40_000_000).contains(&(u64::from(w) * u64::from(h)))
        || decoder.total_bytes() > 192 << 20
    {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    if w.max(h) > side {
        image = image.resize(side, side, image::imageops::FilterType::Triangle);
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.into_rgba8().as_raw(),
    ))
}

fn decode(bytes: &[u8], side: u32, aspect: Option<(u32, u32)>) -> Option<ColorImage> {
    let mut input = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(16 << 20);
    input.limits(limits);
    let mut image = input.decode().ok()?.into_rgba8();
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    // Library thumbnails surround the fitted frame with blurred bars. Strip
    // those bars so upgrading the cover won't resize the video mid-gesture.
    if let Some((w, h)) = aspect {
        let n = image.width();
        if n == image.height() && w != h {
            let long = w.max(h);
            let dim = |v: u32| ((v * n + long / 2) / long).max(1);
            let (width, height) = (dim(w), dim(h));
            image =
                image::imageops::crop_imm(&image, (n - width) / 2, (n - height) / 2, width, height)
                    .to_image();
        }
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        &image,
    ))
}

fn cached(
    root: &Path,
    relative: &str,
    stamp: &str,
    aspect: Option<(u32, u32)>,
) -> Option<ColorImage> {
    let path = root.join("下载记录.sqlite3");
    if !plain(&path)?.is_file() {
        return None;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(Duration::from_millis(40)).ok()?;
    db.execute_batch("PRAGMA trusted_schema=OFF").ok()?;
    let bytes:Vec<u8>=db.query_row(
      "SELECT image FROM covers WHERE path IN (?1,?2) AND stamp=?3 AND length(image) BETWEEN 1 AND 2097152 LIMIT 1",
      params![relative,relative.replace('\\',"/"),stamp],|row|row.get(0)).ok()?;
    decode(&bytes, 480, aspect)
}

fn first_frame(ffmpeg: &Path, path: &Path, cancelled: &impl Fn() -> bool) -> Option<ColorImage> {
    if !ffmpeg.is_absolute() || !plain(ffmpeg)?.is_file() || cancelled() {
        return None;
    }
    let mut command = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // A private auto-deleted handle avoids a blocked pipe and a second reader thread.
    let mut output = tempfile::tempfile().ok()?;
    let scale=format!("scale=w='min({SIDE},iw)':h='min({SIDE},ih)':force_original_aspect_ratio=decrease:reset_sar=1");
    let mut child = command
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &scale,
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-c:v",
            "png",
            "-pix_fmt",
            "rgb24",
            "-compression_level",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() && !cancelled() => break,
            Ok(Some(_)) => return None,
            Ok(None) if !cancelled() && start.elapsed() < LIMIT => {
                thread::sleep(Duration::from_millis(12))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    output.rewind().ok()?;
    let mut data = Vec::new();
    output.take(4 << 20).read_to_end(&mut data).ok()?;
    decode(&data, SIDE, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn latest_pair_only_and_cancel_on_clear() {
        let mut previews = Previews {
            worker: Some(Arc::default()),
            textures: vec![],
        };
        let task = |id| Task {
            id,
            path: Some(PathBuf::from(format!("{id}.mp4"))),
            ..Default::default()
        };
        previews.prepare(Some(&task(1)), Some(&task(1)));
        let worker = previews.worker.as_ref().unwrap().clone();
        assert_eq!(worker.state.lock().unwrap().outstanding, 1);
        previews.prepare(Some(&task(3)), Some(&task(4)));
        {
            let state = worker.state.lock().unwrap();
            let batch = state.batch.as_ref().unwrap();
            assert_eq!(
                batch.clips.iter().map(|clip| clip.id).collect::<Vec<_>>(),
                [3, 4]
            );
            assert_eq!(state.outstanding, 2);
        }
        previews.prepare(None, None);
        assert!(worker.state.lock().unwrap().batch.is_none());
        drop(previews);
        assert!(worker.state.lock().unwrap().closed);
    }

    #[test]
    fn neighboring_album_loads_its_first_still_without_ffmpeg() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let album = root.join("作者").join("图文");
        fs::create_dir_all(&album).unwrap();
        let path = album.join("1.png");
        image::RgbImage::new(150, 300).save(&path).unwrap();
        let task = Task {
            id: 1,
            path: Some(album),
            album: true,
            pages: vec![AlbumPage {
                name: "1.png".into(),
                bytes: path.metadata().unwrap().len(),
            }],
            ..Default::default()
        };
        let worker = Arc::new(Worker::default());
        let mut previews = Previews {
            worker: Some(worker.clone()),
            textures: vec![],
        };
        previews.prepare(Some(&task), None);
        let batch = worker.state.lock().unwrap().batch.take().unwrap();
        let clip = &batch.clips[0];
        assert_eq!(load(root, None, clip, &|| false).unwrap().size, [150, 300]);
        assert_eq!(still_frame(&path, 100).unwrap().size, [50, 100]);
        fs::write(path, b"oops").unwrap();
        assert!(load(root, None, clip, &|| false).is_none());
    }

    #[test]
    fn cached_fallback_validates_path_size_and_stamp() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let folder = root.join("作者");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("视频.mp4");
        fs::write(&path, b"sample").unwrap();
        let mut clip = Clip {
            id: 1,
            path,
            bytes: 6,
            first_page: None,
            aspect: Some((720, 1280)),
        };
        let db = Connection::open(root.join("下载记录.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE covers(path TEXT PRIMARY KEY,stamp TEXT,image BLOB)")
            .unwrap();
        let mut output = Cursor::new(Vec::new());
        image::RgbImage::new(48, 48)
            .write_to(&mut output, image::ImageFormat::Png)
            .unwrap();
        db.execute(
            "INSERT INTO covers VALUES('作者/视频.mp4',?1,?2)",
            params![version(&clip).unwrap(), output.into_inner()],
        )
        .unwrap();
        assert_eq!(load(root, None, &clip, &|| false).unwrap().size, [27, 48]);
        assert!(load(root, None, &clip, &|| true).is_none());
        clip.bytes = 7;
        assert!(load(root, None, &clip, &|| false).is_none());
        clip.bytes = 6;
        db.execute("UPDATE covers SET stamp='expired'", []).unwrap();
        assert!(load(root, None, &clip, &|| false).is_none());
        fs::rename(&clip.path, root.join("moved.mp4")).unwrap();
        assert!(load(root, None, &clip, &|| false).is_none());
    }

    #[test]
    fn missing_decoder_and_clip_return_without_waiting_for_a_frame() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        let parent = root.join("作者");
        fs::create_dir(&parent).unwrap();
        let worker = Arc::new(Worker::default());
        let mut previews = Previews {
            worker: Some(worker.clone()),
            textures: vec![],
        };
        let thread = thread::spawn(move || worker.run(&root, &root.join("missing-ffmpeg.exe")));
        let task = Task {
            id: 1,
            path: Some(parent.join("missing.mp4")),
            bytes: 7,
            ..Default::default()
        };
        previews.prepare(Some(&task), None);
        let ctx = Context::default();
        assert!(previews.texture(&ctx, 1).is_none());
        assert!(previews.background(1).is_none());
        let start = Instant::now();
        while previews
            .worker
            .as_ref()
            .unwrap()
            .state
            .lock()
            .unwrap()
            .outstanding
            > 0
        {
            assert!(start.elapsed() < Duration::from_secs(1));
            thread::sleep(Duration::from_millis(5));
        }
        drop(previews);
        thread.join().unwrap();
    }

    #[test]
    fn upgraded_frame_does_not_change_handles_in_a_transition() {
        let ctx = Context::default();
        let worker = Arc::new(Worker::default());
        let mut previews = Previews {
            worker: Some(worker.clone()),
            textures: vec![],
        };
        let mut items = Vec::new();
        for size in [[48, 48], [90, 160]] {
            let frame = ColorImage::new(size, egui::Color32::RED);
            let background = super::super::blurred_backdrop(&frame);
            worker.state.lock().unwrap().ready.push(Preview {
                id: 1,
                frame,
                background,
            });
            let handle = previews.texture(&ctx, 1).unwrap();
            let bg = previews.background(1).unwrap();
            assert_eq!(bg.size(), [40, 40]);
            items.push((handle, bg));
        }
        assert_eq!(items[0].0.size(), [48, 48]);
        assert_eq!(items[1].0.size(), [90, 160]);
        assert_ne!(items[0].0.id(), items[1].0.id());
        assert_ne!(items[0].1.id(), items[1].1.id());
    }

    #[test]
    #[ignore = "Requires TEST_PREVIEW_FFMPEG and a synthetic portrait TEST_VIDEO"]
    fn adjacent_local_first_frames_preserve_display_ratio() {
        let ffmpeg = PathBuf::from(std::env::var_os("TEST_PREVIEW_FFMPEG").unwrap());
        let sample = PathBuf::from(std::env::var_os("TEST_VIDEO").unwrap());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        let folder = root.join("作者");
        fs::create_dir(&folder).unwrap();
        let task = |id| {
            let path = folder.join(format!("{id}.mp4"));
            let bytes = fs::copy(&sample, &path).unwrap();
            Task {
                id,
                bytes,
                path: Some(path),
                ..Default::default()
            }
        };
        let (a, mut b) = (task(1), task(2));
        let album = folder.join("图集");
        fs::create_dir(&album).unwrap();
        fs::rename(b.path.take().unwrap(), album.join("1.mp4")).unwrap();
        b.path = Some(album);
        b.album = true;
        b.pages.push(AlbumPage {
            name: "1.mp4".into(),
            bytes: b.bytes,
        });
        let worker = Arc::new(Worker::default());
        let mut previews = Previews {
            worker: Some(worker.clone()),
            textures: vec![],
        };
        let handle = thread::spawn(move || worker.run(&root, &ffmpeg));
        let start = Instant::now();
        previews.prepare(Some(&a), Some(&b));
        let ctx = Context::default();
        while previews.textures.len() < 2 {
            for id in [1, 2] {
                if let Some(frame) = previews.texture(&ctx, id) {
                    let [w, h] = frame.size();
                    assert_eq!(h, SIDE as usize);
                    assert!((w as f32 / h as f32 - 9. / 16.).abs() < 0.002);
                    assert_eq!(previews.background(id).unwrap().size(), [40, 40]);
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "timeout waiting for adjacent videos"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(start.elapsed() >= STABLE);
        drop(previews);
        handle.join().unwrap();
    }
}
