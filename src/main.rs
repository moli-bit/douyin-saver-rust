#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod covers;
mod jobs;
mod platform;
mod ui;

use anyhow::{ensure, Context, Result};
use douyin_saver_rust::{
    download, library,
    model::Task,
    player::{Action, Player},
};
use egui::{ColorImage, TextureHandle, ViewportCommand};
use jobs::{Event, Workers};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

const NAME: &str = "抖音视频与图文下载器";
const RECENT: usize = 200;
const PAGE: usize = 20;
const ACTIVATE: &str = "激活时提示下载剪贴板链接";
const AUTO: &str = "复制新作品链接时自动下载";
const SIZE: &str = "缩略图大小";

struct Settings {
    prompt: bool,
    auto: bool,
    size: f32,
    original: Value,
}
impl Settings {
    fn load(root: &Path) -> Result<Self> {
        let path = root.join("配置.json");
        let cfg = if path.try_exists()? {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            json!({})
        };
        ensure!(cfg.is_object(), "配置文件格式不正确");
        Ok(Self {
            prompt: cfg[ACTIVATE].as_bool().unwrap_or(false),
            auto: cfg[AUTO].as_bool().unwrap_or(false),
            size: cfg[SIZE].as_f64().unwrap_or(226.).clamp(156., 380.) as f32,
            original: cfg,
        })
    }
    fn save(&self, root: &Path) -> Result<()> {
        let mut v = self.original.clone();
        v[ACTIVATE] = json!(self.prompt);
        v[AUTO] = json!(self.auto);
        v[SIZE] = json!(self.size.round() as i64);
        let mut f = tempfile::NamedTempFile::new_in(root)?;
        f.write_all(&serde_json::to_vec_pretty(&v)?)?;
        f.persist(root.join("配置.json"))?;
        Ok(())
    }
}

fn present(t: &Task) -> bool {
    t.state == "done"
        && t.path.as_ref().is_some_and(|p| {
            p.metadata().is_ok_and(|m| {
                if t.album {
                    m.is_dir()
                } else {
                    m.is_file() && (t.bytes == 0 || m.len() == t.bytes)
                }
            })
        })
}

enum Prompt {
    Clipboard(String),
    Delete(Box<Task>, bool),
    Quit,
}
#[derive(Default)]
struct History {
    all: bool,
    page: usize,
    total: usize,
    day: String,
    query: String,
    keyword: String,
    days: Vec<String>,
    hidden: HashSet<i64>,
    rows: Vec<(Task, bool)>,
    scroll_top: bool,
}
impl History {
    fn reload(&mut self, root: &Path) -> Result<()> {
        let (mut tasks, n) = if self.all {
            self.days = library::days(root)?;
            library::list(root, &self.day, &self.keyword, PAGE, self.page * PAGE)?
        } else {
            library::list(root, "", "", RECENT, 0)?
        };
        self.total = n;
        if self.all && self.page > 0 && tasks.is_empty() {
            self.page = n.saturating_sub(1) / PAGE;
            tasks = library::list(root, &self.day, &self.keyword, PAGE, self.page * PAGE)?.0;
        }
        self.rows = tasks
            .into_iter()
            .filter(|t| self.all || !self.hidden.contains(&t.id))
            .map(|t| {
                let ok = present(&t);
                (t, ok)
            })
            .collect();
        Ok(())
    }
    fn playlist(&self, root: &Path) -> Result<Vec<Task>> {
        let list = if self.all {
            library::list(root, &self.day, &self.keyword, self.total, 0)?.0
        } else {
            self.rows.iter().map(|(t, _)| t.clone()).collect()
        };
        Ok(list.into_iter().filter(present).collect())
    }
}
struct App {
    root: PathBuf,
    settings: Settings,
    history: History,
    icon: TextureHandle,
    covers: covers::Covers,
    workers: Workers,
    player: Player,
    share: String,
    notice: String,
    prompt: Option<Prompt>,
    seq: u32,
    focused: bool,
    ignored: String,
    full: bool,
    quitting: bool,
    zoom_dirty: bool,
}
impl App {
    fn new(ctx: &egui::Context, root: PathBuf, icon: egui::IconData) -> Result<Self> {
        ui::setup(ctx);
        let mut history = History::default();
        history.reload(&root)?;
        let tex = ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        );
        Ok(Self {
            settings: Settings::load(&root)?,
            history,
            icon: ctx.load_texture("logo", tex, Default::default()),
            workers: Workers::new(ctx, root.clone()),
            covers: covers::Covers::new(&root),
            root,
            player: Player::default(),
            share: String::new(),
            notice: String::new(),
            prompt: None,
            seq: platform::sequence(),
            focused: false,
            ignored: String::new(),
            full: false,
            quitting: false,
            zoom_dirty: false,
        })
    }
    fn report(&mut self, r: Result<()>) {
        if let Err(e) = r {
            self.notice = format!("{e:#}");
        }
    }
    fn reload(&mut self) {
        let result = self.history.reload(&self.root);
        self.report(result);
    }
    fn submit(&mut self, text: &str, automatic: bool) -> Result<()> {
        ensure!(
            !self.workers.refreshing && !self.quitting,
            "正在整理目录，请稍后再试"
        );
        let url = download::extract_url(text).context("未检测到抖音作品链接")?;
        self.workers.add(url, automatic)?;
        self.notice = "已加入下载队列".into();
        if !automatic {
            self.history.all = false;
            self.history.scroll_top = true;
            self.share.clear();
            self.reload();
        }
        Ok(())
    }
    fn retry_failed(&mut self) -> Result<()> {
        ensure!(
            !self.workers.refreshing && !self.quitting,
            "当前无法重试，请稍后再试"
        );
        let count = self.workers.retry_failed(&self.root)?;
        self.notice = if count == 0 {
            "没有可重试的失败作品，已跳过队列中的任务".into()
        } else {
            self.history.scroll_top = true;
            format!("已将 {count} 个失败作品加入重试队列")
        };
        Ok(())
    }
    fn paste(&mut self, start: bool) -> Result<()> {
        if !start || self.share.trim().is_empty() {
            self.share = platform::clipboard()?;
        }
        if start {
            self.submit(&self.share.clone(), false)?;
        }
        Ok(())
    }
    fn watch(&mut self, ctx: &egui::Context) {
        let focus = ctx.input(|i| i.focused);
        let activated = focus && !self.focused;
        self.focused = focus;
        if activated {
            for (t, ok) in &mut self.history.rows {
                *ok = present(t);
            }
        }
        let seq = platform::sequence();
        let changed = seq != self.seq && seq != 0;
        if !(changed && self.settings.auto || activated && self.settings.prompt) || self.quitting {
            self.seq = seq;
            return;
        }
        let Ok(text) = platform::clipboard() else {
            return;
        };
        self.seq = seq;
        let Some(url) = download::extract_url(&text) else {
            self.ignored.clear();
            return;
        };
        if self.ignored == url {
            return;
        }
        self.ignored.clear();
        if self.workers.active.iter().any(|j| j.task.url == url) {
            return;
        }
        if self.settings.auto && changed {
            if matches!(self.prompt.as_ref(),Some(Prompt::Clipboard(s)) if s==&url) {
                self.prompt = None;
            }
            let r = self.submit(&url, true);
            self.report(r);
        } else if self.prompt.is_none() && !library::known_url(&self.root, &url).unwrap_or(false) {
            self.prompt = Some(Prompt::Clipboard(url));
        }
    }
    fn updated(&mut self, id: i64) {
        if let Ok(t) = library::load(&self.root, id) {
            self.player.update_task(&t);
            if let Some((old, _)) = self.history.rows.iter_mut().find(|(row, _)| row.id == id) {
                *old = t;
            }
        }
    }
    fn on_player(&mut self, ctx: &egui::Context, action: Action) -> Result<()> {
        match action {
            Action::Selected(id) => self.workers.social(self.root.clone(), id),
            Action::Mark(id, field, value) => {
                let result = library::mark(&self.root, id, &field, value);
                self.updated(id);
                result?;
            }
            Action::Share(id) => {
                let task = library::load(&self.root, id)?;
                let url = download::extract_url(&task.url)
                    .or_else(|| task.path.map(|p| p.to_string_lossy().into_owned()))
                    .context("作品链接不可用")?;
                self.ignored = url.clone();
                ctx.copy_text(url);
                self.notice = "已复制到剪贴板".into();
            }
        }
        Ok(())
    }
    fn events(&mut self) {
        while let Ok(e) = self.workers.events.try_recv() {
            match e {
                Event::Identified(id, work_id) => {
                    if let Some(j) = self.workers.active.iter_mut().find(|j| j.task.id == id) {
                        j.task.work_id = work_id;
                    }
                }
                Event::Name(id, author, title) => {
                    if let Some(j) = self.workers.active.iter_mut().find(|j| j.task.id == id) {
                        j.task.author = author;
                        j.task.title = title;
                    }
                }
                Event::Progress(id, msg, f) => {
                    if let Some(j) = self.workers.active.iter_mut().find(|j| j.task.id == id) {
                        j.task.message = msg;
                        j.frac = f;
                    }
                }
                Event::Finished(id, r) => {
                    self.workers.active.retain(|j| j.task.id != id);
                    self.notice = r.unwrap_or_else(|e| format!("保存记录失败，{e:#}"));
                    self.reload();
                }
                Event::Updated(r) => {
                    self.workers.refreshing = false;
                    self.notice = r.unwrap_or_else(|e| format!("{e:#}"));
                    self.covers.clear();
                    self.reload();
                    for (row, _) in &self.history.rows {
                        self.player.update_task(row);
                    }
                }
                Event::Social(id) => self.updated(id),
                Event::Music(id, result) => {
                    self.workers.checked_music.insert(id);
                    // Make the filesystem and database change together on the
                    // app thread, never in a detached worker during shutdown.
                    let result = result.and_then(|stage| {
                        let task = library::load(&self.root, id)?;
                        if task.bgm_bytes == 0 {
                            library::attach_bgm(&self.root, &task, &stage.path().join("BGM.m4a"))?;
                        }
                        Ok(())
                    });
                    match result {
                        Ok(()) => {
                            self.updated(id);
                            self.notice = "已将配乐保存到图文文件夹".into();
                        }
                        Err(error) => self.notice = format!("图文未补充配乐  {error}"),
                    }
                }
            }
        }
    }
    fn confirm(&mut self, prompt: Prompt) -> Result<()> {
        match prompt {
            Prompt::Clipboard(url) => self.submit(&url, false)?,
            Prompt::Quit => {
                for job in &self.workers.active {
                    job.stop.store(true, Ordering::Relaxed);
                }
                self.quitting = true;
                self.notice = "正在结束任务，完成后自动退出".into();
            }
            Prompt::Delete(t, only) => {
                self.player.release_for_delete(t.id);
                let result = if only {
                    library::delete_record(&self.root, &t)
                } else {
                    library::record_only(&self.root, &t).and_then(|changed| {
                        ensure!(!changed, "文件状态已变化，请重新确认删除");
                        library::delete(&self.root, &t)
                    })
                };
                if result.is_ok() {
                    self.player.remove(t.id);
                    self.notice = if only {
                        "已删除记录，未改动文件"
                    } else {
                        "已移入回收站并删除记录"
                    }
                    .into();
                } else {
                    self.player.resume_after_failure(t.id);
                }
                self.reload();
                result?;
            }
        }
        Ok(())
    }
    fn busy(&self) -> bool {
        !self.workers.active.is_empty() || self.workers.refreshing
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.events();
        if ctx.input(|i| i.viewport().close_requested()) && self.busy() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if !self.quitting {
                self.prompt = Some(Prompt::Quit);
            }
        }
        if self.quitting && !self.busy() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        self.watch(ctx);
        self.draw(ctx);
        for action in self.player.show(ctx) {
            let r = self.on_player(ctx, action);
            self.report(r);
        }
        if self.settings.prompt || self.settings.auto || self.busy() {
            ctx.request_repaint_after(Duration::from_millis(180));
        }
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.player.close();
        if self.zoom_dirty {
            let _ = self.settings.save(&self.root);
        }
    }
}
fn logo() -> Result<egui::IconData> {
    let icon =
        image::load_from_memory_with_format(include_bytes!("../app.ico"), image::ImageFormat::Ico)?
            .into_rgba8();
    Ok(egui::IconData {
        width: icon.width(),
        height: icon.height(),
        rgba: icon.into_raw(),
    })
}
fn start() -> Result<()> {
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let root = std::env::current_exe()?
        .parent()
        .context("找不到应用目录")?
        .to_owned();
    let _lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".rust-instance"))?;
    _lock.try_lock().context("此目录的 Rust 下载器已打开")?;
    library::init(&root)?;
    let icon = logo()?;
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(NAME)
            .with_icon(icon.clone())
            .with_inner_size(platform::main_size())
            .with_min_inner_size([720., 514.]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        NAME,
        opts,
        Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, root, icon)?))),
    )
    .map_err(|e| anyhow::anyhow!("无法打开应用，{e}"))
}
fn main() {
    if let Err(e) = start() {
        platform::error(&format!("{e:#}"));
    }
}
