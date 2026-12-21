//! Vertical gestures change works. Horizontal drags turn pages within an album.
//! Offset is a fraction of one page including its gap. Negative moves up.
use super::*;

const QUICK: f64 = 0.185;
const GAP_COLOR: Color32 = Color32::from_rgb(22, 23, 32);

pub(super) fn layout(r: Rect) -> (f32, Rect) {
    let scale = (r.width() / 420.).min(r.height() / 640.).clamp(0.70, 1.25);
    let scene = Rect::from_min_max(r.min, r.max - vec2(0., 53. * scale));
    (scale, scene)
}

fn stride(r: Rect) -> f32 {
    r.height() + 10. * layout(r).0
}

struct Glide {
    start: f64,
    duration: f64,
    from: f32,
    to: f32,
}

#[derive(Default)]
pub(super) struct Swipe {
    anchor: Option<Pos2>,
    horizontal: Option<f32>,
    dragging: bool,
    offset: f32,
    adjacent: Option<usize>,
    glide: Option<Glide>,
    queued: i8,
}

impl Swipe {
    pub(super) fn engaged(&self) -> bool {
        self.anchor.is_some() || self.glide.is_some()
    }

    pub(super) fn moving(&self) -> bool {
        self.dragging || self.glide.is_some()
    }

    fn settle(&mut self, now: f64, to: f32, duration: f64) {
        self.anchor = None;
        self.dragging = false;
        self.glide = Some(Glide {
            start: now,
            duration,
            from: self.offset,
            to,
        });
    }

    fn release(&mut self, now: f64, cancelled: bool) {
        self.horizontal = None;
        if self.anchor.take().is_none() || !self.dragging {
            return;
        }
        // Equal visible heights occurs at half the pitch, including the gap.
        // A fast flick must never override which page actually occupies more space.
        let to = if !cancelled && self.offset.abs() > 0.5 {
            self.offset.signum()
        } else {
            0.
        };
        let distance = (to - self.offset).abs();
        self.settle(now, to, 0.095 + 0.16 * distance as f64);
    }
}

impl Player {
    fn can_start(&self, r: Rect, pos: Pos2) -> bool {
        let (scale, scene) = layout(r);
        if !scene.contains(pos) || self.scene.preview_seek.is_some() {
            return false;
        }
        if self.reading_comments() {
            return !self.scene.comments.panel_rect(scene).contains(pos);
        }
        !controls::rail_bounds(scene, scale)
            .iter()
            .any(|rect| rect.contains(pos))
    }

    fn drag_to(&mut self, r: Rect, pos: Pos2) {
        let Some(start) = self.swipe.anchor else {
            return;
        };
        let d = pos - start;
        if self.swipe.horizontal.is_some() {
            self.swipe.horizontal = Some(d.x);
            return;
        }
        if !self.swipe.dragging {
            if d.length_sq() < 36. {
                return;
            }
            if d.y.abs() <= d.x.abs() {
                if self.tasks[self.current].pages.len() > 1 && !self.reading_comments() {
                    self.swipe.horizontal = Some(d.x);
                    self.scene.pending_click = None;
                } else {
                    self.swipe.anchor = None;
                }
                return;
            }
            self.swipe.dragging = true;
            self.scene.pending_click = None;
        }
        let offset = (d.y / stride(r)).clamp(-1., 1.);
        if offset * self.swipe.offset <= 0. {
            self.swipe.adjacent = self.neighbor(if offset < 0. { 1 } else { -1 });
        }
        self.swipe.offset = if self.swipe.adjacent.is_some() {
            offset
        } else {
            0.
        };
    }

    fn finish_drag(&mut self, r: Rect, now: f64) {
        let horizontal = self.swipe.horizontal;
        self.swipe.release(now, false);
        if let Some(dx) = horizontal {
            if dx.abs() >= (r.width() * 0.12).clamp(28., 80.) {
                self.turn_page(if dx < 0. { 1 } else { -1 });
            }
        }
    }

    pub(super) fn gesture_event(&mut self, r: Rect, e: &Event, now: f64) {
        use egui::{PointerButton::Primary, TouchPhase};
        match *e {
            Event::Touch {
                phase: TouchPhase::Start,
                ..
            } if self.swipe.anchor.is_some() => {
                // A second finger changes this into a multi-touch gesture.
                self.swipe.release(now, true);
            }
            Event::PointerButton {
                pos,
                button: Primary,
                pressed: true,
                ..
            }
            | Event::Touch {
                pos,
                phase: TouchPhase::Start,
                ..
            } if !self.swipe.engaged() && self.can_start(r, pos) => {
                self.swipe.anchor = Some(pos);
            }
            Event::PointerMoved(pos)
            | Event::Touch {
                pos,
                phase: TouchPhase::Move,
                ..
            } => self.drag_to(r, pos),
            // winit emits the final touch location before a synthetic mouse up
            // which can still have the penultimate location.
            Event::PointerButton {
                pos,
                button: Primary,
                pressed: false,
                ..
            }
            | Event::Touch {
                pos,
                phase: TouchPhase::End,
                ..
            } => {
                self.drag_to(r, pos);
                self.finish_drag(r, now);
            }
            // Windows may not send a mouse-up after the pointer leaves the
            // player. Use the last visible position at the edge of the window.
            Event::PointerGone => self.finish_drag(r, now),
            Event::WindowFocused(false)
            | Event::Touch {
                phase: TouchPhase::Cancel,
                ..
            } => {
                self.swipe.release(now, true);
            }
            _ => {}
        }
    }

    pub(super) fn quick_swipe(&mut self, delta: i8, now: f64, queue: bool) {
        if self.swipe.anchor.is_some() || self.scene.preview_seek.is_some() || self.scene.busy {
            return;
        }
        if self.swipe.glide.is_some() {
            // Queue deliberate key presses, never the system's high-frequency
            // auto-repeat or touchpad inertia.
            if queue {
                self.swipe.queued = (self.swipe.queued + delta).clamp(-3, 3);
            }
            return;
        }
        let Some(index) = self.neighbor(delta as isize) else {
            return;
        };
        self.scene.pending_click = None;
        self.swipe.adjacent = Some(index);
        self.swipe.settle(now, -(delta as f32), QUICK);
    }

    pub(super) fn wheel(&mut self, ctx: &egui::Context, now: f64, unit: MouseWheelUnit, dy: f32) {
        if dy == 0. || self.swipe.anchor.is_some() || self.scene.preview_seek.is_some() {
            return;
        }
        if self.reading_comments() {
            let scene = layout(ctx.screen_rect()).1;
            let sheet = self.scene.comments.panel_rect(scene);
            if !ctx
                .pointer_hover_pos()
                .is_some_and(|p| scene.contains(p) && !sheet.contains(p))
            {
                self.wheel_delta = 0.;
                return;
            }
        }
        let step = match unit {
            MouseWheelUnit::Line => dy / 0.5,
            MouseWheelUnit::Page => dy,
            MouseWheelUnit::Point => dy / 32.,
        };
        let discrete = !matches!(unit, MouseWheelUnit::Point) && dy.abs() >= 1.;
        if discrete || now - self.last_wheel > 0.17 || step * self.wheel_delta < 0. {
            self.wheel_delta = 0.;
        }
        self.last_wheel = now;
        // Keep an already-consumed high-resolution gesture latched until rest.
        if self.wheel_delta.abs() < 1. {
            self.wheel_delta += step;
            if self.wheel_delta.abs() >= 1. {
                self.quick_swipe(if step > 0. { -1 } else { 1 }, now, false);
            }
        }
    }

    pub(super) fn advance_swipe(&mut self, ctx: &egui::Context, now: f64) {
        let Some(g) = &self.swipe.glide else { return };
        let t = ((now - g.start) / g.duration).clamp(0., 1.) as f32;
        if t < 1. {
            let eased = 1. - (1. - t).powi(2);
            self.swipe.offset = g.from + (g.to - g.from) * eased;
            return;
        }
        let motion = std::mem::take(&mut self.swipe);
        if motion.glide.unwrap().to != 0. {
            if let Some(i) = motion.adjacent.filter(|&i| playable(&self.tasks[i])) {
                let id = self.tasks[i].id;
                let poster = self.previews.texture(ctx, id);
                let bg = self.previews.background(id);
                self.select(i);
                // Keep a preview visible until LibVLC publishes its first frame.
                // Never mutate a preview texture shared with another page.
                self.scene.poster = poster;
                self.scene.background = bg;
            } else {
                self.prepare_previews();
            }
        }
        if motion.queued != 0 {
            let direction = motion.queued.signum();
            self.quick_swipe(direction, now, false);
            if self.swipe.moving() {
                self.swipe.queued = motion.queued - direction;
            }
        }
    }
    pub(super) fn paint_swipe(&mut self, ui: &mut Ui, r: Rect, status: &Status, scale: f32) {
        if self.swipe.dragging {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        let Some(index) = self.swipe.adjacent else {
            self.paint_movie(ui, r, status, scale);
            self.sliding_hud(ui, r, scale, self.current, status);
            return;
        };
        let (current, adjacent) = pages(r, self.swipe.offset);
        ui.painter().rect_filled(r, 0, GAP_COLOR);
        for (i, page) in [(self.current, current), (index, adjacent)] {
            let clip = r.intersect(page);
            if !clip.is_positive() {
                continue;
            }
            let mut card =
                ui.new_child(egui::UiBuilder::new().id_salt(("slide", i)).max_rect(page));
            card.set_clip_rect(clip);
            card.painter().rect_filled(page, 0, INK);
            if i == self.current {
                self.paint_movie(&card, page, status, scale);
                self.sliding_hud(&card, page, scale, i, status);
            } else {
                let id = self.tasks[i].id;
                let image = self.previews.texture(ui.ctx(), id);
                let bg = self.previews.background(id);
                Self::paint_surface(&card, page, image.as_ref(), bg.as_ref(), scale, true);
                self.sliding_hud(&card, page, scale, i, &Status::default());
            }
            round_seam(
                card.painter(),
                page,
                page.center().y < r.center().y,
                12. * scale,
            );
        }
    }
}

fn pages(r: Rect, offset: f32) -> (Rect, Rect) {
    let pitch = stride(r);
    let current = r.translate(vec2(0., offset * pitch));
    let adjacent = current.translate(vec2(0., -offset.signum() * pitch));
    (current, adjacent)
}

// Mask only the two corners that face the gap, including the caption and
// control layers. The video outside the seam stays edge to edge.
fn round_seam(p: &egui::Painter, page: Rect, bottom: bool, radius: f32) {
    let mut mask = egui::Mesh::default();
    for (x, dx) in [(page.left(), 1.), (page.right(), -1.)] {
        let (y, dy) = if bottom {
            (page.bottom(), -1.)
        } else {
            (page.top(), 1.)
        };
        let origin = pos2(x, y);
        let base = mask.vertices.len() as u32;
        mask.colored_vertex(origin, GAP_COLOR);
        for j in 0..=10 {
            let angle = j as f32 * std::f32::consts::FRAC_PI_2 / 10.;
            let point = origin + vec2(dx * (1. - angle.cos()), dy * (1. - angle.sin())) * radius;
            mask.colored_vertex(point, GAP_COLOR);
            if j > 0 {
                mask.add_triangle(base, base + j, base + j + 1);
            }
        }
    }
    p.add(mask);
}
#[cfg(test)]
mod tests {
    use super::super::tests::frame;
    use super::*;

    fn queue() -> (Player, egui::Context, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut player = Player::default();
        // Missing task 2 must never be offered as a neighbor.
        for id in 1..=4 {
            let path = dir.path().join(format!("{id}.mp4"));
            if id != 2 {
                std::fs::write(&path, [1]).unwrap();
            }
            player.tasks.push(Task {
                id,
                path: Some(path),
                ..Default::default()
            });
        }
        let ctx = egui::Context::default();
        frame(&mut player, &ctx, 0., vec![]);
        (player, ctx, dir)
    }

    fn pointer(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        }
    }

    fn key(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    fn wheel(delta: f32) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., delta),
            modifiers: Default::default(),
        }
    }

    #[test]
    fn visible_area_decides_even_for_a_fast_release() {
        for direction in [-1., 1.] {
            for share in [0.49, 0.5, 0.51] {
                let (mut player, ctx, _dir) = queue();
                let r = ctx.screen_rect();
                let start = pos2(200., if direction < 0. { 600. } else { 100. });
                let end = start + vec2(0., direction * stride(r) * share);
                frame(&mut player, &ctx, 0.1, vec![pointer(start, true)]);
                frame(&mut player, &ctx, 0.11, vec![Event::PointerMoved(end)]);
                let (a, b) = pages(r, player.swipe.offset);
                assert!((a.top() - (end.y - start.y)).abs() < 0.01);
                let areas = (r.intersect(a).height(), r.intersect(b).height());
                assert!(areas.0 > 0. && areas.1 > 0.);
                assert!((areas.0 + areas.1 + 10. - r.height()).abs() < 0.01);
                assert!(player.swipe.dragging && player.actions.is_empty());
                frame(&mut player, &ctx, 0.12, vec![pointer(end, false)]);
                assert!(player.scene.pending_click.is_none());
                assert!(player.swipe.moving() && player.actions.is_empty());
                frame(&mut player, &ctx, 0.35, vec![]);
                if share > 0.5 {
                    assert_eq!(
                        player.actions,
                        [Action::Selected(if direction < 0. { 3 } else { 4 })]
                    );
                } else {
                    assert_eq!(player.current, 0);
                    assert!(player.actions.is_empty());
                }
                assert!(!player.swipe.engaged());
            }
        }
    }

    #[test]
    fn keyboard_moves_both_pages_before_selecting_and_queues_real_taps() {
        for (keycode, expected) in [
            (Key::ArrowDown, 3),
            (Key::S, 3),
            (Key::ArrowUp, 4),
            (Key::W, 4),
        ] {
            let (mut player, ctx, _dir) = queue();
            frame(&mut player, &ctx, 0.1, vec![key(keycode)]);
            frame(&mut player, &ctx, 0.16, vec![]);
            assert_eq!(player.current, 0);
            assert!(player.swipe.offset.abs() > 0. && player.swipe.offset.abs() < 1.);
            assert_eq!(player.swipe.offset < 0., expected == 3);
            let (a, b) = pages(ctx.screen_rect(), player.swipe.offset);
            assert!(ctx.screen_rect().intersects(a) && ctx.screen_rect().intersects(b));
            frame(&mut player, &ctx, 0.3, vec![]);
            assert_eq!(player.actions, [Action::Selected(expected)]);
        }
        let (mut player, ctx, _dir) = queue();
        frame(&mut player, &ctx, 0.1, vec![key(Key::ArrowDown)]);
        frame(&mut player, &ctx, 0.13, vec![key(Key::S)]);
        frame(&mut player, &ctx, 0.3, vec![]);
        assert_eq!(player.current, 2);
        frame(&mut player, &ctx, 0.5, vec![]);
        assert_eq!(player.actions, [Action::Selected(3), Action::Selected(4)]);
    }

    #[test]
    fn drag_can_reverse_and_cancel_without_click_or_auto_advance() {
        let (mut player, ctx, _dir) = queue();
        player.auto = true;
        let origin = pos2(160., 270.);
        frame(
            &mut player,
            &ctx,
            0.1,
            vec![pointer(origin, true), Event::PointerMoved(pos2(160., 120.))],
        );
        assert_eq!(player.swipe.adjacent, Some(2));
        frame(
            &mut player,
            &ctx,
            0.2,
            vec![Event::PointerMoved(pos2(160., 680.))],
        );
        assert_eq!(player.swipe.adjacent, Some(3));
        player.on_end(&mut Status {
            ended: true,
            ..Default::default()
        });
        frame(&mut player, &ctx, 0.3, vec![Event::WindowFocused(false)]);
        frame(&mut player, &ctx, 0.6, vec![]);
        assert_eq!(player.current, 0);
        assert!(player.actions.is_empty() && !player.swipe.engaged());
        assert!(player.scene.pending_click.is_none());
    }

    #[test]
    fn touch_uses_final_position_and_ignores_synthetic_mouse_release() {
        let (mut player, ctx, _dir) = queue();
        let touch = |phase, y| Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(5),
            phase,
            pos: pos2(160., y),
            force: None,
        };
        use egui::TouchPhase::{End, Move, Start};
        frame(
            &mut player,
            &ctx,
            0.1,
            vec![touch(Start, 630.), pointer(pos2(160., 630.), true)],
        );
        frame(&mut player, &ctx, 0.2, vec![touch(Move, 330.)]);
        assert!(player.swipe.dragging && player.swipe.offset.abs() < 0.5);
        frame(
            &mut player,
            &ctx,
            0.3,
            vec![
                touch(End, 190.),
                pointer(pos2(160., 330.), false),
                Event::PointerGone,
            ],
        );
        frame(&mut player, &ctx, 0.6, vec![]);
        assert_eq!(player.actions, [Action::Selected(3)]);
        assert!(!player.swipe.engaged());
    }

    #[test]
    fn losing_the_destination_during_the_slide_keeps_current_video() {
        let (mut player, ctx, _dir) = queue();
        frame(&mut player, &ctx, 0.1, vec![key(Key::ArrowDown)]);
        player.tasks[2].path = None;
        frame(&mut player, &ctx, 0.4, vec![]);
        assert!(player.actions.is_empty());
        assert_eq!(player.current, 0);
        assert!(!player.swipe.engaged());
        frame(
            &mut player,
            &ctx,
            0.5,
            vec![
                pointer(pos2(100., 625.), true),
                Event::PointerMoved(pos2(100., 2.)),
                Event::PointerGone,
            ],
        );
        frame(&mut player, &ctx, 0.8, vec![]);
        assert_eq!(player.actions, [Action::Selected(4)]);
    }

    #[test]
    fn comment_text_seek_and_actions_dont_start_a_video_drag() {
        let (mut player, ctx, _dir) = queue();
        let r = ctx.screen_rect();
        let (scale, scene) = layout(r);
        for rect in controls::rail_bounds(scene, scale) {
            assert!(!player.can_start(r, rect.center()));
        }
        assert!(!player.can_start(r, pos2(120., r.bottom() - 45. * scale)));
        player.scene.comments.open(&player.tasks[0], 0.);
        let sheet = player.scene.comments.panel_rect(scene);
        frame(
            &mut player,
            &ctx,
            0.5,
            vec![
                Event::PointerMoved(sheet.center()),
                pointer(sheet.center(), true),
            ],
        );
        frame(
            &mut player,
            &ctx,
            0.6,
            vec![Event::PointerMoved(pos2(120., 40.))],
        );
        assert!(!player.swipe.engaged());
        frame(
            &mut player,
            &ctx,
            0.7,
            vec![pointer(pos2(120., 40.), false)],
        );
        frame(
            &mut player,
            &ctx,
            0.8,
            vec![Event::PointerMoved(sheet.center()), wheel(-56.)],
        );
        assert!(!player.swipe.engaged());
        frame(
            &mut player,
            &ctx,
            0.9,
            vec![Event::PointerMoved(pos2(120., 40.)), wheel(-25.)],
        );
        frame(&mut player, &ctx, 0.94, vec![wheel(-12.)]);
        assert!(player.swipe.moving());
        for i in 1..=10 {
            frame(&mut player, &ctx, 0.94 + 0.05 * i as f64, vec![wheel(-12.)]);
        }
        assert_eq!(player.actions, [Action::Selected(3)]);
        assert!(!player.swipe.engaged());
    }
}
