mod fonts;
#[cfg(test)]
mod retry_tests;

use super::*;
use egui::{
    pos2, vec2, Align, Align2, Button, Color32 as Color, Context as Ctx, FontId, Frame, Layout,
    Margin, Pos2, Rect, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui,
};
const BLUE: Color = Color::from_rgb(48, 83, 229);
const BG: Color = Color::from_rgb(244, 246, 252);
const SOFT: Color = Color::from_rgb(237, 242, 255);
const INK: Color = Color::from_rgb(22, 34, 60);
const DIM: Color = Color::from_rgb(93, 110, 144);
const MUTE: Color = Color::from_rgb(148, 162, 188);
const EDGE: Color = Color::from_rgb(217, 226, 244);
const RED: Color = Color::from_rgb(201, 50, 63);
const WHITE: Color = Color::WHITE;
const GAP: f32 = 12.;

pub fn setup(ctx: &Ctx) {
    ctx.set_fonts(fonts::definitions());
    ctx.options_mut(|o| o.line_scroll_speed = 85.);
    ctx.set_visuals(egui::Visuals::light());
    ctx.style_mut(|s| {
        s.visuals.override_text_color = Some(INK);
        s.visuals.window_fill = WHITE;
        s.visuals.extreme_bg_color = Color::from_rgb(249, 250, 254);
        s.visuals.widgets.inactive.bg_fill = WHITE;
        s.visuals.widgets.inactive.bg_stroke = Stroke::new(1., EDGE);
        s.visuals.widgets.hovered.bg_fill = SOFT;
        s.visuals.widgets.hovered.bg_stroke = Stroke::new(1., BLUE);
        s.visuals.selection.bg_fill = BLUE;
        s.visuals.selection.stroke = Stroke::new(1., WHITE);
        s.visuals.hyperlink_color = BLUE;
        s.spacing.item_spacing = vec2(10., 7.);
        s.spacing.interact_size.y = 27.;
        s.spacing.icon_width = 17.;
        s.spacing.button_padding = vec2(9., 4.);
        s.text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(15.));
        s.text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(15.));
    });
}

fn button(ui: &mut Ui, label: &str, w: f32, kind: u8) -> Response {
    let (bg, fg, line) = match kind {
        1 => (BLUE, WHITE, BLUE),
        2 => (SOFT, BLUE, SOFT),
        3 => (RED, WHITE, RED),
        _ => (WHITE, INK, EDGE),
    };
    ui.add_sized(
        [w, 33.],
        Button::new(RichText::new(label).color(fg).size(15.))
            .corner_radius(8)
            .stroke(Stroke::new(1., line))
            .fill(bg),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}
fn text(ui: &Ui, p: Pos2, anchor: Align2, label: &str, size: f32, color: Color) {
    ui.painter()
        .text(p, anchor, label, FontId::proportional(size), color);
}
fn line_text(ui: &Ui, r: Rect, label: &str, size: f32, color: Color, align: Align) {
    let mut job = egui::text::LayoutJob::simple_singleline(
        label
            .chars()
            .take(180)
            .collect::<String>()
            .replace(['\n', '\r'], " "),
        FontId::proportional(size),
        color,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(r.width().max(1.));
    let galley = ui.painter().layout_job(job);
    let x = match align {
        Align::Min => r.left(),
        Align::Center => r.center().x - galley.size().x / 2.,
        Align::Max => r.right() - galley.size().x,
    };
    ui.painter()
        .galley(pos2(x, r.center().y - galley.size().y / 2.), galley, color);
}
fn panel() -> Frame {
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1., EDGE))
        .inner_margin(Margin::symmetric(17, 10))
        .corner_radius(14)
}
fn heading(ui: &mut Ui, label: &str, size: f32) {
    ui.label(RichText::new(label).strong().size(size).color(INK));
}

impl App {
    pub fn draw(&mut self, ctx: &Ctx) {
        if self.prompt.is_none() {
            if !self.history.all && !ctx.wants_keyboard_input() {
                if let Some(value) = ctx.input(|i| {
                    i.events.iter().find_map(|event| match event {
                        egui::Event::Paste(value) => Some(value.clone()),
                        _ => None,
                    })
                }) {
                    self.share = value;
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11))
                || (self.full
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
            {
                self.toggle_full(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter)) {
                let r = self.paste(true);
                self.report(r);
            }
        }
        let margin = if ctx.screen_rect().width() > 900. {
            24
        } else {
            14
        };
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(margin, 13)),
            )
            .show(ctx, |ui| {
                if !self.history.all {
                    self.header(ui);
                    ui.add_space(4.);
                    self.input(ui);
                    ui.add_space(3.);
                }
                self.toolbar(ui);
                if self.history.all {
                    self.filter(ui);
                }
                let space = ui.available_height() - 31.;
                let act = ui
                    .allocate_ui(vec2(ui.available_width(), space.max(70.)), |ui| {
                        self.grid(ui, space)
                    })
                    .inner;
                if let Some((id, action)) = act {
                    let r = self.card_action(id, action);
                    self.report(r);
                }
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 22.), Sense::hover());
                let tip = if self.workers.refreshing {
                    "正在更新作者目录…"
                } else if !self.notice.is_empty() {
                    &self.notice
                } else if self.history.all {
                    "按下载日期、作者、作品 ID、描述或分辨率查询"
                } else {
                    "默认下载最高分辨率，按作者 UID 归档"
                };
                let mut left = r;
                let current = self.workers.active.last();
                if r.width() > 760. || current.is_some() {
                    let mut right = r;
                    right.min.x = r.right() - 280.;
                    left.max.x = right.left() - 8.;
                    line_text(
                        ui,
                        right,
                        current.map_or("按作品 ID 去重  ·  同名文件自动编号", |job| {
                            &job.task.message
                        }),
                        13.,
                        if current.is_some() { BLUE } else { DIM },
                        Align::Max,
                    );
                }
                line_text(
                    ui,
                    left,
                    tip,
                    13.5,
                    if self.notice.is_empty() { DIM } else { BLUE },
                    Align::Min,
                );
                if !self.notice.is_empty() {
                    ui.interact(left, ui.id().with("status"), Sense::hover())
                        .on_hover_text(&self.notice);
                }
            });
        if self.zoom_dirty && !ctx.input(|i| i.pointer.any_down()) {
            self.zoom_dirty = false;
            self.report(self.settings.save(&self.root));
        }
        self.dialog(ctx);
    }
    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((self.icon.id(), vec2(41., 41.))));
            heading(
                ui,
                NAME,
                if ui.available_width() < 690. {
                    21.
                } else {
                    24.
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, "打开保存目录", 125., 0).clicked() {
                    self.report(platform::open(&self.root));
                }
                for (text, file) in [("作品记录", "作品记录.json"), ("下载日志", "下载日志.txt")]
                {
                    if button(ui, text, 89., 0).clicked() {
                        if self.history.total == 0 {
                            self.notice = "暂无下载记录".into();
                        } else {
                            self.report(
                                library::export(&self.root)
                                    .and_then(|_| platform::open(&self.root.join(file))),
                            );
                        }
                    }
                }
            });
        });
    }
    fn input(&mut self, ui: &mut Ui) {
        panel().show(ui, |ui| {
            ui.horizontal(|ui| {
                heading(ui, "分享内容", 17.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link("清空").clicked() {
                        self.share.clear();
                        self.notice.clear();
                    }
                    ui.add_space(6.);
                    let automatic = ui
                        .checkbox(&mut self.settings.auto, "复制新链接自动下载")
                        .on_hover_text("剪贴板变化时，先查链接，再查作品 ID，跳过已下载的作品")
                        .changed();
                    let ask = ui
                        .checkbox(&mut self.settings.prompt, "激活时提示下载")
                        .on_hover_text("切回下载器时检测剪贴板里的抖音作品链接")
                        .changed();
                    if automatic || ask {
                        self.seq = platform::sequence();
                        self.report(self.settings.save(&self.root));
                    }
                });
            });
            let short = ui.ctx().screen_rect().height() < 710.;
            Frame::new()
                .fill(Color::from_rgb(249, 250, 254))
                .stroke(Stroke::new(1., EDGE))
                .corner_radius(9)
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    let h = if short { 37. } else { 62. };
                    ScrollArea::vertical()
                        .max_height(h)
                        .min_scrolled_height(h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.share)
                                    .frame(false)
                                    .desired_rows(if short { 2 } else { 3 })
                                    .desired_width(f32::INFINITY)
                                    .hint_text("粘贴抖音分享文案、视频或图文链接"),
                            );
                        });
                });
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Ctrl + V 粘贴    ·    Ctrl + Enter 下载")
                        .color(DIM)
                        .size(14.),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let name = if self.share.trim().is_empty() {
                        "粘贴并下载"
                    } else {
                        "开始下载"
                    };
                    if button(ui, name, 144., 1).clicked() {
                        let r = self.paste(true);
                        self.report(r);
                    }
                    if button(ui, "粘贴", 90., 0).clicked() {
                        let r = self.paste(false);
                        self.report(r);
                    }
                });
            });
        });
    }
    fn toggle_full(&mut self, ctx: &Ctx) {
        self.full = !self.full;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.full));
    }
    fn toolbar(&mut self, ui: &mut Ui) {
        let all = self.history.all;
        let small = ui.available_width() < 950.;
        let narrow = ui.available_width() < 760.;
        ui.horizontal(|ui| {
            heading(ui, if all { "下载历史" } else { "下载任务" }, 19.);
            let count = self.history.rows.iter().filter(|(_, v)| *v).count();
            let stat = if all {
                format!("共 {} 条", self.history.total)
            } else if small {
                format!("进行中 {}", self.workers.active.len())
            } else {
                format!(
                    "进行中 {}   /   已完成 {}",
                    self.workers.active.len(),
                    count
                )
            };
            ui.label(RichText::new(stat).color(DIM).size(14.));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(
                    ui,
                    if all { "返回任务" } else { "全部" },
                    if all { 94. } else { 67. },
                    2,
                )
                .clicked()
                {
                    self.history.all = !all;
                    self.history.page = 0;
                    self.history.scroll_top = true;
                    self.history.hidden.clear();
                    self.notice.clear();
                    self.reload();
                }
                if !all
                    && ui
                        .link("清除已结束")
                        .on_hover_text("仅清空当前列表，可在“全部”内查看历史记录")
                        .clicked()
                {
                    self.history
                        .hidden
                        .extend(self.history.rows.iter().map(|(t, _)| t.id));
                    self.history.rows.clear();
                }
                if !all
                    && ui
                        .add_enabled_ui(!self.workers.refreshing && !self.quitting, |ui| {
                            button(ui, "一键重试", 86., 2)
                        })
                        .inner
                        .on_hover_text(
                            "重试全部历史中的失败作品，自动跳过重复、已完成、已取消和排队中的作品",
                        )
                        .clicked()
                {
                    let result = self.retry_failed();
                    self.report(result);
                }
                if button(
                    ui,
                    if self.full { "退出全屏" } else { "全屏" },
                    if self.full { 89. } else { 68. },
                    0,
                )
                .on_hover_text("F11")
                .clicked()
                {
                    self.toggle_full(ui.ctx());
                }
                let width = if narrow {
                    48.
                } else if small {
                    75.
                } else {
                    112.
                };
                ui.allocate_ui_with_layout(
                    vec2(width + 90., 34.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().slider_width = width;
                        ui.spacing_mut().item_spacing.x = 6.;
                        let value = &mut self.settings.size;
                        let before = *value;
                        if button(ui, "−", 32., 0).clicked() {
                            *value = (*value - 22.).max(156.);
                        }
                        ui.add(
                            egui::Slider::new(value, 156.0..=380.0)
                                .step_by(1.)
                                .trailing_fill(true)
                                .show_value(false),
                        )
                        .on_hover_text("调整缩略图大小");
                        if button(ui, "+", 32., 0).clicked() {
                            *value = (*value + 22.).min(380.);
                        }
                        if before != *value {
                            self.zoom_dirty = true;
                        }
                    },
                );
                if !small {
                    ui.label(RichText::new("缩略图").color(DIM).size(14.));
                }
            });
        });
    }
    fn filter(&mut self, ui: &mut Ui) {
        let h = &mut self.history;
        let mut reload = false;
        let pages = h.total.div_ceil(PAGE).max(1);
        panel().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let old = h.day.clone();
                egui::ComboBox::from_id_salt("date")
                    .width(133.)
                    .selected_text(if h.day.is_empty() {
                        "全部日期"
                    } else {
                        &h.day
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut h.day, String::new(), "全部日期");
                        for day in &h.days {
                            ui.selectable_value(&mut h.day, day.clone(), day);
                        }
                    });
                let width = (ui.available_width() - 446.).clamp(158., 400.);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut h.query)
                        .desired_width(width)
                        .hint_text("作者、描述、作品 ID 或链接"),
                );
                if button(ui, "查询", 61., 1).clicked()
                    || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || h.day != old
                {
                    h.keyword = h.query.clone();
                    h.page = 0;
                    reload = true;
                }
                if ui.link("重置").clicked() {
                    h.query.clear();
                    h.keyword.clear();
                    h.day.clear();
                    h.page = 0;
                    reload = true;
                }
                ui.add_space(5.);
                if ui.add_enabled(h.page > 0, Button::new("上一页")).clicked() {
                    h.page -= 1;
                    reload = true;
                }
                ui.label(format!("{} / {pages}", h.page + 1));
                if ui
                    .add_enabled(h.page + 1 < pages, Button::new("下一页"))
                    .clicked()
                {
                    h.page += 1;
                    reload = true;
                }
            });
        });
        if reload {
            h.scroll_top = true;
            self.reload();
        }
    }

    fn grid(&mut self, ui: &mut Ui, space: f32) -> Option<(i64, Click)> {
        let running = if self.history.all {
            0
        } else {
            self.workers.active.len()
        };
        let n = self.history.rows.len() + running;
        if n == 0 {
            let (r, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), space.max(60.)), Sense::hover());
            ui.painter().rect_filled(r, 14, WHITE);
            ui.painter()
                .rect_stroke(r, 14, Stroke::new(1., EDGE), StrokeKind::Inside);
            let c = r.center();
            if r.height() > 154. {
                ui.painter().rect_filled(
                    Rect::from_center_size(c - vec2(0., 36.), vec2(62., 54.)),
                    15,
                    SOFT,
                );
                arrow(ui, c - vec2(0., 36.), BLUE);
            }
            text(
                ui,
                c + vec2(0., 12.),
                Align2::CENTER_CENTER,
                if self.history.all {
                    "没有符合条件的记录"
                } else {
                    "暂无下载任务"
                },
                18.,
                INK,
            );
            if r.height() > 104. {
                text(
                    ui,
                    c + vec2(0., 40.),
                    Align2::CENTER_CENTER,
                    if self.history.all {
                        "试试其他日期或关键词"
                    } else {
                        "图文按顺序保存，实况照片和动图存为 MP4"
                    },
                    14.,
                    DIM,
                );
            }
            return None;
        }
        ui.spacing_mut().item_spacing.y = GAP;
        let width = ui.available_width() - 14.;
        let cols = (((width + GAP) / (self.settings.size + GAP)).round() as usize)
            .clamp(1, ((width + GAP) / (155. + GAP)) as usize);
        let w = (width + GAP) / cols as f32 - GAP;
        let h = w + 65.;
        let mut scroll = ScrollArea::vertical()
            .id_salt("task-list")
            .auto_shrink([false, false])
            .max_height(space);
        if std::mem::take(&mut self.history.scroll_top) {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        let mut action = None;
        scroll.show_rows(ui, h, n.div_ceil(cols), |ui, range| {
            for row in range {
                let (r, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
                for col in 0..cols {
                    let i = row * cols + col;
                    if i >= n {
                        break;
                    }
                    let (t, ok, frac) = if i < running {
                        let j = &self.workers.active[i];
                        (&j.task, false, Some(j.frac))
                    } else {
                        let (t, ok) = &self.history.rows[i - running];
                        (t, *ok, None)
                    };
                    let cr =
                        Rect::from_min_size(r.min + vec2(col as f32 * (w + GAP), 0.), vec2(w, h));
                    let cover = if ok {
                        self.covers.texture(ui.ctx(), t)
                    } else {
                        None
                    };
                    if let Some(a) = card(ui, cr, t, ok, frac, cover) {
                        action = Some((t.id, a));
                    }
                }
            }
        });
        action
    }
    fn card_action(&mut self, id: i64, a: Click) -> Result<()> {
        if matches!(a, Click::Cancel) {
            if let Some(j) = self.workers.active.iter().find(|j| j.task.id == id) {
                j.stop.store(true, Ordering::Relaxed);
            }
            return Ok(());
        }
        let t = library::load(&self.root, id)?;
        let path = || t.path.as_deref().context("文件缺失，请重新下载");
        match a {
            Click::Play => {
                ensure!(present(&t), "文件缺失，请重新下载");
                self.player.open(self.history.playlist(&self.root)?, id);
            }
            Click::Open => platform::open(path()?)?,
            Click::WorkPage => platform::comment(&t.work_id, t.album)?,
            Click::Locate => platform::locate(path()?)?,
            Click::Music => {
                ensure!(!self.workers.refreshing && !self.quitting, "请稍后再试");
                self.workers.add_music(&t)?;
                self.notice = "已加入图文配乐补下载队列".into();
            }
            Click::Retry => self.submit(&t.url, false)?,
            Click::Refresh => self.workers.refresh(self.root.clone(), t)?,
            Click::Trash => {
                let only = library::record_only(&self.root, &t)?;
                self.prompt = Some(Prompt::Delete(Box::new(t), only));
            }
            Click::Cancel => {}
        }
        Ok(())
    }
    fn dialog(&mut self, ctx: &Ctx) {
        let Some(p) = self.prompt.as_ref() else {
            return;
        };
        let (title, details, ok, danger) = match p {
            Prompt::Clipboard(s) => ("检测到抖音链接，是否下载？", s.clone(), "确定", false),
            Prompt::Delete(t, true) => (
                "删除这条任务记录？",
                format!("{}\n\n只清除本条记录，保留磁盘上的文件。", t.title),
                "删除记录",
                true,
            ),
            Prompt::Delete(t, false) => (
                "删除下载的作品？",
                format!("{}\n\n作品将移入回收站，同时删除对应下载记录。", t.title),
                "移入回收站",
                true,
            ),
            Prompt::Quit => (
                "还有任务正在处理",
                String::from("退出会取消未完成的下载。正在进行的目录更新会先完成。"),
                "退出",
                true,
            ),
        };
        let response = egui::Modal::new(egui::Id::new("confirm"))
            .frame(panel().inner_margin(21))
            .show(ctx, |ui| {
                ui.set_width(365.);
                heading(ui, title, 19.);
                ui.add_space(5.);
                ui.label(RichText::new(details.chars().take(300).collect::<String>()).color(DIM));
                ui.add_space(12.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, ok, 112., if danger { 3 } else { 1 }).clicked() {
                        Some(true)
                    } else if button(ui, "取消", 85., 0).clicked() {
                        Some(false)
                    } else {
                        None
                    }
                })
                .inner
            });
        if response.inner == Some(true) {
            let p = self.prompt.take().unwrap();
            if let Err(e) = self.confirm(p) {
                self.notice = e.to_string();
            }
        } else if response.inner == Some(false) || response.should_close() {
            self.prompt = None;
        }
    }
}
#[derive(Copy, Clone, Debug, PartialEq)]
enum Click {
    Play,
    Music,
    Locate,
    Retry,
    Trash,
    Cancel,
    Open,
    WorkPage,
    Refresh,
}

fn arrow(ui: &Ui, c: Pos2, color: Color) {
    let pen = Stroke::new(2.4, color);
    let draw = |pts: &[[f32; 2]]| {
        ui.painter().add(egui::Shape::line(
            pts.iter().map(|v| c + vec2(v[0], v[1])).collect(),
            pen,
        ))
    };
    draw(&[[0., -13.], [0., 4.]]);
    draw(&[[-7., -3.], [0., 4.], [7., -3.]]);
    draw(&[[-12., 4.], [-12., 10.], [12., 10.], [12., 4.]]);
}
fn trash_rect(r: Rect) -> Rect {
    Rect::from_min_size(r.right_top() + vec2(-44., 12.), vec2(32., 32.))
}
fn trash(ui: &mut Ui, r: Rect, id: egui::Id) -> bool {
    let rect = trash_rect(r);
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("删除");
    let p = ui.painter();
    let c = rect.center();
    p.rect_filled(rect, 10, if response.hovered() { RED } else { INK });
    let s = Stroke::new(1.55, WHITE);
    p.rect_stroke(
        Rect::from_center_size(c + vec2(0., 2.), vec2(11., 12.)),
        2,
        s,
        StrokeKind::Middle,
    );
    for x in [-2., 2.] {
        p.line_segment([c + vec2(x, -1.), c + vec2(x, 5.)], s);
    }
    p.line_segment([c + vec2(-8., -5.), c + vec2(8., -5.)], s);
    p.line_segment([c + vec2(-3., -8.), c + vec2(3., -8.)], s);
    response.clicked()
}
fn chip(ui: &Ui, r: Rect, t: &Task, ok: bool, frac: Option<f32>) {
    let (title, mark) = match (frac, t.state.as_str(), ok) {
        (Some(f), _, _) if f >= 0. => (
            format!("{}%", (f * 100.) as u32),
            Color::from_rgb(153, 178, 255),
        ),
        (Some(_), _, _) if t.message == "等待下载" => ("排队中".into(), MUTE),
        (Some(_), _, _) if t.message.ends_with("秒后开始下载") => ("等待中".into(), BLUE),
        (Some(_), _, _) => ("处理中".into(), Color::from_rgb(153, 178, 255)),
        (_, "done", true) if t.album => ("图文".into(), Color::from_rgb(161, 187, 255)),
        (_, "done", true) => ("视频".into(), Color::from_rgb(70, 226, 187)),
        (_, "error", _) => ("失败".into(), Color::from_rgb(255, 132, 137)),
        (_, "cancel", _) => ("已取消".into(), MUTE),
        _ => ("文件缺失".into(), MUTE),
    };
    let media = ok && frac.is_none() && t.state == "done";
    let inset = if media { 26. } else { 21. };
    let width = title.chars().count() as f32 * 13. + inset + 7.;
    let chip = Rect::from_min_size(r.min + vec2(14., 15.), vec2(width, 25.));
    let p = ui.painter();
    p.rect_filled(chip, 13, INK);
    let c = chip.left_center() + vec2(14., 0.);
    if media && t.album {
        let front = Rect::from_center_size(c + vec2(1.5, -1.5), vec2(10., 9.));
        p.rect_filled(front, 2, mark);
        p.add(egui::Shape::line(
            vec![c - vec2(6., 3.), c + vec2(-6., 5.5), c + vec2(3., 5.5)],
            Stroke::new(1.5, mark),
        ));
    } else if media {
        p.add(egui::Shape::convex_polygon(
            vec![c - vec2(4., 5.5), c + vec2(5.5, 0.), c + vec2(-4., 5.5)],
            mark,
            Stroke::NONE,
        ));
    } else {
        p.circle_filled(chip.left_center() + vec2(12., 0.), 3.1, mark);
    }
    text(
        ui,
        chip.left_center() + vec2(inset, 0.),
        Align2::LEFT_CENTER,
        &title,
        12.5,
        WHITE,
    );
}
fn card(
    ui: &mut Ui,
    r: Rect,
    t: &Task,
    ok: bool,
    frac: Option<f32>,
    cover: Option<TextureHandle>,
) -> Option<Click> {
    let mut result = None;
    let id = ui.id().with(("card", t.id));
    let side = r.width() - 10.;
    let image = Rect::from_min_size(r.min + vec2(5., 5.), vec2(side, side));
    let fail = t.state == "error";
    let fg = if cover.is_some() { WHITE } else { INK };
    let secondary = if cover.is_some() { WHITE } else { DIM };
    let p = ui.painter();
    p.rect_filled(r, 13, WHITE);
    p.rect_stroke(
        r,
        13,
        Stroke::new(
            1.,
            if ui.rect_contains_pointer(r) {
                Color::from_rgb(164, 185, 250)
            } else {
                EDGE
            },
        ),
        StrokeKind::Inside,
    );
    if let Some(texture) = cover {
        egui::Image::new((texture.id(), image.size()))
            .corner_radius(10)
            .paint_at(ui, image);
    } else {
        let bg = if fail {
            Color::from_rgb(255, 241, 241)
        } else if ok || frac.is_some() {
            SOFT
        } else {
            BG
        };
        p.rect_filled(image, 10, bg);
        let c = image.center() - vec2(0., 7.);
        if let Some(f) = frac {
            arrow(ui, c, BLUE);
            let mut bar = Rect::from_center_size(c + vec2(0., 27.), vec2(side * 0.6, 4.));
            p.rect_filled(bar, 2, EDGE);
            if f > 0. {
                bar.set_width(bar.width() * f.min(1.));
                p.rect_filled(bar, 2, BLUE);
            }
        } else if ok {
            p.add(egui::Shape::line(
                vec![c + vec2(-12., 0.), c + vec2(-4., 8.), c + vec2(12., -9.)],
                Stroke::new(3., Color::from_rgb(9, 134, 106)),
            ));
        } else {
            let color = if fail { RED } else { DIM };
            p.line_segment(
                [c + vec2(0., -12.), c + vec2(0., 4.)],
                Stroke::new(3., color),
            );
            p.circle_filled(c + vec2(0., 10.), 2., color);
        }
    }
    let mut title = Rect::from_min_max(
        image.left_bottom() + vec2(10., -32.),
        image.right_bottom() - vec2(10., 6.),
    );
    line_text(
        ui,
        title,
        if !t.title.trim().is_empty() {
            &t.title
        } else {
            &t.url
        },
        15.5,
        fg,
        Align::Min,
    );
    title = title.translate(vec2(0., -23.));
    if let Some(stamp) = t.finished_at.get(5..16) {
        line_text(ui, title, stamp, 12.5, secondary, Align::Max);
        title.max.x -= 83.;
    }
    if !t.author.is_empty() && title.width() > 28. {
        line_text(
            ui,
            title,
            &format!("@{}", t.author),
            13.,
            secondary,
            Align::Min,
        );
    }
    chip(ui, r, t, ok, frac);
    if ok {
        let mut body = image;
        body.min.y = trash_rect(r).max.y + 1.;
        let response = ui
            .interact(body, id.with("play"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() {
            result = Some(Click::Play);
        }
        response.context_menu(|ui| {
            if t.album
                && t.bgm_bytes == 0
                && !t.work_id.is_empty()
                && ui.button("补下载图文配乐").clicked()
            {
                result = Some(Click::Music);
                ui.close_menu();
            }
            if ui.button("使用系统应用打开").clicked() {
                result = Some(Click::Open);
                ui.close_menu();
            }
            if !t.work_id.is_empty() && ui.button("打开抖音作品页").clicked() {
                result = Some(Click::WorkPage);
                ui.close_menu();
            }
            if ui.button("更新作者目录").clicked() {
                result = Some(Click::Refresh);
                ui.close_menu();
            }
            if ui.button("定位文件").clicked() {
                result = Some(Click::Locate);
                ui.close_menu();
            }
        });
    }
    // Deletion belongs to the persisted row, independent of media availability and the retry URL.
    if frac.is_none() && trash(ui, r, id.with("trash")) {
        result = Some(Click::Trash);
    }
    let mut parts = Vec::new();
    if !t.resolution.is_empty() {
        parts.push(t.resolution.clone());
    }
    if t.bytes > 0 {
        parts.push(format!("{:.1} MB", t.bytes as f64 / 1048576.));
    }
    if ok {
        parts.push(if t.album {
            let music = if t.bgm_bytes > 0 { " · BGM" } else { "" };
            format!("{} 页{music}", t.pages.len())
        } else {
            "MP4".to_string()
        });
    }
    let status = if !ok && !t.message.is_empty() {
        t.message.clone()
    } else {
        parts.join(" · ")
    };
    let meta = Rect::from_min_size(image.left_bottom() + vec2(4., 2.), vec2(side - 8., 26.));
    line_text(
        ui,
        meta,
        &status,
        if side < 197. { 12. } else { 13.5 },
        if fail { RED } else { DIM },
        Align::Center,
    );
    if !status.is_empty() {
        ui.interact(meta, id.with("info"), Sense::hover())
            .on_hover_text(status);
    }
    let bar = Rect::from_min_size(r.left_bottom() + vec2(9., -42.), vec2(r.width() - 18., 32.));
    let mut control = |rect: Rect, label: &str, action: Click, enabled: bool, highlight: bool| {
        let response = ui.interact(
            rect,
            id.with(label),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let hot = enabled && response.hovered();
        ui.painter().rect_filled(
            rect,
            8,
            if hot {
                Color::from_rgb(224, 232, 255)
            } else if highlight {
                SOFT
            } else {
                WHITE
            },
        );
        if !highlight {
            ui.painter().rect_stroke(
                rect,
                8,
                Stroke::new(1., if hot { BLUE } else { EDGE }),
                StrokeKind::Inside,
            );
        }
        let mut pos = rect.center();
        if action == Click::Play && !t.album {
            let c = pos - vec2(21., 0.);
            pos.x += 8.;
            ui.painter().add(egui::Shape::convex_polygon(
                vec![c - vec2(4., 6.), c + vec2(6., 0.), c + vec2(-4., 6.)],
                BLUE,
                Stroke::NONE,
            ));
        }
        text(
            ui,
            pos,
            Align2::CENTER_CENTER,
            label,
            14.,
            if !enabled {
                MUTE
            } else if highlight || hot {
                BLUE
            } else {
                INK
            },
        );
        if enabled
            && response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        {
            result = Some(action);
        }
    };
    if frac.is_some() {
        control(bar, "取消", Click::Cancel, true, false);
    } else if ok {
        let mut l = bar;
        let mut right = bar;
        l.max.x = bar.center().x - 4.;
        right.min.x = bar.center().x + 4.;
        control(
            l,
            if t.album { "看图文" } else { "播放" },
            Click::Play,
            true,
            true,
        );
        control(right, "定位文件", Click::Locate, true, false);
    } else {
        let retry = !t.url.trim().is_empty();
        control(
            bar,
            if !retry {
                "无链接"
            } else if t.state == "done" {
                "重新下载"
            } else {
                "重试"
            },
            Click::Retry,
            retry,
            false,
        );
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn input(w: f32, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, 740.))),
            events,
            ..Default::default()
        }
    }
    fn mouse(pos: Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }
    #[test]
    fn only_completed_cards_show_the_work_type() {
        let ctx = Ctx::default();
        setup(&ctx);
        let rect = Rect::from_min_size(pos2(12., 12.), vec2(156., 221.));
        for (state, album, ok, frac, expected) in [
            ("done", true, true, None, "图文"),
            ("done", false, true, None, "视频"),
            ("done", true, false, None, "文件缺失"),
            ("error", false, false, None, "失败"),
            ("cancel", true, false, None, "已取消"),
            ("running", true, false, Some(0.5), "50%"),
        ] {
            let task = Task {
                state: state.into(),
                album,
                pages: if album {
                    vec![douyin_saver_rust::model::AlbumPage {
                        name: "01.mp4".into(),
                        bytes: 1,
                    }]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let out = ctx.run(input(780., vec![]), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| chip(ui, rect, &task, ok, frac));
            });
            let label = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert_eq!(label.galley.text(), expected);
            assert!(label.visual_bounding_rect().right() < trash_rect(rect).left());
        }
    }

    #[test]
    fn album_cover_and_view_button_open_player_in_both_history_views() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        library::init(root)?;
        let album = root.join("作者").join("图文");
        fs::create_dir_all(&album)?;
        image::RgbImage::new(12, 8).save(album.join("01.webp"))?;
        let id = library::remember(
            root,
            &Task {
                work_id: "7100000000000000001".into(),
                state: "done".into(),
                path: Some(album),
                ..Default::default()
            },
        )?;
        let ctx = Ctx::default();
        let mut app = App::new(&ctx, root.into(), logo()?)?;
        for all in [false, true] {
            app.history.all = all;
            app.reload();
            let (task, ok) = app.history.rows[0].clone();
            assert!(ok && task.album);
            let rect = Rect::from_min_size(pos2(12., 12.), vec2(156., 221.));
            for (pos, expected) in [
                (pos2(80., 110.), Click::Play),
                (pos2(55., 207.), Click::Play),
                (pos2(125., 207.), Click::Locate),
            ] {
                let mut action = None;
                for events in [vec![], mouse(pos, true), mouse(pos, false)] {
                    let _ = ctx.run(input(780., events), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            if let Some(a) = card(ui, rect, &task, ok, None, None) {
                                action = Some(a);
                            }
                        });
                    });
                }
                assert_eq!(action, Some(expected));
                if expected == Click::Play {
                    app.card_action(id, expected)?;
                    let mut actions = Vec::new();
                    let _ = ctx.run(input(780., vec![]), |ctx| {
                        actions.extend(app.player.show(ctx))
                    });
                    assert_eq!(actions, [Action::Selected(id)]);
                    app.player.close();
                }
            }
        }
        Ok(())
    }
    #[test]
    fn trash_is_clickable_independent_of_file_link_and_size() {
        for w in [156., 226., 380.] {
            for (state, ok, link) in [
                ("done", true, ""),
                ("done", false, ""),
                ("done", false, "https://v.douyin.com/wa/"),
                ("error", false, ""),
                ("cancel", false, ""),
                ("running", false, ""),
            ] {
                let ctx = Ctx::default();
                let t = Task {
                    id: 6,
                    state: state.into(),
                    url: link.into(),
                    ..Task::default()
                };
                let rect = Rect::from_min_size(pos2(12., 12.), vec2(w, w + 65.));
                let m = trash_rect(rect).center();
                let mut action = None;
                for ev in [vec![], mouse(m, true), mouse(m, false)] {
                    let _ = ctx.run(input(780., ev), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            if let Some(a) =
                                card(ui, rect, &t, ok, (state == "running").then_some(0.5), None)
                            {
                                action = Some(a);
                            }
                        });
                    });
                }
                assert_eq!(
                    action,
                    (state != "running").then_some(Click::Trash),
                    "{state} {ok} {w}"
                );
            }
        }
    }
    #[test]
    fn missing_card_delete_opens_record_only_dialog_in_both_views() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        library::init(root).unwrap();
        let db = rusqlite::Connection::open(root.join("下载记录.sqlite3")).unwrap();
        db.execute("INSERT INTO tasks (work_id,author,title,description,url,state,message,finished_at,path,sizes)
          VALUES('','演示','无链接','','','done','','2026-12-13 05:34:00','作者/原作品.mp4','20')",[]).unwrap();
        drop(db);
        let ctx = Ctx::default();
        let mut app = App::new(&ctx, root.into(), logo().unwrap()).unwrap();
        let unrelated = root.join("原作品.mp4");
        fs::write(&unrelated, b"keep me").unwrap();
        for all in [false, true] {
            app.history.all = all;
            app.reload();
            assert_eq!(app.history.total, 1);
            let mut center = None;
            for _ in 0..3 {
                let out = ctx.run(input(1100., vec![]), |ctx| app.draw(ctx));
                for shape in out.shapes {
                    if let egui::Shape::Rect(r) = shape.shape {
                        if r.fill == INK && r.rect.width() == 32. && r.rect.height() == 32. {
                            center = Some(r.rect.center());
                        }
                    }
                }
            }
            let m = center.expect("rendered trash icon");
            for press in [true, false] {
                let _ = ctx.run(input(1100., mouse(m, press)), |ctx| app.draw(ctx));
            }
            let p = app.prompt.take().expect("card click opens confirmation");
            assert!(matches!(&p, Prompt::Delete(_, true)));
            if all {
                app.confirm(p).unwrap();
            }
        }
        assert!(app.history.rows.is_empty());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
        assert_eq!(library::list(root, "", "", 10, 0).unwrap().1, 0);
    }
    #[test]
    fn options_persist_without_dropping_other_fields() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("配置.json");
        fs::write(&cfg, br#"{"extra":25}"#).unwrap();
        let mut s = Settings::load(d.path()).unwrap();
        s.prompt = true;
        s.auto = true;
        s.size = 320.;
        s.save(d.path()).unwrap();
        let saved = Settings::load(d.path()).unwrap();
        assert!(saved.prompt && saved.auto);
        assert_eq!(saved.size, 320.);
        assert_eq!(saved.original["extra"], 25);
    }
}
