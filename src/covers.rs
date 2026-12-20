//! Only the visible rows request textures. File access, SQLite and decoding all
//! stay on two worker threads, including the first lookup after a history search.
use douyin_saver_rust::model::Task;
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::{
    imageops::{self, FilterType::Triangle},
    DynamicImage, ImageDecoder, ImageReader, Limits, RgbaImage,
};
use rusqlite::{params, Connection, OpenFlags};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, Metadata},
    io::{Cursor, Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const SIDE: u32 = 480;
const CACHE: usize = 64;
const WORKERS: usize = 2;
const QUEUE: usize = 64;
const UPLOADS: usize = 3;

struct Request {
    path: PathBuf,
    generation: u64,
    bytes: u64,
    task_id: i64,
    pass: u64,
    ctx: Context,
}
#[derive(Default)]
struct Queue {
    stop: bool,
    waiting: VecDeque<Request>,
    active: HashSet<PathBuf>,
}
type Shared = Arc<(Mutex<Queue>, Condvar)>;
struct Entry {
    texture: Option<TextureHandle>,
    bytes: u64,
    touched: u64,
    created: Instant,
}
type Finished = (Request, Option<ColorImage>);

pub struct Covers {
    queue: Shared,
    results: Receiver<Finished>,
    entries: HashMap<PathBuf, Entry>,
    generation: u64,
    clock: u64,
    last_pass: Option<u64>,
}

impl Covers {
    pub fn new(root: &Path) -> Self {
        let queue = Shared::default();
        let (send, results) = mpsc::sync_channel(8);
        for i in 0..WORKERS {
            let (root, shared, out) = (root.to_owned(), queue.clone(), send.clone());
            let _ = thread::Builder::new()
                .name(format!("cover-{i}"))
                .spawn(move || worker(root, shared, out));
        }
        Self {
            queue,
            results,
            entries: HashMap::new(),
            generation: 0,
            clock: 0,
            last_pass: None,
        }
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
        let mut queue = self.queue.0.lock().unwrap();
        queue.waiting.clear();
        queue.active.clear();
        while self.results.try_recv().is_ok() {}
    }

    fn collect(&mut self, ctx: &Context, pass: u64) {
        if self.last_pass == Some(pass) {
            return;
        }
        self.last_pass = Some(pass);
        for _ in 0..UPLOADS {
            let Ok((job, image)) = self.results.try_recv() else {
                return;
            };
            if job.generation != self.generation {
                continue;
            }
            self.queue.0.lock().unwrap().active.remove(&job.path);
            if self.entries.len() >= CACHE {
                if let Some(old) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, item)| item.touched)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&old);
                }
            }
            let texture = image.map(|pixels| {
                ctx.load_texture(
                    format!("cover-{}", job.task_id),
                    pixels,
                    TextureOptions::LINEAR,
                )
            });
            self.entries.insert(
                job.path,
                Entry {
                    texture,
                    bytes: job.bytes,
                    touched: self.clock,
                    created: Instant::now(),
                },
            );
        }
        ctx.request_repaint();
    }

    pub fn texture(&mut self, ctx: &Context, task: &Task) -> Option<TextureHandle> {
        let pass = ctx.cumulative_pass_nr();
        self.collect(ctx, pass);
        if task.state != "done" {
            return None;
        }
        let path = task.path.as_ref()?;
        self.clock = self.clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(path) {
            if entry.bytes == task.bytes
                && (entry.texture.is_some() || entry.created.elapsed() < Duration::from_secs(8))
            {
                entry.touched = self.clock;
                return entry.texture.clone();
            }
        }
        // Discard pending requests left behind by fast scrolling. Give visible
        // cards a chance to resubmit before dropping requests from the prior pass.
        let mut queue = self.queue.0.lock().unwrap();
        if queue.active.contains(path) {
            return None;
        }
        queue
            .waiting
            .retain(|job| pass.saturating_sub(job.pass) <= 1);
        if let Some(job) = queue.waiting.iter_mut().find(|job| job.path == *path) {
            job.pass = pass;
        } else if queue.waiting.len() < QUEUE {
            queue.waiting.push_back(Request {
                path: path.clone(),
                pass,
                bytes: task.bytes,
                task_id: task.id,
                generation: self.generation,
                ctx: ctx.clone(),
            });
            self.queue.1.notify_one();
        }
        None
    }
}

impl Drop for Covers {
    fn drop(&mut self) {
        let mut queue = self.queue.0.lock().unwrap();
        queue.stop = true;
        queue.waiting.clear();
        self.queue.1.notify_all();
    }
}

fn worker(root: PathBuf, shared: Shared, send: SyncSender<Finished>) {
    let ffmpeg = find_ffmpeg(&root);
    loop {
        let job = {
            let mut q = shared.0.lock().unwrap();
            while q.waiting.is_empty() && !q.stop {
                q = shared.1.wait(q).unwrap();
            }
            if q.stop {
                return;
            }
            let job = q.waiting.pop_front().unwrap();
            q.active.insert(job.path.clone());
            job
        };
        let image = load(&root, &job, ffmpeg.as_deref())
            .map(|rgba| ColorImage::from_rgba_unmultiplied([SIDE as usize; 2], rgba.as_raw()));
        let ctx = job.ctx.clone();
        if send.send((job, image)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn plain(path: &Path) -> Option<Metadata> {
    let metadata = path.symlink_metadata().ok()?;
    if metadata.is_symlink() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    Some(metadata)
}

fn stamp(path: &Path, bytes: u64) -> Option<(String, bool)> {
    let meta = plain(path)?;
    if !meta.is_dir() && (!meta.is_file() || meta.len() == 0 || (bytes != 0 && meta.len() != bytes))
    {
        return None;
    }
    let modified = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((format!("{}:{}", modified, meta.len()), meta.is_dir()))
}

fn database(root: &Path) -> Option<Connection> {
    let path = root.join("下载记录.sqlite3");
    if !plain(&path)?.is_file() {
        return None;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(Duration::from_millis(100)).ok()?;
    db.execute_batch("PRAGMA trusted_schema=OFF").ok()?;
    Some(db)
}

fn load(root: &Path, job: &Request, ffmpeg: Option<&Path>) -> Option<RgbaImage> {
    let path = &job.path;
    let parent = path.parent()?;
    if !path.is_absolute()
        || !plain(root)?.is_dir()
        || parent.parent()? != root
        || !plain(parent)?.is_dir()
    {
        return None;
    }
    let relative = path.strip_prefix(root).ok()?.to_str()?;
    let (version, album) = stamp(path, job.bytes)?;
    let db = database(root);
    if let Some(conn) = db.as_ref() {
        let cache=conn.query_row("SELECT image FROM covers WHERE path=?1 AND stamp=?2 AND length(image) BETWEEN 1 AND 2097152",
            params![relative,version],|r|r.get::<_,Vec<u8>>(0)).ok();
        if let Some(image) = cache.and_then(|bytes| decode(&bytes, true)) {
            return Some(image.to_rgba8());
        }
    }
    let source = if album {
        let mut items: Vec<_> = fs::read_dir(path)
            .ok()?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        items.sort_unstable();
        items.iter().find_map(|p| read_item(p, ffmpeg))?
    } else {
        read_item(path, ffmpeg)?
    };
    let cover = square(source);
    if stamp(path, job.bytes)?.0 != version {
        return None;
    }
    if let Some(conn) = db {
        let mut out = Cursor::new(Vec::new());
        if cover.write_to(&mut out, image::ImageFormat::WebP).is_ok() {
            // A card can be removed or relocated while FFmpeg is working.
            let _ = conn.execute(
                "INSERT OR REPLACE INTO covers(path,stamp,image)
                SELECT ?1,?2,?3 WHERE EXISTS (SELECT 1 FROM tasks WHERE id=?4 AND state='done'
                  AND replace(path,char(92),'/')=replace(?1,char(92),'/'))",
                params![relative, version, out.into_inner(), job.task_id],
            );
        }
    }
    Some(cover)
}

fn decode(bytes: &[u8], cache: bool) -> Option<DynamicImage> {
    let mut source = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(if cache { SIDE } else { 16384 });
    limits.max_image_height = limits.max_image_width;
    limits.max_alloc = Some(if cache { 8 << 20 } else { 128 << 20 });
    source.limits(limits);
    let mut decoder = source.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w as u64 * h as u64 > 24_000_000
        || decoder.total_bytes() > 128 << 20
        || (cache && (w, h) != (SIDE, SIDE))
    {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(image)
}

fn read_item(path: &Path, ffmpeg: Option<&Path>) -> Option<DynamicImage> {
    let meta = plain(path)?;
    if !meta.is_file() {
        return None;
    }
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" => sample(path, ffmpeg?),
        "jpg" | "jpeg" | "mpo" | "webp" | "gif" | "png" if meta.len() <= 32 << 20 => {
            decode(&fs::read(path).ok()?, false)
        }
        _ => None,
    }
}

fn find_ffmpeg(root: &Path) -> Option<PathBuf> {
    let app = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned));
    app.as_deref()
        .into_iter()
        .chain(Some(root))
        .map(|p| p.join("ffmpeg.exe"))
        .find(|p| p.is_absolute() && plain(p).is_some_and(|m| m.is_file()))
}

fn sample(path: &Path, program: &Path) -> Option<DynamicImage> {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    // A bounded, unnamed temporary file allows a timeout without a blocked
    // pipe reader or a separate waiter thread per child.
    let mut output = tempfile::tempfile().ok()?;
    let mut child=command.args(["-nostdin","-loglevel","error","-threads","1","-filter_threads","1",
          "-protocol_whitelist","file","-f","mov","-t","1.3","-i"])
        .arg(path)
        .args(["-map","0:V:0","-an","-sn","-dn","-vf",
          "select='isnan(prev_selected_t)+gte(t-prev_selected_t,0.27)',scale=480:480:force_original_aspect_ratio=decrease,thumbnail=5",
          "-frames:v","1","-threads","1","-c:v","png","-f","image2pipe","pipe:1"])
        .stdin(Stdio::null()).stdout(output.try_clone().ok()?).stderr(Stdio::null()).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_secs(8) => {
                thread::sleep(Duration::from_millis(15))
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
    output.take(2 << 20).read_to_end(&mut data).ok()?;
    decode(&data, false)
}

fn square(image: DynamicImage) -> RgbaImage {
    // Fit the full frame over a downsampled, dimmed blur of the central square.
    let fitted = image.resize(SIDE, SIDE, Triangle).to_rgba8();
    let (w, h) = fitted.dimensions();
    let side = w.min(h);
    let crop = imageops::crop_imm(&fitted, (w - side) / 2, (h - side) / 2, side, side);
    let mut blur = imageops::blur(&imageops::resize(&*crop, 96, 96, Triangle), 4.);
    for pixel in blur.pixels_mut() {
        for c in &mut pixel.0[..3] {
            *c = (*c as u16 * 73 / 100) as u8;
        }
        pixel[3] = 255;
    }
    let mut background = imageops::resize(&blur, SIDE, SIDE, Triangle);
    imageops::overlay(
        &mut background,
        &fitted,
        ((SIDE - w) / 2).into(),
        ((SIDE - h) / 2).into(),
    );
    for (x, y, pixel) in background.enumerate_pixels_mut() {
        // Match the existing cache's caption contrast and rounded corners.
        if y >= 312 {
            let remaining = (479 - y) as f32 / 167.;
            let factor = 0.2 + 0.8 * remaining.powi(3);
            for c in &mut pixel.0[..3] {
                *c = (*c as f32 * factor).round() as u8;
            }
        }
        let dx = 22u32.saturating_sub(x.min(SIDE - 1 - x));
        let dy = 22u32.saturating_sub(y.min(SIDE - 1 - y));
        if dx > 0 && dy > 0 {
            let coverage = 23. - ((dx * dx + dy * dy) as f32).sqrt();
            pixel[3] = (coverage.clamp(0., 1.) * 255.) as u8;
        }
    }
    background
}

#[cfg(test)]
mod tests {
    use super::*;
    use douyin_saver_rust::library;
    use image::Rgba;

    fn sample_album(root: &Path) -> Task {
        library::init(root).unwrap();
        let path = library::author_dir(root, "12345", "作者")
            .unwrap()
            .join("图集");
        fs::create_dir(&path).unwrap();
        RgbaImage::from_pixel(300, 600, Rgba([255, 80, 40, 255]))
            .save(path.join("1.png"))
            .unwrap();
        let task = Task {
            work_id: "12345678".into(),
            author_uid: "12345".into(),
            author: "作者".into(),
            path: Some(path),
            state: "done".into(),
            ..Default::default()
        };
        let id = library::remember(root, &task).unwrap();
        library::load(root, id).unwrap()
    }

    #[test]
    fn square_album_cached_until_moved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let task = sample_album(root);
        let job = Request {
            path: task.path.unwrap(),
            bytes: task.bytes,
            generation: 0,
            pass: 0,
            task_id: task.id,
            ctx: Context::default(),
        };
        let image = load(root, &job, None).unwrap();
        assert_eq!(image.dimensions(), (480, 480));
        assert!(image.get_pixel(240, 30)[0] > 245);
        assert!(image.get_pixel(40, 30)[0] < 200);
        assert!(image.get_pixel(240, 460)[0] < 90);
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        let conn = database(root).unwrap();
        let (stamp_value, blob): (String, Vec<u8>) = conn
            .query_row("SELECT stamp,image FROM covers", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(stamp(&job.path, job.bytes).unwrap().0, stamp_value);
        assert_eq!(decode(&blob, true).unwrap().to_rgba8(), image);
        fs::rename(&job.path, root.join("moved")).unwrap();
        assert!(load(root, &job, None).is_none());
    }

    #[test]
    fn worker_invalidates_pending_textures() {
        let temp = tempfile::tempdir().unwrap();
        let task = sample_album(temp.path());
        let mut covers = Covers::new(temp.path());
        let ctx = Context::default();
        assert!(covers.texture(&ctx, &task).is_none());
        covers.clear();
        let mut ready = None;
        let start = Instant::now();
        while ready.is_none() && start.elapsed() < Duration::from_secs(5) {
            let _ = ctx.run(Default::default(), |c| {
                ready = covers.texture(c, &task);
            });
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ready.unwrap().size(), [480, 480]);
        covers.clear();
        assert!(covers.entries.is_empty());
    }

    #[test]
    #[ignore = "set DOUYIN_TEST_FFMPEG to a local ffmpeg.exe"]
    fn local_video_sample() {
        let temp = tempfile::tempdir().unwrap();
        let program = PathBuf::from(std::env::var_os("DOUYIN_TEST_FFMPEG").unwrap());
        let path = temp.path().join("测试视频.mp4");
        let mut command = Command::new(&program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let result = command
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=blue:s=320x640:d=0.3",
                "-c:v",
                "mpeg4",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(result.success());
        let image = sample(&path, &program).unwrap();
        assert_eq!((image.width(), image.height()), (240, 480));
        let frame = square(image);
        assert!(frame.get_pixel(240, 180)[2] > 240);
    }
}
