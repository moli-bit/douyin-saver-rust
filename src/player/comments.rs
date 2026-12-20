//! The saved first page belongs to a work. Each panel owns its own request
//! and textures so a late response cannot appear on the next video.
use super::art::{text, WHITE};
use crate::{
    download,
    library::comments as cache,
    model::{Comment, Task},
};
use anyhow::{ensure, Context};
use chrono::{DateTime, Local, Utc};
use egui::{
    pos2, vec2, Align, Align2, Color32, CursorIcon, Layout, Rect, RichText, ScrollArea, Sense,
    Stroke, Ui, UiBuilder,
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::Duration,
};

const BG: Color32 = Color32::from_rgb(32, 34, 43);
const SUB: Color32 = Color32::from_rgb(169, 170, 179);
const BODY: Color32 = Color32::from_rgb(235, 236, 241);
const RULE: Color32 = Color32::from_rgb(50, 51, 59);
const ACCENT: Color32 = Color32::from_rgb(255, 93, 126);
struct Batch {
    rows: Vec<Comment>,
    faces: Faces,
}

fn load_comments(
    root: &Path,
    id: &str,
    refresh: bool,
    cancel: &AtomicBool,
    fetch: impl FnOnce() -> anyhow::Result<Vec<Comment>>,
) -> anyhow::Result<Batch> {
    if !refresh {
        // An empty list is a hit. A read error must not silently trigger the network.
        if let Some((batch, rows)) =
            cache::load(root, id).context("本地评论读取失败，请手动刷新")?
        {
            let faces = Faces::local(root, batch);
            return Ok(Batch { rows, faces });
        }
    }
    ensure!(!cancel.load(Ordering::Relaxed), "已取消");
    let rows = fetch()?;
    ensure!(!cancel.load(Ordering::Relaxed), "已取消");
    let batch = cache::replace(root, id, &rows).context("本地评论保存失败，请重试")?;
    let mut faces = Faces::default();
    if !cancel.load(Ordering::Relaxed) {
        faces.download(root, batch, &rows);
    }
    Ok(Batch { rows, faces })
}

struct Request {
    stop: Arc<AtomicBool>,
    reply: Receiver<Result<Batch, String>>,
}
impl Drop for Request {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Picture = (String, egui::ColorImage);

// Decode away from the playback thread. The channels and texture handles
// belong to one panel, and are dropped on refresh or selection change.
#[derive(Default)]
struct Faces {
    ready: HashMap<String, egui::TextureHandle>,
    loading: Option<Receiver<Picture>>,
    stop: Arc<AtomicBool>,
}
impl Drop for Faces {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl Faces {
    fn cancel(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.loading = None;
    }
    // Called on the comment worker. A missing image keeps its initial placeholder.
    fn local(root: &Path, batch: i64) -> Self {
        let (tx, rx) = mpsc::channel();
        for (url, bytes) in cache::avatars(root, batch).unwrap_or_default() {
            if let Some(image) = super::avatar(&bytes) {
                let _ = tx.send((url, image));
            }
        }
        let mut faces = Self::default();
        faces.loading = Some(rx);
        faces
    }
    fn download(&mut self, root: &Path, batch: i64, rows: &[Comment]) {
        let urls = Comment::avatar_urls(rows);
        if urls.is_empty() {
            return;
        }
        let urls = Arc::new(urls);
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        for offset in 0..urls.len().min(3) {
            let root = root.to_owned();
            let (stop, urls, tx) = (self.stop.clone(), urls.clone(), tx.clone());
            let _ = thread::Builder::new()
                .name("comment-avatar".into())
                .spawn(move || {
                    for url in urls.iter().skip(offset).step_by(3) {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok(bytes) = download::fetch_image(url) {
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            if let Some(img) = super::avatar(&bytes) {
                                let _ = cache::save_avatar(&root, batch, url, &bytes);
                                if tx.send((url.clone(), img)).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.loading else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok((url, image)) => {
                    self.ready.insert(
                        url,
                        ctx.load_texture("comment-avatar", image, egui::TextureOptions::LINEAR),
                    );
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(80));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.loading = None;
                    return;
                }
            }
        }
    }
}

#[derive(Default)]
enum Content {
    #[default]
    Idle,
    Ready(Vec<Comment>),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Panel {
    opened: Option<f64>,
    content: Content,
    request: Option<Request>,
    refresh_failed: bool,
    list_height: Option<f32>,
    to_top: bool,
    faces: Faces,
}

fn has_id(t: &Task) -> bool {
    (5..=25).contains(&t.work_id.len()) && t.work_id.bytes().all(|b| b.is_ascii_digit())
}

impl Panel {
    pub(super) fn visible(&self) -> bool {
        self.opened.is_some()
    }
    pub(super) fn close(&mut self) {
        self.opened = None;
        self.request = None;
        self.faces.stop.store(true, Ordering::Relaxed);
    }
    pub(super) fn open(&mut self, t: &Task, now: f64) {
        self.opened = Some(now);
        if !matches!(self.content, Content::Ready(_)) {
            self.fetch(t, false);
        }
    }
    fn fetch(&mut self, t: &Task, refresh: bool) {
        self.refresh_failed = false;
        if !has_id(t) {
            self.content = Content::Failed("这条本地记录缺少作品 ID，无法查看评论".into());
            return;
        }
        let (tx, reply) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (cancel, id, album) = (stop.clone(), t.work_id.clone(), t.album);
        if !matches!(self.content, Content::Ready(_)) {
            self.content = Content::Idle;
        }
        self.request = Some(Request { stop, reply });
        if thread::Builder::new()
            .name("public-comments".into())
            .spawn(move || {
                let result = (|| {
                    let path = std::env::current_exe()?;
                    let root = path.parent().context("找不到应用目录")?;
                    load_comments(root, &id, refresh, &cancel, || {
                        download::comments(&id, album, &cancel)
                    })
                })();
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(result.map_err(|error| error.to_string()));
                }
            })
            .is_err()
        {
            self.failed("暂时无法启动评论加载，请稍后重试".into());
        }
    }
    fn failed(&mut self, message: String) {
        self.request = None;
        if matches!(self.content, Content::Ready(_)) {
            self.refresh_failed = true;
        } else {
            self.content = Content::Failed(message);
        }
    }
    fn poll(&mut self) {
        let Some(req) = &self.request else {
            return;
        };
        match req.reply.try_recv() {
            Ok(Ok(batch)) => {
                self.request = None;
                self.to_top = true;
                self.list_height = None;
                self.faces = batch.faces;
                self.content = Content::Ready(batch.rows);
            }
            Ok(Err(err)) => self.failed(err),
            Err(TryRecvError::Empty) => (),
            Err(TryRecvError::Disconnected) => self.failed("评论加载中断，请重试".into()),
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, scene: Rect, seek_y: f32, t: &Task, now: f64) {
        let Some(start) = self.opened else {
            return;
        };
        self.poll();
        self.faces.poll(ui.ctx());
        let dt = ((now - start) / 0.20).clamp(0., 1.) as f32;
        if dt < 1. || self.request.is_some() {
            ui.ctx()
                .request_repaint_after(Duration::from_millis(if dt < 1. { 16 } else { 65 }));
        }
        let wide = is_wide(scene);
        let target = self.panel_rect(scene);
        let offset = if wide {
            vec2(target.width(), 0.)
        } else {
            vec2(0., target.height())
        };
        let panel = target.translate(offset * (1. - dt).powi(3));
        let shade = if wide {
            Rect::from_min_max(scene.min, panel.left_bottom())
        } else {
            Rect::from_min_max(scene.min, panel.right_top())
        };
        ui.painter()
            .rect_filled(scene, 0, Color32::from_black_alpha((dt * 80.) as u8));
        if ui
            .interact(shade, ui.id().with("dismiss-comments"), Sense::click())
            .clicked()
        {
            self.close();
            return;
        }
        if dt == 0. {
            return;
        }
        // The scene stops at the seek bar's hit area. Paint through to the
        // track, but keep scrolling and comment gestures out of that area.
        let mut background = panel;
        if !wide {
            background.max.y = seek_y;
        }
        let corners = egui::CornerRadius {
            nw: 16,
            ne: if wide { 0 } else { 16 },
            sw: 0,
            se: 0,
        };
        ui.painter().rect_filled(background, corners, BG);
        let mut sheet = ui.new_child(
            UiBuilder::new()
                .id_salt(("comments", t.id))
                .max_rect(panel)
                .layout(Layout::top_down(Align::Min)),
        );
        sheet.set_clip_rect(scene.intersect(panel));
        let ui = &mut sheet;
        let narrow = panel.width() < 340.;
        let margin = if narrow { 12. } else { 18. };
        let p = ui.painter();
        let header = panel.top() + HEADER;
        p.line_segment(
            [pos2(panel.left(), header), pos2(panel.right(), header)],
            Stroke::new(1., RULE),
        );
        let center = panel.top() + 26.;
        let header_label = match &self.content {
            Content::Ready(rows) if !rows.is_empty() => format!("公开评论   {}", row_count(rows)),
            _ => "公开评论".to_owned(),
        };
        text(
            p,
            pos2(panel.left() + margin, center),
            Align2::LEFT_CENTER,
            &header_label,
            17.,
            WHITE,
            false,
        );
        let cross = pos2(panel.right() - margin - 12., center);
        let close = ui
            .interact(
                Rect::from_center_size(cross, vec2(32., 32.)),
                ui.id().with("close"),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("收起评论  P / Esc");
        p.circle_filled(
            cross,
            12.,
            if close.hovered() {
                Color32::from_gray(80)
            } else {
                RULE
            },
        );
        for sign in [-1., 1.] {
            let v = vec2(4.6, sign * 4.6);
            p.line_segment([cross - v, cross + v], Stroke::new(1.5, WHITE));
        }
        if close.clicked() {
            self.close();
            return;
        }
        if self.request.is_some() {
            if matches!(self.content, Content::Ready(_)) {
                text(
                    p,
                    pos2(cross.x - 51., center),
                    Align2::CENTER_CENTER,
                    "刷新中",
                    13.5,
                    SUB,
                    false,
                );
            }
        } else if has_id(t) {
            let (label, color, x) = if self.refresh_failed {
                ("刷新失败，重试", ACCENT, cross.x - 79.)
            } else {
                ("刷新", SUB, cross.x - 51.)
            };
            if link(ui, pos2(x, center), label, color) {
                self.fetch(t, true);
            }
        }
        let list = Rect::from_min_max(
            pos2(panel.left() + margin, header + 1.),
            pos2(panel.right() - margin, panel.bottom() - 1.),
        );
        let mut body = ui.new_child(
            UiBuilder::new()
                .max_rect(list)
                .layout(Layout::top_down(Align::Min)),
        );
        body.set_clip_rect(list.intersect(ui.clip_rect()));
        let body = &mut body;
        match &self.content {
            Content::Ready(rows) if !rows.is_empty() => {
                let mut scroll = ScrollArea::vertical()
                    .id_salt("comments-list")
                    .drag_to_scroll(true)
                    .auto_shrink([false, false]);
                if std::mem::take(&mut self.to_top) {
                    scroll = scroll.vertical_scroll_offset(0.);
                }
                let output = scroll.show(body, |ui| {
                    // Selectable labels claim drag gestures before the scroll
                    // area. Keep names, comment text and timestamps inert here.
                    ui.style_mut().interaction.selectable_labels = false;
                    ui.spacing_mut().item_spacing = vec2(9., 5.);
                    ui.add_space(15.);
                    let timestamp = Utc::now().timestamp();
                    for (i, row) in rows.iter().enumerate() {
                        comment_row(ui, row, i, false, narrow, &self.faces, timestamp);
                        for (j, reply) in row.replies.iter().enumerate() {
                            ui.add_space(9.);
                            ui.horizontal_top(|ui| {
                                ui.add_space(if narrow { 36. } else { 47. });
                                comment_row(
                                    ui,
                                    reply,
                                    i + j + 1,
                                    true,
                                    narrow,
                                    &self.faces,
                                    timestamp,
                                );
                            });
                        }
                        ui.add_space(17.);
                    }
                });
                let measured = output.content_size.y.ceil();
                if !wide && self.list_height != Some(measured) {
                    self.list_height = Some(measured);
                    body.ctx().request_repaint();
                }
            }
            Content::Idle if self.request.is_some() => {
                let c = list.center();
                body.put(
                    Rect::from_center_size(c - vec2(0., 17.), vec2(22., 22.)),
                    egui::Spinner::new().color(ACCENT),
                );
                text(
                    body.painter(),
                    c + vec2(0., 15.),
                    Align2::CENTER_CENTER,
                    "正在读取公开评论…",
                    14.,
                    SUB,
                    false,
                );
            }
            state => {
                let label = match state {
                    Content::Failed(s) => s.as_str(),
                    _ => "暂无公开评论",
                };
                body.vertical_centered(|ui| {
                    ui.add_space((list.height() / 2. - 23.).max(4.));
                    ui.add(egui::Label::new(RichText::new(label).size(14.).color(SUB)).wrap());
                });
            }
        }
    }

    pub(super) fn panel_rect(&self, scene: Rect) -> Rect {
        let mut panel = scene;
        if is_wide(scene) {
            panel.min.x = scene.right() - (scene.width() * 0.32).clamp(345., 460.);
        } else {
            let list = match &self.content {
                // Estimate only the first frame. Use the actual wrapped text and
                // reply heights from the scroll area once it has been laid out.
                Content::Ready(rows) if !rows.is_empty() => self
                    .list_height
                    .unwrap_or_else(|| 15. + 105. * row_count(rows) as f32),
                _ => 100.,
            };
            let limit = (scene.height() * 0.46).max(210.).min(scene.height());
            panel.min.y = scene.bottom() - (HEADER + 2. + list).min(limit);
        }
        panel
    }
}

const HEADER: f32 = 51.;

fn row_count(rows: &[Comment]) -> usize {
    rows.iter().map(|row| 1 + row.replies.len()).sum()
}

fn is_wide(scene: Rect) -> bool {
    scene.width() >= 760. && scene.width() > scene.height()
}

fn link(ui: &Ui, c: egui::Pos2, label: &str, color: Color32) -> bool {
    let size = vec2(14. * label.chars().count() as f32 + 10., 32.);
    let response = ui
        .interact(
            Rect::from_center_size(c, size),
            ui.id().with(label),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    text(
        ui.painter(),
        c,
        Align2::CENTER_CENTER,
        label,
        13.5,
        if response.hovered() { WHITE } else { color },
        false,
    );
    response.clicked()
}

fn time_and_region(row: &Comment, now: i64) -> String {
    let mut pieces = Vec::new();
    if let Some(dt) = DateTime::from_timestamp(row.created_at, 0).filter(|_| row.created_at > 0) {
        let age = now.saturating_sub(row.created_at);
        pieces.push(match age {
            ..=59 => "刚刚".to_string(),
            60..=3599 => format!("{}分钟前", age / 60),
            3600..=86399 => format!("{}小时前", age / 3600),
            86400..=604799 => format!("{}天前", age / 86400),
            _ => dt.with_timezone(&Local).format("%Y-%m-%d").to_string(),
        });
    }
    if !row.location.is_empty() {
        pieces.push(row.location.clone());
    }
    pieces.join(" · ")
}

// These outlines intentionally have no click regions, hover states or actions.
fn reactions(ui: &mut Ui, likes: Option<u64>) {
    use super::art::cubic;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 21.), Sense::hover());
    if !ui.is_rect_visible(r) {
        return;
    }
    let scale = (r.width() / 200.).clamp(0.72, 1.);
    let (x, y) = (r.left(), r.center().y);
    let p = ui.painter();
    let pos = |dx: f32, dy: f32| pos2(x + dx * scale, y + dy * scale);
    let pen = Stroke::new(1.45 * scale, SUB);
    let stroke = |v| p.add(egui::Shape::line(v, pen));
    let label = |dx, s: &str| {
        text(
            p,
            pos(dx, 0.),
            Align2::LEFT_CENTER,
            s,
            13. * scale,
            SUB,
            false,
        )
    };
    let mut bubble = vec![pos(7., -5.)];
    cubic(&mut bubble, pos(15., -5.), pos(15., 2.), pos(7.8, 6.));
    bubble.push(pos(7.8, 4.2));
    cubic(&mut bubble, pos(-1.5, 4.6), pos(-1.5, -5.), pos(7., -5.));
    stroke(bubble);
    label(16., "回复");
    let mut share = vec![pos(55., 5.)];
    cubic(&mut share, pos(55., 0.), pos(57., -3.), pos(63., -3.));
    share.extend([pos(63., -5.5), pos(68., -0.7), pos(63., 4.), pos(63., 1.5)]);
    cubic(&mut share, pos(59., 1.5), pos(57., 2.), pos(55., 5.));
    stroke(share);
    label(72., "分享");
    let heart = |dx: f32, broken: bool| {
        let h = |u, v| pos(dx + u, v);
        let mut pts = vec![h(0., -3.5)];
        cubic(&mut pts, h(-3., -8.), h(-11., -3.), h(0., 5.5));
        cubic(&mut pts, h(11., -3.), h(3., -8.), h(0., -3.5));
        stroke(pts);
        if broken {
            stroke(vec![h(0., -4.), h(1.2, -1.7), h(-0.9, 0.), h(0.8, 2.4)]);
        }
    };
    heart(117., false);
    let count = likes
        .filter(|n| *n > 0)
        .map(|n| super::controls::counter(Some(n), ""))
        .unwrap_or_default();
    label(128., &count);
    heart(142. + count.chars().count() as f32 * 8., true);
}
fn comment_row(
    ui: &mut Ui,
    row: &Comment,
    index: usize,
    reply: bool,
    narrow: bool,
    faces: &Faces,
    now: i64,
) {
    let size = match (narrow, reply) {
        (true, true) => 22.,
        (true, false) => 27.,
        (false, true) => 31.,
        _ => 38.,
    };
    let name = if row.author.trim().is_empty() {
        "抖音用户"
    } else {
        row.author.trim()
    };
    ui.horizontal_top(|ui| {
        let (box_, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        if let Some(texture) = faces.ready.get(&row.avatar_url) {
            egui::Image::new((texture.id(), box_.size()))
                .corner_radius((size / 2.).ceil() as u8)
                .paint_at(ui, box_);
        } else {
            let colors = [
                (122, 74, 103),
                (62, 103, 131),
                (72, 110, 101),
                (101, 84, 139),
                (138, 93, 74),
            ];
            let (r, g, b) = colors[index % colors.len()];
            ui.painter()
                .circle_filled(box_.center(), size / 2., Color32::from_rgb(r, g, b));
            let first = name
                .trim_start_matches('@')
                .chars()
                .next()
                .unwrap_or('抖')
                .to_string();
            text(
                ui.painter(),
                box_.center(),
                Align2::CENTER_CENTER,
                &first,
                14.,
                WHITE,
                false,
            );
        }
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 5.).max(40.));
            ui.add(egui::Label::new(RichText::new(name).color(SUB).size(13.)).truncate());
            ui.add(egui::Label::new(RichText::new(&row.text).color(BODY).size(15.)).wrap());
            let meta = time_and_region(row, now);
            if !meta.is_empty() {
                ui.label(RichText::new(meta).color(SUB).size(12.5));
            }
            ui.add_space(1.);
            reactions(ui, row.likes);
        });
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2, TouchPhase};

    // Match egui-winit: one finger generates both touch and pointer events.
    fn gesture(pos: Pos2, phase: TouchPhase, touch: bool) -> Vec<Event> {
        let mut events = Vec::new();
        if touch {
            events.push(Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(1),
                phase,
                pos,
                force: None,
            });
        }
        if phase != TouchPhase::End {
            events.push(Event::PointerMoved(pos));
        }
        if phase != TouchPhase::Move {
            events.push(Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: phase == TouchPhase::Start,
                modifiers: Default::default(),
            });
        }
        if touch && phase == TouchPhase::End {
            events.push(Event::PointerGone);
        }
        events
    }

    // Measure the position of the same rendered comment each frame. This also
    // makes the press land on the text itself, rather than an empty row gap.
    fn list_frame(size: egui::Vec2) -> impl FnMut(Vec<Event>) -> Pos2 {
        let ctx = egui::Context::default();
        let scene = Rect::from_min_size(Pos2::ZERO, size);
        let rows = (0..18)
            .map(|i| Comment {
                author: "reader".into(),
                text: format!("drag target {i}"),
                ..Default::default()
            })
            .collect();
        let mut panel = Panel {
            content: Content::Ready(rows),
            opened: Some(0.),
            ..Default::default()
        };
        let mut now = 1.;
        move |events| {
            now += 1. / 60.;
            let input = egui::RawInput {
                screen_rect: Some(scene),
                time: Some(now),
                events,
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        panel.show(ui, scene, scene.bottom(), &Task::default(), now);
                    });
            });
            assert!(panel.visible());
            output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "drag target 1" => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .expect("second comment should be visible")
        }
    }

    #[test]
    fn drag_on_comment_text_scrolls_in_both_directions() {
        for touch in [false, true] {
            for size in [vec2(420., 720.), vec2(1280., 720.)] {
                let mut frame = list_frame(size);
                frame(vec![]);
                let start = frame(vec![]);
                let up = start - vec2(0., 62.);
                let down = up + vec2(0., 42.);
                frame(gesture(start, TouchPhase::Start, touch));
                frame(gesture(up, TouchPhase::Move, touch));
                let first = frame(vec![]);
                frame(gesture(down, TouchPhase::Move, touch));
                let second = frame(vec![]);
                frame(gesture(down, TouchPhase::End, touch));
                assert!(
                    (start.y - first.y - 62.).abs() < 1.,
                    "touch={touch} size={size:?} up={}",
                    start.y - first.y
                );
                assert!(
                    (second.y - first.y - 42.).abs() < 1.,
                    "touch={touch} size={size:?} down={}",
                    second.y - first.y
                );
            }
        }
    }

    #[test]
    fn wheel_over_comment_text_scrolls_the_panel() {
        let mut frame = list_frame(vec2(420., 720.));
        frame(vec![]);
        let start = frame(vec![]);
        frame(vec![
            Event::PointerMoved(start),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0., -60.),
                modifiers: Default::default(),
            },
        ]);
        for _ in 0..8 {
            frame(vec![]);
        }
        let offset = start.y - frame(vec![]).y;
        assert!(offset > 30., "wheel offset {offset}");
        frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0., 2.),
            modifiers: Default::default(),
        }]);
        for _ in 0..8 {
            frame(vec![]);
        }
        let remaining = start.y - frame(vec![]).y;
        assert!(
            remaining < offset - 20.,
            "wheel reverse {offset} -> {remaining}"
        );
    }

    #[test]
    fn public_region_and_time_display_only_when_available() {
        let mut row = Comment::default();
        let now = 1_800_000_000;
        assert_eq!(time_and_region(&row, now), "");
        row.location = "辽宁".into();
        assert_eq!(time_and_region(&row, now), "辽宁");
        row.created_at = now - 89_100;
        assert_eq!(time_and_region(&row, now), "1天前 · 辽宁");
        row.location.clear();
        row.created_at = now - 8 * 3600;
        assert_eq!(time_and_region(&row, now), "8小时前");
    }

    #[test]
    fn avatar_upload_survives_reopen_but_is_released_on_selection_change() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut panel = Panel::default();
        panel.faces.loading = Some(rx);
        let row = Comment {
            avatar_url: "fixture".into(),
            author: "测试".into(),
            text: "示例".into(),
            ..Default::default()
        };
        let image = egui::ColorImage::new([16, 16], Color32::WHITE);
        tx.send(("fixture".into(), image)).unwrap();
        drop(tx);
        panel.faces.poll(&ctx);
        assert!(panel.faces.ready.contains_key("fixture"));
        panel.content = Content::Ready(vec![row]);
        panel.close();
        panel.open(&Task::default(), 1.);
        assert!(panel.faces.ready.contains_key("fixture"));
        assert!(panel.faces.loading.is_none());
        let previous = panel.faces.stop.clone();
        drop(panel);
        assert!(previous.load(Ordering::Relaxed));
    }

    #[test]
    fn local_comments_skip_network_even_after_restart_or_failed_refresh() -> anyhow::Result<()> {
        use crate::library;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        library::init(root)?;
        let id = "7222211115551111111";
        let path = library::author_dir(root, "123456", "作者")?.join("视频.mp4");
        std::fs::write(&path, b"test")?;
        library::remember(
            root,
            &Task {
                work_id: id.into(),
                author: "作者".into(),
                author_uid: "123456".into(),
                state: "done".into(),
                path: Some(path),
                ..Task::default()
            },
        )?;
        let cancel = AtomicBool::new(false);
        let local = || {
            load_comments(root, id, false, &cancel, || {
                panic!("unexpected network request")
            })
        };
        let rows = vec![Comment {
            text: "first".into(),
            ..Comment::default()
        }];
        assert_eq!(
            load_comments(root, id, false, &cancel, || Ok(rows.clone()))?.rows,
            rows
        );
        library::init(root)?;
        assert_eq!(local()?.rows, rows);
        assert!(load_comments(root, id, true, &cancel, || anyhow::bail!("offline")).is_err());
        assert_eq!(local()?.rows, rows);
        assert!(load_comments(root, id, true, &cancel, || {
            cancel.store(true, Ordering::Relaxed);
            Ok(vec![])
        })
        .is_err());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(local()?.rows, rows);
        load_comments(root, id, true, &cancel, || Ok(vec![]))?;
        assert!(local()?.rows.is_empty());

        let batch = cache::replace(
            root,
            id,
            &[Comment {
                avatar_url: "known".into(),
                replies: vec![Comment {
                    avatar_url: "missing".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        )?;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(16, 16).write_to(&mut png, image::ImageFormat::Png)?;
        cache::save_avatar(root, batch, "known", &png.into_inner())?;
        let mut faces = local()?.faces;
        faces.poll(&egui::Context::default());
        assert!(faces.loading.is_none());
        assert!(faces.ready.contains_key("known"));
        assert!(!faces.ready.contains_key("missing"));
        Ok(())
    }

    #[test]
    fn pending_request_is_cancelled_when_closing_and_cannot_leak_into_another_video() {
        let (tx, reply) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut panel = Panel {
            opened: Some(1.),
            request: Some(Request {
                stop: stop.clone(),
                reply,
            }),
            ..Default::default()
        };
        panel.close();
        assert!(stop.load(Ordering::Relaxed));
        assert!(tx.send(Err("late".into())).is_err());
        panel.open(&Task::default(), 2.);
        panel.poll();
        assert!(matches!(&panel.content,Content::Failed(s) if s.contains("作品 ID")));
    }

    #[test]
    fn received_comments_can_be_reopened_for_current_video_without_another_request() {
        let (tx, reply) = mpsc::channel();
        let mut panel = Panel {
            opened: Some(1.),
            request: Some(Request {
                stop: Arc::default(),
                reply,
            }),
            ..Default::default()
        };
        let rows = vec![Comment {
            author: "小张".into(),
            text: "景色不错".into(),
            ..Default::default()
        }];
        assert!(tx
            .send(Ok(Batch {
                rows: rows.clone(),
                faces: Faces::default()
            }))
            .is_ok());
        panel.poll();
        panel.failed("offline".into());
        assert!(panel.refresh_failed);
        panel.close();
        panel.open(&Task::default(), 2.);
        assert!(panel.visible());
        assert!(matches!(&panel.content,Content::Ready(v) if v==&rows));
    }

    #[test]
    fn portrait_fits_wrapped_comments_and_paints_to_the_seek_track() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(420., 800.));
        let (scale, scene) = super::super::swipe::layout(screen);
        let seek_y = screen.bottom() - 45. * scale;
        let height = |text: &str| {
            let ctx = egui::Context::default();
            let mut panel = Panel {
                opened: Some(0.),
                content: Content::Ready(vec![Comment {
                    text: text.into(),
                    ..Default::default()
                }]),
                ..Default::default()
            };
            let mut render = || {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            panel.show(ui, scene, seek_y, &Task::default(), 1.);
                        });
                })
            };
            render();
            let output = render();
            let sheet = panel.panel_rect(scene);
            assert_eq!(sheet.bottom(), scene.bottom());
            let painted = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == BG => Some(r.rect.intersect(s.clip_rect)),
                _ => None,
            });
            let painted = painted.expect("comment sheet background");
            assert_eq!(painted.top(), sheet.top());
            assert_eq!(painted.bottom(), seek_y);
            sheet.height()
        };
        let short = height("one");
        assert!(short < 220.);
        assert!(height(&"wrapped text ".repeat(15)) > short);
        assert!(Panel::default().panel_rect(scene).height() < 180.);
    }

    #[test]
    fn sheet_keeps_video_visible_and_list_scrollable() {
        let panel = Panel {
            content: Content::Ready(vec![Comment::default(); 20]),
            ..Default::default()
        };
        for (w, h, wide) in [
            (265., 335., false),
            (510., 855., false),
            (1366., 710., true),
        ] {
            let scene = Rect::from_min_size(pos2(0., 0.), vec2(w, h));
            let sheet = panel.panel_rect(scene);
            assert!(scene.expand(0.1).contains_rect(sheet));
            assert!(sheet.height() > 205.);
            if wide {
                assert!(sheet.left() > w / 2.);
                assert_eq!(sheet.height(), h);
            } else {
                assert!(sheet.top() > 0.);
                assert!(sheet.height() <= (h * 0.46).max(210.) + 0.1);
            }
        }
    }
}
