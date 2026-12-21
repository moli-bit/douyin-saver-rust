use anyhow::{ensure, Result};
use douyin_saver_rust::{
    download, library,
    model::{Social, Task},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

mod metadata;

const QUEUE_GAP: Duration = Duration::from_secs(15);

// The deadline belongs to the previous task. Cancelling a waiting task must
// neither reset that deadline nor make the remaining queue start early.
fn wait_for_slot(deadline: Instant, cancel: &AtomicBool, mut countdown: impl FnMut(u64)) {
    let mut shown = 0;
    while !cancel.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
        if secs != shown {
            countdown(secs);
            shown = secs;
        }
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

pub struct Job {
    pub task: Task,
    pub frac: f32,
    pub stop: Arc<AtomicBool>,
}

pub enum Event {
    Identified(i64, String),
    Progress(i64, String, f32),
    Name(i64, String, String),
    Finished(i64, Result<String>),
    Social(i64),
    Music(i64, Result<tempfile::TempDir>),
    Updated(Result<String>),
}

#[derive(Clone)]
pub struct Notify {
    ctx: egui::Context,
    tx: Sender<Event>,
}
impl Notify {
    fn send(&self, ev: Event) {
        if self.tx.send(ev).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

enum Request {
    Download(bool),
    Music(i64),
}

pub struct Workers {
    pub events: Receiver<Event>,
    pub active: Vec<Job>,
    queue: Sender<(Task, Request, Arc<AtomicBool>)>,
    notify: Notify,
    social_cancel: Arc<AtomicBool>,
    pub checked_music: HashSet<i64>,
    pub refreshing: bool,
    serial: i64,
}

impl Workers {
    pub fn new(ctx: &egui::Context, root: PathBuf) -> Self {
        let (tx, events) = channel();
        let notify = Notify {
            ctx: ctx.clone(),
            tx,
        };
        let worker = notify.clone();
        let (queue, reader) = channel::<(Task, Request, Arc<AtomicBool>)>();
        thread::spawn(move || {
            let mut next_start = Instant::now();
            for (task, request, cancel) in reader {
                let key = task.id;
                wait_for_slot(next_start, &cancel, |seconds| {
                    worker.send(Event::Progress(key, format!("{seconds} 秒后开始下载"), -1.));
                });
                let started = !cancel.load(Ordering::Relaxed);
                let result = match request {
                    Request::Download(automatic) => run(&root, task, automatic, &cancel, &worker),
                    Request::Music(id) => library::load(&root, id)
                        .map(|saved| backfill(&root, key, &saved, &cancel, &worker)),
                };
                if started {
                    next_start = Instant::now() + QUEUE_GAP;
                }
                worker.send(Event::Finished(key, result));
            }
        });
        Self {
            events,
            active: vec![],
            queue,
            notify,
            serial: 0,
            social_cancel: Arc::default(),
            checked_music: HashSet::new(),
            refreshing: false,
        }
    }
    pub fn add(&mut self, url: String, automatic: bool) -> Result<()> {
        // Normalized short links end with '/', direct links end with the work ID.
        let id = url.rsplit('/').next().unwrap_or_default().to_owned();
        ensure!(!self.pending(&url, &id), "此作品已在下载队列中");
        self.enqueue(url, id, Request::Download(automatic))
    }

    pub fn add_music(&mut self, task: &Task) -> Result<()> {
        ensure!(needs_music(task), "此图文无需补下载配乐");
        let url = format!("https://www.douyin.com/note/{}", task.work_id);
        ensure!(!self.pending(&url, &task.work_id), "此作品已在下载队列中");
        self.enqueue(url, task.work_id.clone(), Request::Music(task.id))
    }

    fn pending(&self, url: &str, work_id: &str) -> bool {
        self.active
            .iter()
            .any(|job| job.task.url == url || (!work_id.is_empty() && job.task.work_id == work_id))
    }

    pub fn retry_failed(&mut self, root: &Path) -> Result<usize> {
        let mut added = 0;
        for (work_id, url) in library::retry_candidates(root)? {
            if !self.pending(&url, &work_id) {
                self.enqueue(url, work_id, Request::Download(false))?;
                added += 1;
            }
        }
        Ok(added)
    }

    fn enqueue(&mut self, url: String, work_id: String, request: Request) -> Result<()> {
        self.serial -= 1;
        let task = Task {
            id: self.serial,
            work_id,
            title: url.clone(),
            url,
            state: "running".into(),
            message: "等待下载".into(),
            ..Default::default()
        };
        let stop = Arc::<AtomicBool>::default();
        self.queue
            .send((task.clone(), request, stop.clone()))
            .map_err(|_| anyhow::anyhow!("下载线程已停止，请重新启动"))?;
        self.active.insert(
            0,
            Job {
                task,
                frac: -1.,
                stop,
            },
        );
        Ok(())
    }

    pub fn refresh(&mut self, root: PathBuf, task: Task) -> Result<()> {
        ensure!(
            !self.refreshing && self.active.is_empty(),
            "请等待其他任务结束再更新目录"
        );
        ensure!(!task.work_id.is_empty(), "缺少作品 ID，无法更新作者");
        self.refreshing = true;
        let notify = self.notify.clone();
        thread::spawn(move || {
            let result = (|| {
                let info = download::resolve(
                    &task.work_id,
                    if task.album { "note" } else { "video" },
                    &AtomicBool::new(false),
                )?;
                ensure!(task.work_id == info.id, "无法确认作品 ID");
                library::refresh_author(&root, &task, &info.author_uid, &info.author)?;
                Ok(format!("已更新作者目录  @{}", info.author))
            })();
            notify.send(Event::Updated(result));
        });
        Ok(())
    }
    pub fn social(&mut self, root: PathBuf, id: i64) {
        self.social_cancel.store(true, Ordering::Relaxed);
        self.social_cancel = Arc::default();
        let stop = self.social_cancel.clone();
        let notify = self.notify.clone();
        let check_music = !self.checked_music.contains(&id);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(680));
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(task) = library::load(&root, id) else {
                return;
            };
            // Check an older album once per session. Reuse the same response
            // to fill metadata, and leave existing offline pages untouched.
            let mut social = None;
            if check_music && needs_music(&task) {
                let result = download::resolve(&task.work_id, "note", &stop).and_then(|info| {
                    social = Some(info.social.clone());
                    stage_music(&root, &task, &stop, &info)
                });
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                notify.send(Event::Music(id, result));
            }
            let Some(data) = missing_social(
                &task,
                &stop,
                |id, stop| match social {
                    Some(value) => Ok(value),
                    None if check_music && needs_music(&task) => anyhow::bail!("图文信息不可用"),
                    None => download::resolve_social_for(id, task.album, stop),
                },
                download::fetch_image,
            ) else {
                return;
            };
            if !stop.load(Ordering::Relaxed) && library::save_social(&root, id, &data).is_ok() {
                notify.send(Event::Social(id));
            }
        });
    }
}

fn needs_music(task: &Task) -> bool {
    task.album && task.bgm_bytes == 0 && !task.work_id.is_empty() && !task.pages.is_empty()
}

fn backfill(root: &Path, key: i64, task: &Task, cancel: &AtomicBool, notify: &Notify) -> String {
    if cancel.load(Ordering::Relaxed) {
        return "已取消补下载配乐".into();
    }
    if !needs_music(task) {
        return "此图文无需补下载配乐".into();
    }
    notify.send(Event::Progress(key, "正在补下载图文配乐".into(), -1.));
    let result = download::resolve(&task.work_id, "note", cancel)
        .and_then(|info| stage_music(root, task, cancel, &info))
        .and_then(|stage| library::attach_bgm(root, task, &stage.path().join("BGM.m4a")));
    match result {
        Ok(()) => {
            notify.send(Event::Social(task.id));
            format!("已补下载图文配乐  {}", task.title)
        }
        Err(error) => format!("图文已保存，配乐未补下载  {error}"),
    }
}

fn stage_music(
    root: &Path,
    task: &Task,
    stop: &AtomicBool,
    info: &download::Info,
) -> Result<tempfile::TempDir> {
    ensure!(info.id == task.work_id, "图文作品编号不一致");
    ensure!(info.has_bgm(), "此图文没有可下载的公开配乐");
    let stage = tempfile::Builder::new()
        .prefix(".dy-BGM-")
        .tempdir_in(root)?;
    download::save_bgm(info, stage.path(), &root.join("ffmpeg.exe"), stop)?;
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    Ok(stage)
}

// Selection can fill gaps, but never expires a saved count (including zero)
// or replaces a stored avatar or URL with a newly signed one.
fn missing_social(
    task: &Task,
    stop: &AtomicBool,
    resolve: impl FnOnce(&str, &AtomicBool) -> Result<Social>,
    image: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Option<Social> {
    if task.work_id.is_empty() || stop.load(Ordering::Relaxed) {
        return None;
    }
    let local = &task.social;
    let mut patch = Social::default();
    let need_avatar_url = local.avatar.is_empty() && local.avatar_url.is_empty();
    if local.likes.is_none()
        || local.comments.is_none()
        || local.shares.is_none()
        || need_avatar_url
    {
        if let Ok(fresh) = resolve(&task.work_id, stop) {
            if local.likes.is_none() {
                patch.likes = fresh.likes;
            }
            if local.comments.is_none() {
                patch.comments = fresh.comments;
            }
            if local.favorites.is_none() {
                patch.favorites = fresh.favorites;
            }
            if local.shares.is_none() {
                patch.shares = fresh.shares;
            }
            if need_avatar_url {
                patch.avatar_url = fresh.avatar_url;
            }
        }
    }
    if local.avatar.is_empty() && !stop.load(Ordering::Relaxed) {
        let url = if local.avatar_url.is_empty() {
            &patch.avatar_url
        } else {
            &local.avatar_url
        };
        if !url.is_empty() {
            patch.avatar = image(url).unwrap_or_default();
        }
    }
    (patch.likes.is_some()
        || patch.comments.is_some()
        || patch.favorites.is_some()
        || patch.shares.is_some()
        || !patch.avatar.is_empty()
        || !patch.avatar_url.is_empty())
    .then_some(patch)
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.social_cancel.store(true, Ordering::Relaxed);
        for j in &self.active {
            j.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn run(
    root: &Path,
    mut task: Task,
    automatic: bool,
    cancel: &AtomicBool,
    notify: &Notify,
) -> Result<String> {
    let key = task.id;
    let mut has_bgm = false;
    let progress = |label: &str, f: f32| notify.send(Event::Progress(key, label.into(), f));
    let outcome = (|| -> Result<Option<String>> {
        ensure!(!cancel.load(Ordering::Relaxed), "已取消");
        if automatic && library::known_url(root, &task.url)? {
            return Ok(Some("此链接已下载，已跳过".into()));
        }
        progress("正在识别作品", -1.);
        let (id, kind) = download::identify(&task.url, cancel)?;
        ensure!(
            task.work_id.is_empty() || task.work_id == id,
            "分享链接指向了其他作品，已停止重试"
        );
        task.work_id = id.clone();
        notify.send(Event::Identified(key, id.clone()));
        if let Some(found) = library::existing(root, &id, &task.url)? {
            if !automatic && needs_music(&found) {
                return Ok(Some(backfill(root, key, &found, cancel, notify)));
            }
            return Ok(Some(format!("作品已下载  {}", found.title)));
        }
        progress("正在获取最高画质", -1.);
        let info = download::resolve(&id, &kind, cancel)?;
        ensure!(info.id == id, "解析到的作品 ID 不一致");
        has_bgm = info.has_bgm();
        task.author = info.author.clone();
        task.author_uid = info.author_uid.clone();
        task.title = info.title.clone();
        task.description = info.description.clone();
        task.social = info.social.clone();
        notify.send(Event::Name(key, task.author.clone(), task.title.clone()));
        ensure!(!cancel.load(Ordering::Relaxed), "已取消");
        let dir = library::author_dir(root, &task.author_uid, &task.author)?;
        let last = std::cell::Cell::new(Instant::now());
        let path = download::save(
            &info,
            &dir,
            &root.join("ffmpeg.exe"),
            cancel,
            &|label, f| {
                if f >= 1. || f < 0. || last.get().elapsed() > Duration::from_millis(72) {
                    last.set(Instant::now());
                    progress(label, f);
                }
            },
        )?;
        task.path = Some(path);
        Ok(None)
    })();
    match outcome {
        Ok(Some(msg)) => return Ok(msg),
        Ok(None) => {
            task.state = "done".into();
            task.message.clear();
        }
        Err(e) => {
            task.state = if cancel.load(Ordering::Relaxed) {
                "cancel"
            } else {
                "error"
            }
            .into();
            task.message = if task.state == "cancel" {
                "已取消".into()
            } else {
                e.to_string()
            };
        }
    }
    let id = library::remember(root, &task)?;
    if task.state != "done" {
        return Ok(task.message);
    }
    // The file is already published and indexed. Optional public data must
    // never turn this download into a failed/cancelled record.
    let saved = library::load(root, id)?;
    let notice = if saved.album {
        if saved.bgm_bytes > 0 {
            "，已保存配乐".into()
        } else if has_bgm {
            "，配乐下载失败，可右键封面补下载".into()
        } else {
            "，未提供可下载的配乐".into()
        }
    } else {
        progress("视频已保存，正在保存头像和公开评论", -1.);
        metadata::save(root, &saved, cancel)
    };
    Ok(format!(
        "下载完成{notice}  {}  {}",
        saved.resolution, saved.title
    ))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_counts_and_avatar_never_expire_or_request_a_url() {
        let mut task = Task {
            work_id: "7222211115551111111".into(),
            social: Social {
                likes: Some(0),
                comments: Some(0),
                shares: Some(0),
                avatar: vec![1, 2],
                avatar_url: "saved".into(),
                updated_at: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let stop = AtomicBool::new(false);
        let no_page =
            |_: &str, _: &AtomicBool| -> Result<Social> { panic!("unexpected page request") };
        let no_image = |_: &str| -> Result<Vec<u8>> { panic!("unexpected image request") };
        assert!(missing_social(&task, &stop, no_page, no_image).is_none());
        task.social.avatar.clear();
        let image = missing_social(&task, &stop, no_page, |url| {
            assert_eq!(url, "saved");
            Ok(vec![3])
        })
        .unwrap();
        assert_eq!(image.avatar, vec![3]);
        assert!(image.likes.is_none() && image.avatar_url.is_empty());
        task.work_id.clear();
        assert!(missing_social(&task, &stop, no_page, no_image).is_none());
    }

    #[test]
    fn partial_social_update_only_fills_missing_fields() {
        let task = Task {
            work_id: "7222211115551111111".into(),
            social: Social {
                likes: Some(0),
                comments: Some(7),
                avatar: vec![1],
                avatar_url: "old".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let patch = missing_social(
            &task,
            &AtomicBool::new(false),
            |id, _| {
                assert_eq!(id, task.work_id);
                Ok(Social {
                    likes: Some(50),
                    comments: Some(100),
                    shares: Some(4),
                    favorites: Some(1),
                    avatar_url: "new".into(),
                    ..Default::default()
                })
            },
            |_| panic!("already has an avatar"),
        )
        .unwrap();
        assert!(patch.likes.is_none() && patch.comments.is_none());
        assert_eq!((patch.shares, patch.favorites), (Some(4), Some(1)));
        assert!(patch.avatar_url.is_empty() && patch.avatar.is_empty());
    }

    fn channel_for_test() -> Notify {
        let (tx, _) = channel();
        Notify {
            ctx: egui::Context::default(),
            tx,
        }
    }

    #[test]
    fn music_retry_requires_a_known_album_with_missing_music() {
        let mut task = Task {
            album: true,
            pages: vec![douyin_saver_rust::model::AlbumPage {
                name: "01.mp4".into(),
                bytes: 7,
            }],
            ..Default::default()
        };
        assert!(!needs_music(&task));
        task.work_id = "7222211115551111111".into();
        assert!(needs_music(&task));
        task.bgm_bytes = 12;
        assert!(!needs_music(&task));
        task.bgm_bytes = 0;
        task.album = false;
        assert!(!needs_music(&task));
    }

    #[test]
    fn known_share_skips_lookup_and_direct_link_skips_download() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        library::init(root)?;
        let path = library::author_dir(root, "85551", "小林")?.join("风景.mp4");
        std::fs::write(&path, b"sample")?;
        let saved = Task {
            work_id: "7222211115551111111".into(),
            state: "done".into(),
            title: "风景".into(),
            author: "小林".into(),
            author_uid: "85551".into(),
            path: Some(path),
            url: "https://v.douyin.com/Abcd23/".into(),
            ..Default::default()
        };
        library::remember(root, &saved)?;
        let cancel = AtomicBool::new(false);
        let link = Task {
            url: saved.url.clone(),
            ..Default::default()
        };
        let direct = Task {
            url: format!("https://www.douyin.com/video/{}", saved.work_id),
            ..Default::default()
        };
        let notify = channel_for_test();
        assert!(run(root, link, true, &cancel, &notify)?.contains("跳过"));
        assert!(run(root, direct, false, &cancel, &notify)?.contains("作品已下载"));
        assert_eq!(library::list(root, "", "", 10, 0)?.1, 1);
        Ok(())
    }

    #[test]
    fn cancelled_job_without_link_can_be_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        library::init(root)?;
        run(
            root,
            Task::default(),
            false,
            &AtomicBool::new(true),
            &channel_for_test(),
        )?;
        let (list, n) = library::list(root, "", "", 10, 0)?;
        assert_eq!(n, 1);
        assert_eq!(list[0].state, "cancel");
        assert!(library::record_only(root, &list[0])?);
        library::delete_record(root, &list[0])?;
        assert_eq!(library::list(root, "", "", 10, 0)?.1, 0);
        Ok(())
    }
}
