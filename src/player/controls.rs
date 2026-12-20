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
                current,
                false,
                if self.auto { 1. } else { 0. },
            );
        }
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
        let response = ui
            .interact(bounds, ui.id().with("seek"), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::PointingHand);
        let hovered = response.hovered() || response.dragged();
        let cursor = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
            .map(|pos| ((pos.x - bounds.left()) / bounds.width()).clamp(0., 1.));
        if let Some(f) = cursor.filter(|_| length > 0) {
            if response.dragged() {
                self.scene.preview_seek = Some(f)
            }
            if response.clicked() || response.drag_stopped() {
                self.seek(status, (length as f64 * f as f64) as i64);
            }
            if hovered {
                let x = bounds.left() + f * bounds.width();
                let center = pos2(
                    x.clamp(bounds.left() + 38. * scale, bounds.right() - 38. * scale),
                    bounds.center().y - 25. * scale,
                );
                let stamp = clock((length as f64 * f as f64) as i64);
                p.rect_filled(
                    Rect::from_center_size(center, vec2(74., 27.) * scale),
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
                self.volume = volume;
                self.mute = false;
                if let Some(engine) = &self.engine {
                    engine.volume(volume)
                }
            }
        }
    }

    pub(super) fn controls(&mut self, ui: &Ui, r: Rect, top: f32, status: &Status, scale: f32) {
        let bar = Bar::begin(ui, r, top, status, scale);
        let hovered = self.progress_input(ui, bar.slider, status, scale);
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
            self.rate = speeds
                .iter()
                .copied()
                .find(|r| *r > self.rate)
                .unwrap_or(speeds[0]);
            if let Some(engine) = &self.engine {
                engine.rate(self.rate)
            }
        }
        if button(
            ui,
            bar.auto,
            72.,
            scale,
            "开启后自动播放下一条，关闭时循环当前视频",
        ) {
            self.auto = !self.auto;
            self.scene.reported_end = false;
        }
        let t = ui
            .ctx()
            .animate_bool_with_time(ui.id().with("auto"), self.auto, 0.15);
        self.paint_bar(ui, &bar, status, true, hovered, t);
    }

    // Paint only, so a gesture cannot activate controls in either moving frame.
    fn paint_bar(
        &self,
        ui: &Ui,
        bar: &Bar,
        status: &Status,
        current_task: bool,
        hovered: bool,
        t: f32,
    ) {
        let p = ui.painter();
        let scale = bar.scale;
        let bounds = bar.slider;
        let length = status.duration;
        let played = if length > 0 {
            (status.time as f32 / length as f32).clamp(0., 1.)
        } else {
            0.
        };
        let ratio = if hovered {
            self.scene.preview_seek.unwrap_or(played)
        } else {
            played
        };
        let h = if hovered { 5.0 } else { 2.4 };
        let track = Rect::from_center_size(bounds.center(), vec2(bounds.width(), h * scale));
        let x = track.left() + ratio * track.width();
        p.rect_filled(track, 4, Color32::from_white_alpha(90));
        p.rect_filled(
            Rect::from_min_max(track.min, pos2(x, track.bottom())),
            4,
            WHITE,
        );
        p.circle_filled(
            pos2(x, track.center().y),
            scale * if hovered { 5.8 } else { 3.8 },
            WHITE,
        );
        let current = (ratio as f64 * length as f64).round() as i64;
        let playing =
            current_task && !(status.ended || status.paused || self.scene.error.is_some());
        art::play(p, bar.play, 17. * scale, playing, WHITE);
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
