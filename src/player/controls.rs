//! Player controls are painted over the video. Keep the hit rectangles larger
//! than the icons, with no overlap between the transport and the video surface.
use super::{
    art::{self, RED, WHITE},
    Player, SocialIcon, Status,
};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, Ui};

pub(super) fn counter(value: Option<u64>, fallback: &str) -> String {
    let Some(n) = value else {
        return fallback.to_owned();
    };
    if n < 10_000 {
        return n.to_string();
    }
    let (unit, suffix) = if n >= 100_000_000 {
        (100_000_000, "亿")
    } else {
        (10_000, "万")
    };
    let tenth = n / (unit / 10);
    if tenth % 10 == 0 {
        format!("{}{suffix}", tenth / 10)
    } else {
        format!("{}.{}{suffix}", tenth / 10, tenth % 10)
    }
}

fn clock(ms: i64) -> String {
    let sec = ms.max(0) / 1000;
    if sec >= 3600 {
        format!("{}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
    } else {
        format!("{:02}:{:02}", sec / 60, sec % 60)
    }
}

fn button(ui: &Ui, center: Pos2, width: f32, scale: f32, hint: &str) -> bool {
    let rect = Rect::from_center_size(center, vec2(width, 32.) * scale);
    let response = ui
        .interact(rect, ui.id().with(hint), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hint);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6, Color32::from_white_alpha(30));
    }
    response.clicked()
}

pub(super) fn rail_bounds(scene: Rect, scale: f32) -> [Rect; 4] {
    let gap = (76. * scale).min(scene.height() / 5.35);
    let base = pos2(scene.right() - 36. * scale, scene.bottom() - gap * 0.90);
    std::array::from_fn(|i| {
        let at = base - vec2(0., gap * (3 - i) as f32);
        Rect::from_center_size(at + vec2(0., 10. * scale), vec2(62. * scale, gap * 0.92))
    })
}

fn arrow_bounds(scene: Rect, scale: f32) -> [Rect; 2] {
    // Leave the social rail clear, even at the narrowest portrait size.
    let inset = scene.width() * 0.12;
    [
        scene.left() + inset.max(38. * scale),
        scene.right() - inset.max(102. * scale),
    ]
    .map(|x| Rect::from_center_size(pos2(x, scene.center().y), vec2(58., 58.) * scale))
}

// Each page has an equal share of the track, independent of its duration.
// The rightmost pixel belongs to the end of the last page.
fn page_at(fraction: f32, count: usize) -> (usize, f32) {
    let count = count.max(1);
    let position = fraction.clamp(0., 1.) * count as f32;
    let page = (position as usize).min(count - 1);
    (page, position - page as f32)
}

// Use the same coordinates and painter for the live controls and both of the
// translated frames during a swipe. Only the live view registers input.
struct Bar {
    scale: f32,
    slider: Rect,
    play: Pos2,
    stamp_size: f32,
    auto: Pos2,
    rate: Pos2,
    speaker: Pos2,
    volume: Option<Rect>,
    full: Pos2,
}

impl Bar {
    fn manual_label(&self) -> Rect {
        Rect::from_center_size(
            self.play + vec2(63., 0.) * self.scale,
            vec2(90., 26.) * self.scale,
        )
    }

    fn begin(ui: &Ui, r: Rect, top: f32, status: &Status, scale: f32) -> Self {
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(r.left(), top), r.max),
            0,
            Color32::from_black_alpha(179),
        );
        let y = top + 24. * scale;
        let from_right = |x: f32| pos2(r.right() - x * scale, y);
        let w = r.width() / scale;
        let long_stamp = status.duration >= 3_600_000;
        let len = (w - if long_stamp { 375. } else { 340. }).min(82.);
        let volume = (len >= 32.)
            .then(|| Rect::from_center_size(from_right(42. + len / 2.), vec2(len, 28.) * scale));
        let dx = if volume.is_some() { 46. + len } else { 42. };
        Self {
            scale,
            slider: Rect::from_center_size(
                pos2(r.center().x, top),
                vec2(r.width() - 16. * scale, 16. * scale),
            ),
            play: pos2(r.left() + 21. * scale, y),
            stamp_size: if long_stamp && w < 400. { 11. } else { 13. },
            auto: from_right(dx + 125.),
            rate: from_right(dx + 62.),
            speaker: from_right(dx + 17.),
            volume,
            full: from_right(22.),
        }
    }
}

impl Player {
    pub(super) fn sliding_hud(&self, ui: &Ui, r: Rect, scale: f32, index: usize, status: &Status) {
        let Some(task) = self.tasks.get(index) else {
            return;
        };
        let top = r.bottom() - 45. * scale;
        let scene = Rect::from_min_max(r.min, pos2(r.right(), top - 8. * scale));
        let bounds = Rect::from_min_max(
            scene.left_top() + vec2(16., 0.) * scale,
            scene.right_bottom() - vec2(76., 11.) * scale,
        );
        let current = index == self.current;
        if ui.is_rect_visible(bounds) {
            let neighbor;
            let caption = if current {
                &self.scene.description
            } else {
                neighbor = super::description(task);
                &neighbor
            };
            art::caption(
                ui.painter(),
                bounds,
                &task.author,
                &task.finished_at,
                caption,
                scale,
            );
        }
        self.social_rail(ui, scene, scale, index, None);
        if ui.clip_rect().bottom() >= top - 8. * scale && ui.clip_rect().top() <= r.bottom() {
            let bar = Bar::begin(ui, r, top, status, scale);
            self.paint_bar(
                ui,
                &bar,
                status,
                index,
                false,
                if self.auto { 1. } else { 0. },
            );
        }
        self.page_badge(ui, scene, scale, index);
    }

    fn page_badge(&self, ui: &Ui, scene: Rect, scale: f32, index: usize) {
        let pages = &self.tasks[index].pages;
        let page = if index == self.current {
            self.scene.page
        } else {
            0
        };
        let Some(item) = pages.get(page) else { return };
        let kind = if item.motion() { "  ·  动图" } else { "" };
        let label = format!("图文   {} / {}{kind}", page + 1, pages.len());
        let p = ui.painter();
        let text = p.layout_no_wrap(label, egui::FontId::proportional(13. * scale), WHITE);
        let rect = Rect::from_min_size(
            scene.min + vec2(16., 14.) * scale,
            vec2(text.size().x + 22. * scale, 27. * scale),
        );
        p.rect_filled(rect, 20, Color32::from_black_alpha(125));
        p.galley(rect.center() - text.size() / 2., text, WHITE);
    }

    pub(super) fn page_controls(&mut self, ui: &Ui, scene: Rect, scale: f32) -> bool {
        self.page_badge(ui, scene, scale, self.current);
        if self.tasks[self.current].pages.len() < 2 {
            return false;
        }
        let mut over = false;
        let [prev, next] = arrow_bounds(scene, scale);
        for (rect, delta, hint) in [(prev, -1, "上一页  ←"), (next, 1, "下一页  →")] {
            let response = ui
                .interact(rect, ui.id().with(hint), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(hint);
            over |= response.contains_pointer();
            if response.clicked() {
                self.turn_page(delta);
            }
            let c = rect.center();
            let hot = response.hovered();
            let p = ui.painter();
            p.circle(
                c,
                28. * scale,
                Color32::from_black_alpha(if hot { 128 } else { 66 }),
                Stroke::new(scale, Color32::from_white_alpha(if hot { 90 } else { 38 })),
            );
            let color = if hot { WHITE } else { Color32::from_gray(152) };
            let dx = 3.8 * delta as f32 * scale;
            let tip = c + vec2(dx, 0.);
            let stroke = Stroke::new(4. * scale, color);
            for dy in [-8.25, 8.25] {
                let end = c + vec2(-dx, dy * scale);
                p.line_segment([end, tip], stroke);
                p.circle_filled(end, stroke.width / 2., color);
            }
            p.circle_filled(tip, stroke.width / 2., color);
        }
        over
    }

    pub(super) fn social_controls(&mut self, ui: &Ui, scene: Rect, now: f64, scale: f32) -> bool {
        let (over, clicked) = self.social_rail(ui, scene, scale, self.current, Some(now));
        if let Some(kind) = clicked {
            self.activate(kind, now, None);
        }
        over
    }

    fn social_rail(
        &self,
        ui: &Ui,
        scene: Rect,
        scale: f32,
        index: usize,
        now: Option<f64>,
    ) -> (bool, Option<SocialIcon>) {
        let task = &self.tasks[index];
        let social = &task.social;
        let items = [
            (
                SocialIcon::Heart,
                "点赞",
                "点赞 / 取消点赞  Z",
                social.likes,
                social.liked,
            ),
            (
                SocialIcon::Comment,
                "评论",
                "查看公开评论  P",
                social.comments,
                false,
            ),
            (
                SocialIcon::Star,
                "收藏",
                "收藏 / 取消收藏  C",
                social.favorites,
                social.favorited,
            ),
            (
                SocialIcon::Share,
                "分享",
                "复制作品链接",
                social.shares,
                false,
            ),
        ];
        let p = ui.painter();
        let rail = rail_bounds(scene, scale);
        let gap = rail[1].center().y - rail[0].center().y;
        let head = rail[0].center() - vec2(0., 10. * scale + gap * 0.90);
        let radius = 20. * scale;
        p.circle_filled(
            head + vec2(0., 1.5),
            radius + 2.,
            Color32::from_black_alpha(80),
        );
        p.circle_filled(head, radius, Color32::from_rgb(60, 67, 95));
        if let Some(face) = self.scene.face.as_ref().filter(|_| index == self.current) {
            let rect = Rect::from_center_size(head, vec2(2., 2.) * radius);
            egui::Image::new((face.id(), rect.size()))
                .corner_radius(radius.ceil() as u8)
                .paint_at(ui, rect);
        } else {
            let initial = task
                .author
                .trim()
                .trim_start_matches('@')
                .chars()
                .next()
                .unwrap_or('@');
            art::text(
                p,
                head,
                Align2::CENTER_CENTER,
                &initial.to_string(),
                17. * scale,
                WHITE,
                false,
            );
        }
        p.circle_stroke(head, radius, Stroke::new(1.8 * scale, WHITE));
        let mut over = false;
        let mut clicked = None;
        for (i, (kind, label, hint, count, active)) in items.into_iter().enumerate() {
            let bounds = rail[i];
            if now.is_none() && !ui.is_rect_visible(bounds) {
                continue;
            }
            let at = bounds.center() - vec2(0., 10. * scale);
            let (hover, elapsed) = if let Some(now) = now {
                let id = ui.id().with(("action", i));
                let response = ui
                    .interact(bounds, id, Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(hint);
                over |= response.contains_pointer();
                let hover = ui
                    .ctx()
                    .animate_bool_with_time(id, response.hovered(), 0.12);
                if response.clicked() {
                    clicked = Some(kind);
                }
                let elapsed = self
                    .scene
                    .flash
                    .filter(|f| f.kind == kind)
                    .map(|f| (now - f.at) as f32);
                (hover, elapsed)
            } else {
                (0., None)
            };
            art::social_icon(p, kind, at, 29. * scale, active, hover, elapsed);
            art::text(
                p,
                at + vec2(0., 29. * scale),
                Align2::CENTER_CENTER,
                &counter(count, label),
                14. * scale,
                WHITE,
                true,
            );
        }
        (over, clicked)
    }

    fn progress_input(&mut self, ui: &Ui, bounds: Rect, status: &Status, scale: f32) -> bool {
        let p = ui.painter();
        let length = status.duration;
        let count = self.tasks[self.current].pages.len();
        let response = ui
            .interact(bounds, ui.id().with("seek"), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::PointingHand);
        let hovered = response.hovered() || response.dragged();
        let cursor = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
            .map(|pos| ((pos.x - bounds.left()) / bounds.width()).clamp(0., 1.));
        if let Some(f) = cursor.filter(|_| length > 0 || count > 1) {
            let (page, ratio) = page_at(f, count);
            let ms = (length as f64 * ratio as f64) as i64;
            let active = page == self.scene.page;
            if response.dragged() {
                self.scene.preview_seek = Some(f)
            }
            if response.clicked() || response.drag_stopped() {
                if active && !self.scene.manual {
                    self.seek(status, ms);
                } else if !active {
                    self.change_page(page);
                    return false;
                }
            }
            if hovered {
                let x = bounds.left() + f * bounds.width();
                let stamp = if count < 2 {
                    clock(ms)
                } else if active && length > 0 && !self.scene.manual {
                    format!("第 {} 页  ·  {}", page + 1, clock(ms))
                } else {
                    format!("第 {} 页", page + 1)
                };
                let width = ((if count > 1 { 134. } else { 74. }) * scale).min(bounds.width());
                let center = pos2(
                    x.max(bounds.left() + width / 2.)
                        .min(bounds.right() - width / 2.),
                    bounds.center().y - 25. * scale,
                );
                p.rect_filled(
                    Rect::from_center_size(center, vec2(width, 27. * scale)),
                    6,
                    Color32::from_black_alpha(196),
                );
                art::text(
                    p,
                    center,
                    Align2::CENTER_CENTER,
                    &stamp,
                    13. * scale,
                    WHITE,
                    false,
                );
            }
        }
        if !response.dragged() {
            self.scene.preview_seek = None
        }
        hovered
    }

    fn volume_input(&mut self, ui: &Ui, bounds: Rect) {
        let response = ui
            .interact(bounds, ui.id().with("volume"), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::PointingHand);
        if let Some(pt) = response.interact_pointer_pos() {
            let volume =
                (((pt.x - bounds.left()) / bounds.width()).clamp(0., 1.) * 100.).round() as i32;
            if volume != self.volume || self.mute {
                self.set_volume(volume);
            }
        }
    }

    pub(super) fn controls(&mut self, ui: &Ui, r: Rect, top: f32, status: &Status, scale: f32) {
        let bar = Bar::begin(ui, r, top, status, scale);
        let hovered = self.progress_input(ui, bar.slider, status, scale);
        if self.scene.manual {
            let label = bar.manual_label();
            if button(
                ui,
                label.center(),
                label.width() / scale,
                scale,
                "恢复自动翻页",
            ) {
                self.resume_pages();
            }
        }
        if button(ui, bar.play, 32., scale, "播放 / 暂停  空格") {
            self.toggle(status)
        }
        if button(ui, bar.full, 34., scale, "切换全屏  F11") {
            self.fullscreen(ui.ctx())
        }
        if let Some(volume) = bar.volume {
            self.volume_input(ui, volume);
        }
        if button(ui, bar.speaker, 32., scale, "静音 / 恢复音量  M") {
            self.mute()
        }
        if button(ui, bar.rate, 51., scale, "切换播放速度") {
            let speeds = [0.5, 0.75, 1., 1.25, 1.5, 2., 3.];
            let rate = speeds
                .iter()
                .copied()
                .find(|r| *r > self.rate)
                .unwrap_or(speeds[0]);
            self.set_rate(rate);
        }
        if button(
            ui,
            bar.auto,
            72.,
            scale,
            "开启后自动播放下一条作品，关闭时循环当前作品",
        ) {
            self.auto = !self.auto;
            self.scene.reported_end = false;
        }
        let t = ui
            .ctx()
            .animate_bool_with_time(ui.id().with("auto"), self.auto, 0.15);
        self.paint_bar(ui, &bar, status, self.current, hovered, t);
    }

    fn paint_timeline(&self, ui: &Ui, bar: &Bar, status: &Status, index: usize, hovered: bool) {
        let p = ui.painter();
        let scale = bar.scale;
        let bounds = bar.slider;
        let length = status.duration;
        let current_task = index == self.current;
        let manual = current_task && self.scene.manual;
        let count = self.tasks[index].pages.len().max(1);
        let page = if current_task { self.scene.page } else { 0 };
        let played = if length > 0 {
            (status.time as f32 / length as f32).clamp(0., 1.)
        } else {
            0.
        };
        let (target, ratio) = self
            .scene
            .preview_seek
            .filter(|_| hovered)
            .map(|f| page_at(f, count))
            .unwrap_or((page, played));
        let h = if hovered && !manual { 5.0 } else { 2.4 };
        let pitch = bounds.width() / count as f32;
        let gap = if count > 1 {
            (4. * scale).min(pitch * 0.22)
        } else {
            0.
        };
        for i in 0..count {
            let center = pos2(bounds.left() + (i as f32 + 0.5) * pitch, bounds.center().y);
            let track = Rect::from_center_size(center, vec2(pitch - gap, h * scale));
            // Manual mode keeps the same page hit targets. The selected
            // segment stays solid even while a motion page loops.
            let lit = if manual { i == page } else { i < target };
            p.rect_filled(
                track,
                4,
                if lit {
                    WHITE
                } else {
                    Color32::from_white_alpha(90)
                },
            );
            if !manual && i == target {
                let x = track.left() + ratio * track.width();
                p.rect_filled(
                    Rect::from_min_max(track.min, pos2(x, track.bottom())),
                    4,
                    WHITE,
                );
                if count == 1 || hovered {
                    p.circle_filled(
                        pos2(x, track.center().y),
                        scale * if hovered { 5.8 } else { 3.8 },
                        WHITE,
                    );
                }
            }
        }
        if manual {
            return;
        }
        let current = if target == page {
            (ratio as f64 * length as f64).round() as i64
        } else {
            status.time
        };
        let stamp = if length > 0 {
            format!("{} / {}", clock(current), clock(length))
        } else {
            "00:00 / --:--".into()
        };
        art::text(
            p,
            bar.play + vec2(19. * scale, 0.),
            Align2::LEFT_CENTER,
            &stamp,
            bar.stamp_size * scale,
            WHITE,
            false,
        );
    }

    // Paint only, so a gesture cannot activate controls in either moving frame.
    fn paint_bar(&self, ui: &Ui, bar: &Bar, status: &Status, index: usize, hovered: bool, t: f32) {
        let p = ui.painter();
        let scale = bar.scale;
        let current = index == self.current;
        let playing = current && !(status.ended || status.paused || self.scene.error.is_some());
        art::play(p, bar.play, 17. * scale, playing, WHITE);
        self.paint_timeline(ui, bar, status, index, hovered);
        if current && self.scene.manual {
            let rect = bar.manual_label();
            let count = self.tasks[index].pages.len();
            let label = format!("手动翻页  {}/{}", self.scene.page + 1, count);
            p.rect_filled(rect, 6, Color32::from_white_alpha(28));
            art::text(
                p,
                rect.center(),
                Align2::CENTER_CENTER,
                &label,
                if count < 100 { 12. } else { 10. } * scale,
                WHITE,
                false,
            );
        }
        art::full(p, bar.full, 17. * scale, self.fullscreen);
        if let Some(bounds) = bar.volume {
            let c = bounds.center();
            let track = Rect::from_center_size(c, vec2(bounds.width(), 2.5 * scale));
            let x = track.left() + track.width() * self.effective_volume() as f32 / 100.;
            p.rect_filled(track, 2, Color32::from_white_alpha(80));
            p.rect_filled(
                Rect::from_min_max(track.min, pos2(x, track.bottom())),
                2,
                WHITE,
            );
            p.circle_filled(pos2(x, c.y), 4.2 * scale, WHITE);
        }
        art::audio(p, bar.speaker, 18. * scale, self.effective_volume() == 0);
        art::text(
            p,
            bar.rate,
            Align2::CENTER_CENTER,
            &format!("{}×", self.rate),
            13.5 * scale,
            WHITE,
            false,
        );
        let auto = bar.auto;
        let c = auto - vec2(15. * scale, 0.);
        p.rect_filled(
            Rect::from_center_size(c, vec2(26., 14.) * scale),
            12,
            if self.auto {
                RED
            } else {
                Color32::from_gray(113)
            },
        );
        p.circle_filled(c + vec2((2. * t - 1.) * 6. * scale, 0.), 5.6 * scale, WHITE);
        art::text(
            p,
            auto + vec2(15. * scale, 0.),
            Align2::CENTER_CENTER,
            "连播",
            13.5 * scale,
            WHITE,
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn segments_map_to_whole_pages_including_the_last_pixel() {
        for count in [0, 1] {
            assert_eq!(page_at(0.75, count), (0, 0.75));
            assert_eq!(page_at(1., count), (0, 1.));
        }
        assert_eq!(page_at(-0.1, 4), (0, 0.));
        assert_eq!(page_at(0.25, 4), (1, 0.));
        assert_eq!(page_at(0.625, 4), (2, 0.5));
        assert_eq!(page_at(1., 4), (3, 1.));
        assert_eq!(page_at(1.1, 4), (3, 1.));
    }

    #[test]
    fn arrows_leave_social_rail_and_caption_clear() {
        for size in [vec2(265., 390.), vec2(420., 746.), vec2(1920., 1080.)] {
            let (scale, scene) = super::super::swipe::layout(Rect::from_min_size(Pos2::ZERO, size));
            for arrow in arrow_bounds(scene, scale) {
                assert!(scene.contains_rect(arrow));
                assert!(arrow.bottom() < scene.bottom() - 112. * scale);
                for button in rail_bounds(scene, scale) {
                    assert!(!arrow.intersects(button));
                }
            }
        }
    }

    #[test]
    fn drag_can_leave_a_missing_page_even_without_a_duration() {
        use super::super::tests::frame;
        use crate::model::{AlbumPage, Task};
        use egui::Event;
        let ctx = egui::Context::default();
        let mut player = Player::default();
        player.tasks.push(Task {
            album: true,
            pages: vec![AlbumPage::default(); 3],
            ..Default::default()
        });
        player.scene.error = Some("文件缺失".into());
        frame(&mut player, &ctx, 0., vec![]);
        let pointer = |pos: Pos2, pressed| Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        let y = ctx.screen_rect().bottom() - 45.;
        let (start, end) = (pos2(80., y), pos2(355., y));
        frame(
            &mut player,
            &ctx,
            0.1,
            vec![Event::PointerMoved(start), pointer(start, true)],
        );
        frame(&mut player, &ctx, 0.2, vec![Event::PointerMoved(end)]);
        assert_eq!(player.scene.page, 0);
        assert!(player.scene.preview_seek.is_some());
        frame(&mut player, &ctx, 0.3, vec![pointer(end, false)]);
        assert_eq!(player.scene.page, 2);
        assert!(player.scene.manual);
        assert!(player.scene.preview_seek.is_none());
        assert!(player.actions.is_empty());
    }

    #[test]
    fn manual_segments_remain_clickable_and_the_label_restores_auto() {
        use super::super::tests::{click, frame};
        use crate::model::{AlbumPage, Task};
        let ctx = egui::Context::default();
        let mut player = Player::default();
        player.tasks.push(Task {
            album: true,
            pages: vec![AlbumPage::default(); 3],
            ..Default::default()
        });
        player.scene.page = 1;
        player.scene.manual = true;
        frame(&mut player, &ctx, 0., vec![]);
        let first = pos2(70., ctx.screen_rect().bottom() - 45.);
        click(&mut player, &ctx, 0.1, first);
        assert_eq!(player.scene.page, 0);
        assert!(player.scene.manual);
        click(&mut player, &ctx, 0.3, pos2(360., first.y));
        assert_eq!(player.scene.page, 2);
        assert!(player.scene.manual);
        click(&mut player, &ctx, 0.5, pos2(84., first.y + 24.));
        assert!(!player.scene.manual);
        frame(&mut player, &ctx, 0.6, vec![]);
        click(&mut player, &ctx, 0.9, first);
        assert_eq!(player.scene.page, 0);
        assert!(player.scene.manual);
    }

    #[test]
    fn manual_segments_do_not_fill_as_the_motion_page_plays() {
        use crate::model::{AlbumPage, Task};
        let ctx = egui::Context::default();
        let mut player = Player::default();
        player.tasks.push(Task {
            album: true,
            pages: vec![
                AlbumPage {
                    name: "01.mp4".into(),
                    bytes: 7
                };
                3
            ],
            ..Default::default()
        });
        player.scene.manual = true;
        player.scene.page = 1;
        let tracks = |time| {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let status = Status {
                        time,
                        duration: 5_000,
                        ..Default::default()
                    };
                    let r = Rect::from_min_size(Pos2::ZERO, vec2(420., 745.));
                    let bar = Bar::begin(ui, r, 700., &status, 1.);
                    player.paint_bar(ui, &bar, &status, 0, false, 0.);
                });
            });
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if (r.rect.center().y - 700.).abs() < 0.1 => {
                        Some((r.rect, r.fill))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let start = tracks(0);
        assert_eq!(start, tracks(4_900));
        assert_eq!(start.len(), 3);
        assert_eq!(start[1].1, WHITE);
        assert_eq!(start[0].1, start[2].1);
        assert_ne!(start[0].1, WHITE);
        assert!(start[0].0.right() < start[1].0.left());
        assert!(start[1].0.right() < start[2].0.left());
    }

    #[test]
    fn formats_counters_and_long_videos() {
        assert_eq!(counter(None, "评论"), "评论");
        assert_eq!(counter(Some(0), "评论"), "0");
        assert_eq!(counter(Some(3788), ""), "3788");
        assert_eq!(counter(Some(154000), ""), "15.4万");
        assert_eq!(counter(Some(100000000), ""), "1亿");
        assert_eq!(clock(79000), "01:19");
        assert_eq!(clock(3600000 + 79000), "1:01:19");
    }
}
