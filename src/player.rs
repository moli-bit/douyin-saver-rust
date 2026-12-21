//! A native portrait player. The queue and controls belong to one reusable
//! secondary viewport. Only the parent persists marks and handles external URLs.
mod album;
mod art;
mod comments;
mod controls;
mod preview;
mod swipe;
mod video;

use crate::model::Task;
use art::{Flash, SocialIcon, INK, WHITE};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, ColorImage, CursorIcon, Event, Key, MouseWheelUnit, Pos2,
    Rect, Sense, TextureHandle, TextureOptions, Ui, ViewportBuilder, ViewportCommand, ViewportId,
};
use std::time::{Duration, Instant};
use video::{Engine, Status};

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Mark(i64, String, bool),
    Selected(i64),
    Share(i64),
}

fn playable(task: &Task) -> bool {
    task.path.as_ref().is_some_and(|path| {
        if task.album {
            return !task.pages.is_empty() && path.is_dir();
        }
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
            && path
                .metadata()
                .is_ok_and(|m| m.is_file() && (task.bytes == 0 || task.bytes == m.len()))
    })
}

fn player_rect(work: Rect) -> Rect {
    // Coordinates are in logical points. Leave room for the native frame and
    // title bar, then fit the largest 9:16 client area that won't hit the taskbar.
    let h = ((work.height() - 46.) * 0.975)
        .min((work.width() - 24.) * 16. / 9.)
        .max(1.);
    let size = vec2(h * 9. / 16., h);
    Rect::from_center_size(work.center(), size)
}

fn work_area(ctx: &egui::Context) -> Rect {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Graphics::Gdi::{
                GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            },
            UI::WindowsAndMessaging::GetForegroundWindow,
        };
        let m = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if !m.is_null() && GetMonitorInfoW(m, &mut info) != 0 {
            let r = info.rcWork;
            let scale = ctx.pixels_per_point().max(0.25);
            return Rect::from_min_max(
                pos2(r.left as f32 / scale, r.top as f32 / scale),
                pos2(r.right as f32 / scale, r.bottom as f32 / scale),
            );
        }
    }
    Rect::from_min_size(
        Pos2::ZERO,
        ctx.input(|i| i.viewport().monitor_size.unwrap_or(vec2(1366., 768.))),
    )
}

fn fit(bounds: Rect, video: egui::Vec2) -> Rect {
    let ratio = (bounds.width() / video.x).min(bounds.height() / video.y);
    Rect::from_center_size(bounds.center(), video * ratio)
}

fn blurred_backdrop(image: &ColorImage) -> ColorImage {
    // Sample a tiny centre crop of the first frame. Paint this static backdrop
    // behind the uncropped movie rather than decoding a second stream.
    let [w, h] = image.size;
    let side = w.min(h);
    let thumb = image::RgbImage::from_fn(40, 40, |x, y| {
        let sample = |i: u32| ((i as usize * 2 + 1) * side / 80).min(side - 1);
        let color = image.pixels[((h - side) / 2 + sample(y)) * w + (w - side) / 2 + sample(x)];
        image::Rgb([color.r() / 2, color.g() / 2, color.b() / 2])
    });
    let thumb = image::imageops::blur(&thumb, 4.0);
    ColorImage::from_rgb([40, 40], thumb.as_raw())
}

fn description(task: &Task) -> String {
    let title = task.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let desc = task
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if desc.is_empty() {
        title
    } else if title.is_empty()
        || desc.starts_with(title.trim_end_matches('…'))
        || title.starts_with("抖音作品 ")
        || desc.replace('#', "").trim() == title
    {
        desc
    } else {
        format!("{title}\n{desc}")
    }
}

fn avatar(bytes: &[u8]) -> Option<ColorImage> {
    if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    reader.limits(limits);
    let img = reader
        .decode()
        .ok()?
        .resize_to_fill(100, 100, image::imageops::FilterType::Triangle);
    Some(ColorImage::from_rgba_unmultiplied(
        [100, 100],
        img.into_rgba8().as_raw(),
    ))
}

#[derive(Default)]
struct Scene {
    page: usize,
    manual: bool,
    still: Option<album::Still>,
    image: Option<TextureHandle>,
    poster: Option<TextureHandle>,
    background: Option<TextureHandle>,
    face: Option<TextureHandle>,
    face_attempted: bool,
    description: String,
    pending_click: Option<f64>,
    pending_comment: Option<f64>,
    comments: comments::Panel,
    flash: Option<Flash>,
    preview_seek: Option<f32>,
    reported_end: bool,
    started: Option<Instant>,
    error: Option<String>,
    busy: bool,
}

pub struct Player {
    tasks: Vec<Task>,
    current: usize,
    engine: Option<Engine>,
    music: Option<Engine>,
    scene: Scene,
    swipe: swipe::Swipe,
    previews: preview::Previews,
    window: Option<Rect>,
    actions: Vec<Action>,
    bring_forward: bool,
    fullscreen: bool,
    auto: bool,
    rate: f32,
    volume: i32,
    mute: bool,
    wheel_delta: f32,
    last_wheel: f64,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            tasks: vec![],
            current: 0,
            engine: None,
            music: None,
            scene: Scene::default(),
            swipe: Default::default(),
            previews: Default::default(),
            window: None,
            actions: vec![],
            bring_forward: false,
            fullscreen: false,
            auto: false,
            rate: 1.,
            volume: 70,
            mute: false,
            wheel_delta: 0.,
            last_wheel: 0.,
        }
    }
}

impl Player {
    pub fn open(&mut self, tasks: Vec<Task>, selected_id: i64) {
        let Some(index) = tasks.iter().position(|t| t.id == selected_id) else {
            return;
        };
        self.tasks = tasks;
        // A new selection can come from a main window moved to another
        // monitor. Preserve user resizing only when stepping within a queue.
        self.window = None;
        self.bring_forward = true;
        self.wheel_delta = 0.;
        self.last_wheel = f64::NEG_INFINITY;
        self.select(index);
    }

    pub fn close(&mut self) {
        self.tasks.clear();
        self.actions.clear();
        self.current = 0;
        self.window = None;
        self.fullscreen = false;
        self.bring_forward = false;
        self.scene = Scene::default();
        self.swipe = Default::default();
        self.previews.prepare(None, None);
        self.music = None;
        self.engine = None;
    }

    pub fn update_task(&mut self, task: &Task) {
        let mut refresh = false;
        let mut music_changed = false;
        for (index, old) in self.tasks.iter_mut().enumerate() {
            if old.id == task.id {
                refresh |= old.path != task.path
                    || old.bytes != task.bytes
                    || old.album != task.album
                    || old.pages != task.pages;
                if self.current == index {
                    music_changed = old.bgm_bytes != task.bgm_bytes;
                    if old.social.avatar != task.social.avatar {
                        self.scene.face = None;
                        self.scene.face_attempted = false;
                    }
                    if old.title != task.title || old.description != task.description {
                        self.scene.description = description(task);
                    }
                }
                *old = task.clone();
            }
        }
        if refresh {
            self.prepare_previews();
        }
        if music_changed && !self.scene.busy {
            self.load_music(self.status().paused);
            self.sync_volume();
        }
    }

    pub fn release_for_delete(&mut self, id: i64) {
        if self.tasks.get(self.current).is_some_and(|t| t.id == id) {
            self.swipe = Default::default();
            self.scene.busy = true;
            self.scene.pending_click = None;
            self.music = None;
            if let Some(engine) = self.engine.as_mut() {
                engine.stop()
            }
        }
    }

    pub fn resume_after_failure(&mut self, id: i64) {
        if self.scene.busy && self.tasks.get(self.current).is_some_and(|t| t.id == id) {
            self.select(self.current)
        }
    }

    pub fn remove(&mut self, id: i64) {
        let Some(index) = self.tasks.iter().position(|t| t.id == id) else {
            return;
        };
        self.tasks.remove(index);
        self.swipe = Default::default();
        if self.tasks.is_empty() {
            self.close();
            return;
        }
        if index < self.current {
            self.current -= 1;
        } else if index == self.current {
            let n = self.tasks.len();
            if let Some(i) = (0..n)
                .map(|i| (index + i) % n)
                .find(|i| playable(&self.tasks[*i]))
            {
                self.select(i)
            } else {
                self.close()
            }
            return;
        }
        self.prepare_previews();
    }

    fn effective_volume(&self) -> i32 {
        if self.mute {
            0
        } else {
            self.volume
        }
    }

    fn select(&mut self, index: usize) {
        self.current = index;
        self.swipe = Default::default();
        self.prepare_previews();
        let task = &self.tasks[index];
        self.scene = Scene {
            description: description(task),
            ..Scene::default()
        };
        if !playable(task) {
            self.music = None;
            self.scene.error = Some(
                if task.album {
                    "图集已移动或没有可播放的页面"
                } else {
                    "视频已移动或文件大小有变化"
                }
                .into(),
            );
            if let Some(engine) = &mut self.engine {
                engine.stop()
            }
            return;
        }
        self.actions.push(Action::Selected(task.id));
        self.load_music(false);
        self.load_media(0, false);
    }

    fn neighbor(&self, delta: isize) -> Option<usize> {
        let n = self.tasks.len();
        (1..n)
            .map(|k| (self.current as isize + delta * k as isize).rem_euclid(n as isize) as usize)
            .find(|&i| playable(&self.tasks[i]))
    }

    fn prepare_previews(&mut self) {
        let next = self.neighbor(1);
        let previous = self.neighbor(-1);
        self.previews.prepare(
            next.map(|i| &self.tasks[i]),
            previous.map(|i| &self.tasks[i]),
        );
    }

    fn repeat(&mut self) {
        if self.scene.busy {
            return;
        }
        if let Some(still) = &mut self.scene.still {
            still.seek(0);
            return;
        }
        let volume = self.page_volume();
        let Some(engine) = &mut self.engine else {
            return;
        };
        let task = &self.tasks[self.current];
        if !playable(task) || (task.album && task.page_path(self.scene.page).is_none()) {
            self.scene.error = Some("文件已移动或大小有变化".into());
            engine.stop();
            return;
        }
        // This is the same selection. Keep the comments, marks, last image and
        // ongoing animations, and don't request the public metadata again.
        self.scene.reported_end = true;
        self.scene.started = Some(Instant::now());
        engine.repeat(volume, self.rate);
    }

    fn on_end(&mut self, status: &mut Status) {
        if !status.ended
            || status.paused
            || status.error.is_some()
            || self.scene.error.is_some()
            || self.scene.busy
            || self.swipe.engaged()
            || self.scene.reported_end
            || self.scene.pending_click.is_some()
            || self.scene.preview_seek.is_some()
        {
            return;
        }
        // Advance within this work before considering the next one. A page
        // change keeps the same comments, social state and work selection.
        let pages = self.tasks[self.current].pages.len();
        if self.reading_comments() || self.scene.manual {
            self.repeat();
        } else if self.scene.page + 1 < pages {
            self.load_media(self.scene.page + 1, false);
        } else if let Some(next) = self.auto.then(|| self.neighbor(1)).flatten() {
            self.select(next);
        } else if pages > 1 {
            self.load_media(0, false);
        } else {
            self.repeat();
        }
        *status = self.status();
    }

    fn toggle(&mut self, status: &Status) {
        self.scene.pending_click = None;
        if self.scene.error.is_some() {
            if self.tasks[self.current].album {
                self.change_page(self.scene.page);
            } else {
                self.select(self.current);
            }
            return;
        }
        if let Some(music) = &self.music {
            music.pause(!status.paused);
        }
        if let Some(still) = &mut self.scene.still {
            still.toggle();
        } else if status.ended && status.paused {
            self.repeat();
        } else if let Some(v) = &self.engine {
            if status.paused {
                v.volume(self.page_volume());
            }
            if status.paused && self.scene.started.is_some() {
                // A long pause before the first frame is not a decode timeout.
                self.scene.started = Some(Instant::now());
            }
            v.pause(!status.paused)
        }
    }

    fn seek(&mut self, status: &Status, ms: i64) {
        if status.duration <= 0 {
            return;
        }
        if let Some(still) = &mut self.scene.still {
            still.seek(ms);
            return;
        }
        if status.ended {
            self.repeat();
            if status.paused {
                if let Some(v) = &self.engine {
                    v.pause(true);
                }
            }
        }
        if let Some(v) = &self.engine {
            v.seek(ms.clamp(0, status.duration.saturating_sub(1)))
        }
    }

    fn mute(&mut self) {
        self.mute = !self.mute;
        self.sync_volume();
    }

    fn fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn activate(&mut self, kind: SocialIcon, now: f64, position: Option<Pos2>) {
        let task = &mut self.tasks[self.current];
        let id = task.id;
        let social = &mut task.social;
        match kind {
            SocialIcon::Heart => {
                let next = position.is_some() || !social.liked;
                if social.liked != next {
                    social.liked = next;
                    self.actions.push(Action::Mark(id, "liked".into(), next));
                }
            }
            SocialIcon::Star => {
                social.favorited = !social.favorited;
                self.actions
                    .push(Action::Mark(id, "favorited".into(), social.favorited));
            }
            SocialIcon::Comment => {
                self.scene.pending_click = None;
                if self.scene.comments.visible() || self.scene.pending_comment.take().is_some() {
                    self.scene.comments.close();
                } else {
                    // Keep the icon bounce visible before sliding the comments into view.
                    self.scene.pending_comment = Some(now + 0.23);
                }
            }
            SocialIcon::Share => self.actions.push(Action::Share(id)),
        }
        self.scene.flash = Some(Flash {
            kind,
            position: position.unwrap_or(Pos2::ZERO),
            double_tap: position.is_some(),
            at: now,
        });
    }

    fn input(&mut self, ctx: &egui::Context, now: f64, status: &Status) -> bool {
        if self.scene.busy {
            return false;
        }
        let (focused, events) = ctx.input(|i| (i.focused, i.events.clone()));
        let r = ctx.screen_rect();
        for event in events {
            self.gesture_event(r, &event, now);
            match event {
                Event::Key {
                    pressed: true,
                    key,
                    modifiers,
                    repeat,
                    ..
                } if focused && !modifiers.alt && !modifiers.ctrl && !modifiers.command => {
                    match key {
                        Key::ArrowUp | Key::W => self.quick_swipe(-1, now, !repeat),
                        Key::ArrowDown | Key::S => self.quick_swipe(1, now, !repeat),
                        _ if self.swipe.moving() && !matches!(key, Key::Escape | Key::F11) => {}
                        Key::ArrowLeft | Key::ArrowRight if self.tasks[self.current].album => {
                            self.turn_page(if key == Key::ArrowLeft { -1 } else { 1 })
                        }
                        Key::ArrowLeft => self.seek(status, status.time - 5000),
                        Key::ArrowRight => self.seek(status, status.time + 5000),
                        _ if repeat => {}
                        Key::Space => self.toggle(status),
                        Key::M => self.mute(),
                        Key::Z => self.activate(SocialIcon::Heart, now, None),
                        Key::C => self.activate(SocialIcon::Star, now, None),
                        Key::P => self.activate(SocialIcon::Comment, now, None),
                        Key::F11 => self.fullscreen(ctx),
                        Key::Escape if self.reading_comments() => {
                            self.scene.pending_comment = None;
                            self.scene.comments.close();
                        }
                        Key::Escape if self.fullscreen => self.fullscreen(ctx),
                        Key::Escape => return true,
                        _ => {}
                    }
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if !modifiers.command && !modifiers.ctrl && delta.y.abs() > delta.x.abs() => {
                    self.wheel(ctx, now, unit, delta.y);
                }
                _ => {}
            }
        }
        false
    }

    fn receive(&mut self, ctx: &egui::Context) -> Status {
        self.poll_music();
        let Some(v) = &mut self.engine else {
            return Status::default();
        };
        let status = v.status();
        if let Some(frame) = v.frame() {
            self.scene.poster = None;
            self.scene.error = None;
            self.scene.started = None;
            self.scene.reported_end = false;
            if let Some(texture) = &mut self.scene.image {
                texture.set(frame, TextureOptions::LINEAR)
            } else {
                let bg = blurred_backdrop(&frame);
                self.scene.background =
                    Some(ctx.load_texture("video-tint", bg, TextureOptions::LINEAR));
                self.scene.image =
                    Some(ctx.load_texture("video-frame", frame, TextureOptions::LINEAR));
            }
        }
        if let Some(e) = status.error.as_ref() {
            self.scene.error = Some(e.clone())
        } else if !status.paused
            && !self.scene.busy
            && ((status.ended && status.duration <= 0)
                || self
                    .scene
                    .started
                    .is_some_and(|t| status.ended || t.elapsed() > Duration::from_secs(9)))
        {
            // The last loop's image can still be visible. Only a fresh frame
            // proves that this pass decoded successfully.
            self.scene.error = Some(
                if self.scene.still.is_some() {
                    "未能读取本页图片"
                } else {
                    "未能读取视频画面"
                }
                .into(),
            );
            self.scene.started = None;
            v.stop()
        }
        if !self.scene.face_attempted {
            self.scene.face_attempted = true;
            if let Some(img) = avatar(&self.tasks[self.current].social.avatar) {
                self.scene.face =
                    Some(ctx.load_texture("author-avatar", img, TextureOptions::LINEAR));
            }
        }
        if let Some(still) = &mut self.scene.still {
            if self.scene.image.is_some() && !self.scene.busy && !self.scene.manual {
                still.tick(ctx.input(|i| i.time), self.rate);
            }
            return still.status();
        }
        status
    }

    fn paint_surface(
        ui: &Ui,
        r: Rect,
        movie: Option<&TextureHandle>,
        background: Option<&TextureHandle>,
        scale: f32,
        loading: bool,
    ) {
        let p = ui.painter();
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
        if let Some(movie) = movie {
            let dest = fit(r, movie.size_vec2());
            if (dest.size() - r.size()).length_sq() > 1. {
                if let Some(bg) = background {
                    p.image(bg.id(), r, uv, WHITE);
                }
            }
            p.image(movie.id(), dest, uv, WHITE);
        } else if loading {
            let spinner = Rect::from_center_size(r.center(), vec2(30., 30.));
            let phase = ui.ctx().input(|input| input.time) as f32 * 4.;
            p.add(egui::Shape::line(
                (0..26)
                    .map(|i| {
                        spinner.center()
                            + egui::Vec2::angled(phase + i as f32 * 0.18) * spinner.width() * 0.48
                    })
                    .collect(),
                egui::Stroke::new(3., WHITE),
            ));
        }
        let bottom_height = (280. * scale).min(r.height() * 0.53);
        art::fade(
            p,
            Rect::from_min_max(r.left_bottom() - vec2(0., bottom_height), r.right_bottom()),
            Color32::TRANSPARENT,
            Color32::from_black_alpha(206),
        );
    }

    fn paint_movie(&self, ui: &Ui, r: Rect, status: &Status, scale: f32) {
        Self::paint_surface(
            ui,
            r,
            self.scene.image.as_ref().or(self.scene.poster.as_ref()),
            self.scene.background.as_ref(),
            scale,
            self.scene.error.is_none(),
        );
        let p = ui.painter();
        if let Some(reason) = self.scene.error.as_ref() {
            art::text(
                p,
                r.center() - vec2(0., 12.),
                Align2::CENTER_CENTER,
                reason,
                14. * scale,
                WHITE,
                true,
            );
            art::text(
                p,
                r.center() + vec2(0., 15.),
                Align2::CENTER_CENTER,
                if self.tasks[self.current].pages.len() > 1 {
                    "点击重试 · 左右切页"
                } else {
                    "点击重试 · 滚轮切换"
                },
                12. * scale,
                Color32::from_gray(194),
                true,
            );
        } else if status.paused || status.ended {
            art::play(
                p,
                r.center() + vec2(0., 3.),
                57. * scale,
                false,
                Color32::from_black_alpha(95),
            );
            art::play(
                p,
                r.center(),
                57. * scale,
                false,
                Color32::from_white_alpha(205),
            );
        }
    }

    fn reading_comments(&self) -> bool {
        self.scene.pending_comment.is_some() || self.scene.comments.visible()
    }

    fn draw(&mut self, ctx: &egui::Context) -> bool {
        if ctx.input(|i| i.viewport().close_requested()) {
            return true;
        }
        if self.bring_forward {
            self.bring_forward = false;
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        let now = ctx.input(|i| i.time);
        self.advance_swipe(ctx, now);
        let mut status = self.receive(ctx);
        let before = (self.current, self.scene.page);
        if self.input(ctx, now, &status) {
            return true;
        }
        if before != (self.current, self.scene.page) || status.ended {
            // A keyboard pause, seek or selection can consume the end event
            // in this very frame. Don't act on a stale decoder status.
            status = self.status();
            // Pointer clicks are delivered to the buttons below. Let a manual
            // turn or seek win if it coincides with the last frame.
            if !ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_released()) {
                self.on_end(&mut status);
            }
        }
        if !self.swipe.moving() && self.scene.pending_comment.is_some_and(|due| now >= due) {
            self.scene.pending_comment = None;
            self.scene.comments.open(&self.tasks[self.current], now);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(INK))
            .show(ctx, |ui| {
                let r = ui.max_rect();
                let (scale, scene) = swipe::layout(r);
                if self.swipe.moving() {
                    self.paint_swipe(ui, r, &status, scale);
                    return;
                }
                self.paint_movie(ui, r, &status, scale);
                let top = r.bottom() - 45. * scale;
                if self.scene.comments.visible() && !self.scene.busy {
                    let task = &self.tasks[self.current];
                    self.scene.comments.show(ui, scene, top, task, now);
                    self.controls(ui, r, top, &status, scale);
                    return;
                }
                let click = ui.interact(scene, ui.id().with("video"), Sense::click());
                let task = &self.tasks[self.current];
                let bounds = Rect::from_min_max(
                    scene.left_top() + vec2(16., 0.) * scale,
                    scene.right_bottom() - vec2(76., 11.) * scale,
                );
                art::caption(
                    ui.painter(),
                    bounds,
                    &task.author,
                    &task.finished_at,
                    &self.scene.description,
                    scale,
                );
                if !self.scene.busy {
                    let over = self.page_controls(ui, scene, scale)
                        | self.social_controls(ui, scene, now, scale);
                    if !over && click.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        if click.double_clicked() || click.triple_clicked() {
                            self.scene.pending_click = None;
                            self.activate(
                                SocialIcon::Heart,
                                now,
                                Some(click.interact_pointer_pos().unwrap_or(scene.center())),
                            );
                        } else if click.clicked() {
                            self.scene.pending_click = Some(now + 0.32);
                        }
                    }
                    if self.scene.pending_click.is_some_and(|due| now >= due) {
                        self.toggle(&status);
                    }
                    if let Some(flash) = self.scene.flash {
                        let elapsed = (now - flash.at) as f32;
                        if flash.double_tap {
                            art::tap_flash(ui.painter(), flash, elapsed, scale);
                        }
                        if elapsed > 0.86 {
                            self.scene.flash = None;
                        }
                    }
                    self.controls(ui, r, top, &status, scale);
                }
            });
        let animating = self.scene.flash.is_some() && !self.scene.comments.visible()
            || self.scene.pending_click.is_some()
            || self.scene.pending_comment.is_some()
            || (!status.ended && !status.paused && self.scene.error.is_none());
        if self.swipe.moving() {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(if animating { 15 } else { 120 }));
        }
        false
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Vec<Action> {
        let Some(task) = self.tasks.get(self.current) else {
            return vec![];
        };
        let rect = *self
            .window
            .get_or_insert_with(|| player_rect(work_area(ctx)));
        let title = format!(
            "{}  ·  内置播放器",
            task.title.chars().take(55).collect::<String>()
        );
        let builder = ViewportBuilder::default()
            .with_title(title)
            // Winit sets outer position but expects a client size. Offset by
            // half the native borders and caption to center the entire window.
            .with_position(rect.min - vec2(8., 23.))
            .with_inner_size(rect.size())
            .with_min_inner_size(rect.size().min(vec2(265., 390.)))
            .with_active(true);
        let id = ViewportId::from_hash_of("douyin-player");
        let closed = ctx.show_viewport_immediate(id, builder, |child, _| self.draw(child));
        if closed {
            self.close();
            ctx.request_repaint();
        }
        std::mem::take(&mut self.actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_fits_current_monitor_even_with_negative_origin() {
        for (x, y, w, h) in [
            (0., 0., 1920., 1040.),
            (-1280., 42., 1280., 680.),
            (1920., -280., 610., 1430.),
        ] {
            let work = Rect::from_min_size(pos2(x, y), vec2(w, h));
            let player = player_rect(work);
            assert!(work.contains_rect(player));
            assert!(work.contains_rect(player.expand2(vec2(8., 23.))));
            assert!((player.aspect_ratio() - 9. / 16.).abs() < 0.001);
            assert!((work.center().x - player.center().x).abs() < 0.01);
            assert!(player.width() > work.width() * 0.9 || player.height() > work.height() * 0.9);
            let movie = fit(player, vec2(3840., 2160.));
            assert!((movie.aspect_ratio() - 16. / 9.).abs() < 0.001);
            assert!((movie.width() - player.width()).abs() < 0.01);
        }
    }

    #[test]
    fn opening_a_new_selection_discards_the_prior_monitor_and_click_state() {
        let (mut player, _) = harness();
        player.window = Some(Rect::from_min_size(Pos2::ZERO, vec2(450., 800.)));
        player.scene.pending_comment = Some(0.6);
        player.scene.pending_click = Some(0.3);
        player.open(
            vec![Task {
                id: 34,
                ..Task::default()
            }],
            34,
        );
        assert!(player.window.is_none());
        assert!(player.scene.pending_comment.is_none());
        assert!(player.scene.pending_click.is_none());
        player.close();
        assert!(player.tasks.is_empty());
    }

    fn harness() -> (Player, egui::Context) {
        let mut player = Player::default();
        player.tasks.push(Task {
            id: 12,
            author: "Example".into(),
            ..Task::default()
        });
        (player, egui::Context::default())
    }

    #[test]
    fn end_does_not_advance_while_paused_busy_seeking_or_failed() {
        let (mut player, _) = harness();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("next.mp4");
        std::fs::write(&file, b"test").unwrap();
        player.tasks.push(Task {
            id: 15,
            path: Some(file),
            ..Default::default()
        });
        player.auto = true;
        let mut end = Status {
            ended: true,
            duration: 5000,
            paused: true,
            ..Default::default()
        };
        player.on_end(&mut end);
        end.paused = false;
        player.scene.busy = true;
        player.on_end(&mut end);
        player.scene.busy = false;
        player.scene.preview_seek = Some(0.9);
        player.on_end(&mut end);
        player.scene.preview_seek = None;
        player.scene.error = Some("解码失败".into());
        player.on_end(&mut end);
        player.scene.error = None;
        player.scene.pending_comment = Some(0.3);
        player.on_end(&mut end);
        assert_eq!(player.current, 0);
        assert!(player.actions.is_empty());
    }

    #[test]
    #[ignore = "Requires an isolated synthetic MP4 and packaged 64-bit LibVLC"]
    fn loops_without_reselecting_and_advances_only_when_requested() {
        use std::{path::PathBuf, thread};
        let folder = PathBuf::from(std::env::var_os("TEST_VLC").unwrap());
        let path = PathBuf::from(std::env::var_os("TEST_VIDEO").unwrap());
        let (mut player, ctx) = harness();
        player.engine = Some(Engine::start(folder, true));
        player.tasks[0].path = Some(path);
        player.tasks[0].social.liked = true;
        player.tasks.push(Task {
            id: 13,
            ..Default::default()
        });
        player.tasks.push(Task {
            id: 14,
            ..player.tasks[0].clone()
        });
        player.rate = 3.;
        player.volume = 31;
        player.mute = true;
        player.select(0);
        assert_eq!(std::mem::take(&mut player.actions), [Action::Selected(12)]);
        let start = Instant::now();
        let wait = |player: &mut Player, predicate: fn(&Player, &Status) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(7);
            loop {
                frame(player, &ctx, start.elapsed().as_secs_f64(), vec![]);
                let state = player.engine.as_ref().unwrap().status();
                assert!(
                    player.scene.error.is_none(),
                    "playback error: {:?}",
                    player.scene.error
                );
                if predicate(player, &state) {
                    break state;
                }
                assert!(
                    Instant::now() < deadline,
                    "timeout on index {}: {state:?}",
                    player.current
                );
                thread::sleep(Duration::from_millis(16));
            }
        };
        let playing = |p: &Player, s: &Status| {
            p.scene.started.is_none() && s.time > 0 && !s.ended && !s.paused
        };
        let repeated = |p: &Player, s: &Status| p.scene.reported_end && !s.ended;
        wait(&mut player, playing);
        wait(&mut player, repeated);
        assert_eq!(player.current, 0);
        assert!(player.actions.is_empty());
        let state = wait(&mut player, playing);
        player.toggle(&state);
        thread::sleep(Duration::from_millis(180));
        let paused = wait(&mut player, |_, s| s.paused);
        player.toggle(&paused);
        let playing_again = wait(&mut player, playing);

        player.auto = true;
        player
            .scene
            .comments
            .open(&player.tasks[0], start.elapsed().as_secs_f64());
        player.seek(&playing_again, playing_again.duration - 800);
        wait(&mut player, repeated);
        assert!(player.reading_comments() && player.tasks[0].social.liked);
        assert!(player.actions.is_empty());
        assert_eq!((player.volume, player.rate, player.mute), (31, 3., true));
        player.scene.comments.close();
        let state = wait(&mut player, playing);
        player.seek(&state, state.duration - 800);
        wait(&mut player, |p, _| p.current == 2);
        assert_eq!(std::mem::take(&mut player.actions), [Action::Selected(14)]);
        let state = wait(&mut player, playing);
        player.seek(&state, state.duration - 800);
        wait(&mut player, |p, _| p.current == 0);
        assert_eq!(std::mem::take(&mut player.actions), [Action::Selected(12)]);
        player.tasks.truncate(1);
        let state = wait(&mut player, playing);
        player.seek(&state, state.duration - 800);
        wait(&mut player, repeated);
        assert_eq!(player.current, 0);
        assert!(player.actions.is_empty());
        player.release_for_delete(12);
        assert_eq!(player.engine.as_ref().unwrap().status().duration, 0);
        player.close();
    }

    #[test]
    #[ignore = "Requires packaged 64-bit LibVLC"]
    fn undecodable_clip_stops_without_repeating() {
        let folder = std::path::PathBuf::from(std::env::var_os("TEST_VLC").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("truncated.mp4");
        std::fs::write(&broken, b"\0\0\0\x18ftypmp42").unwrap();
        let (mut player, ctx) = harness();
        player.engine = Some(Engine::start(folder, true));
        player.tasks[0].path = Some(broken);
        player.select(0);
        let start = Instant::now();
        while player.scene.error.is_none() {
            frame(&mut player, &ctx, start.elapsed().as_secs_f64(), vec![]);
            assert!(!player.scene.reported_end);
            assert!(start.elapsed() < Duration::from_secs(11));
            std::thread::sleep(Duration::from_millis(25));
        }
        for _ in 0..6 {
            frame(&mut player, &ctx, start.elapsed().as_secs_f64(), vec![]);
            assert!(!player.scene.reported_end && player.scene.error.is_some());
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(player.actions, [Action::Selected(12)]);
        player.close();
    }

    pub(super) fn frame(player: &mut Player, ctx: &egui::Context, time: f64, events: Vec<Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420., 746.67))),
            time: Some(time),
            events,
            focused: true,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            assert!(!player.draw(ctx));
        });
    }

    pub(super) fn click(player: &mut Player, ctx: &egui::Context, time: f64, pos: Pos2) {
        for (index, pressed) in [true, false].into_iter().enumerate() {
            frame(
                player,
                ctx,
                time + index as f64 * 0.01,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
    }

    #[test]
    fn repeated_double_clicks_like_once_and_never_pause() {
        let (mut player, ctx) = harness();
        frame(&mut player, &ctx, 0., vec![]);
        for t in [0.1, 0.22, 1.1, 1.25] {
            click(&mut player, &ctx, t, pos2(205., 420.));
        }
        assert!(player.scene.pending_click.is_none());
        assert!(player.scene.flash.unwrap().double_tap);
        assert!(player.tasks[0].social.liked);
        assert_eq!(player.actions, vec![Action::Mark(12, "liked".into(), true)]);
    }

    #[test]
    fn rail_and_keyboard_actions_dont_toggle_transport() {
        let (mut player, ctx) = harness();
        frame(&mut player, &ctx, 0., vec![]);
        click(&mut player, &ctx, 0.1, pos2(384., 397.));
        assert!(player.scene.pending_click.is_none());
        assert!(player.tasks[0].social.liked);
        let keys = [Key::Z, Key::C, Key::P]
            .into_iter()
            .map(|key| Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            })
            .collect();
        frame(&mut player, &ctx, 0.4, keys);
        assert!(player.scene.pending_comment.is_some());
        assert_eq!(player.scene.flash.unwrap().kind, SocialIcon::Comment);
        frame(&mut player, &ctx, 0.8, vec![]);
        assert!(player.scene.comments.visible());
        assert_eq!(
            player.actions,
            vec![
                Action::Mark(12, "liked".into(), true),
                Action::Mark(12, "liked".into(), false),
                Action::Mark(12, "favorited".into(), true)
            ]
        );
    }

    #[test]
    fn comment_icon_opens_in_place_and_escape_closes_without_leaving_video() {
        let (mut player, ctx) = harness();
        frame(&mut player, &ctx, 0., vec![]);
        click(&mut player, &ctx, 0.1, pos2(384., 474.));
        assert!(player.reading_comments());
        frame(&mut player, &ctx, 0.6, vec![]);
        frame(&mut player, &ctx, 0.9, vec![]);
        assert!(player.scene.comments.visible());
        assert!(player.actions.is_empty());
        assert!(player.scene.pending_click.is_none());
        // A short sheet need not cover the icon that opened it.
        let sheet = player
            .scene
            .comments
            .panel_rect(swipe::layout(ctx.screen_rect()).1);
        frame(
            &mut player,
            &ctx,
            1.,
            vec![
                Event::PointerMoved(sheet.center()),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0., -32.),
                    modifiers: Default::default(),
                },
            ],
        );
        assert_eq!(player.wheel_delta, 0.);
        player.fullscreen = true;
        frame(
            &mut player,
            &ctx,
            1.1,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert!(!player.reading_comments());
        assert!(player.fullscreen);
        assert!(player.actions.is_empty());
    }
}
