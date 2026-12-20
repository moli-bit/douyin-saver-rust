//! Resolution-independent player artwork. All motion is time based, in egui points.
use eframe::egui::{
    text::{LayoutJob, TextFormat},
    vec2, Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2,
};
use regex::Regex;
use std::f32::consts::{PI, TAU};
use std::sync::LazyLock;

pub(super) const WHITE: Color32 = Color32::WHITE;
pub(super) const RED: Color32 = Color32::from_rgb(255, 44, 85);
pub(super) const GOLD: Color32 = Color32::from_rgb(255, 184, 0);
pub(super) const INK: Color32 = Color32::from_rgb(12, 13, 18);
const SHADOW: Color32 = Color32::from_black_alpha(155);
const TOPIC: Color32 = Color32::from_rgb(255, 221, 72);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SocialIcon {
    Heart,
    Comment,
    Star,
    Share,
}

#[derive(Clone, Copy)]
pub(super) struct Flash {
    pub position: Pos2,
    pub kind: SocialIcon,
    pub double_tap: bool,
    pub at: f64,
}

pub(super) fn fade(p: &Painter, r: Rect, top: Color32, bottom: Color32) {
    let mut m = Mesh::default();
    m.colored_vertex(r.left_top(), top);
    m.colored_vertex(r.right_top(), top);
    m.colored_vertex(r.right_bottom(), bottom);
    m.colored_vertex(r.left_bottom(), bottom);
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    p.add(Shape::mesh(m));
}

pub(super) fn text(
    p: &Painter,
    at: Pos2,
    align: Align2,
    value: &str,
    size: f32,
    color: Color32,
    shadow: bool,
) {
    let font = FontId::proportional(size);
    if shadow {
        p.text(at + vec2(0., 1.4), align, value, font.clone(), SHADOW);
    }
    p.text(at, align, value, font, color);
}

pub(super) fn cubic(points: &mut Vec<Pos2>, a: Pos2, b: Pos2, end: Pos2) {
    let start = points.last().copied().unwrap_or_default();
    for i in 1..=12 {
        let t = i as f32 / 12.;
        let u = 1. - t;
        points.push(
            (start.to_vec2() * u.powi(3)
                + a.to_vec2() * (3. * u * u * t)
                + b.to_vec2() * (3. * u * t * t)
                + end.to_vec2() * t.powi(3))
            .to_pos2(),
        );
    }
}

// Concave silhouettes are drawn as a triangle fan around a point visible
// from every edge. A one-point transparent outer rim smooths edges at all DPIs.
fn fan(p: &Painter, center: Pos2, points: &[Pos2], top: Color32, bottom: Color32) {
    let bounds = Rect::from_points(points);
    let height = bounds.height().max(1.);
    let mix = |y: f32| {
        let t = ((y - bounds.top()) / height).clamp(0., 1.);
        let blend = |a: u8, b: u8| (a as f32 * (1. - t) + b as f32 * t).round() as u8;
        Color32::from_rgba_premultiplied(
            blend(top.r(), bottom.r()),
            blend(top.g(), bottom.g()),
            blend(top.b(), bottom.b()),
            blend(top.a(), bottom.a()),
        )
    };
    let mut m = Mesh::default();
    m.colored_vertex(center, mix(center.y));
    for &a in points {
        m.colored_vertex(a, mix(a.y));
        m.colored_vertex(a + (a - center).normalized() * 0.95, Color32::TRANSPARENT);
    }
    let n = points.len() as u32;
    for i in 0..n {
        let a = 1 + 2 * i;
        let b = 1 + 2 * ((i + 1) % n);
        m.add_triangle(0, a, b);
        m.add_triangle(a, b, a + 1);
        m.add_triangle(a + 1, b, b + 1);
    }
    p.add(Shape::mesh(m));
}

fn heart(p: &Painter, center: Pos2, size: f32, tilt: f32, top: Color32, bottom: Color32) {
    let (sn, cs) = tilt.sin_cos();
    let pt = |x: f32, y: f32| {
        let (x, y) = (x - 16., y - 16.);
        center + vec2(cs * x - sn * y, sn * x + cs * y) * (size / 32.)
    };
    let mut points = vec![pt(16., 6.6)];
    cubic(&mut points, pt(10., -2.8), pt(0., 3.4), pt(0., 11.2));
    cubic(&mut points, pt(0., 18.6), pt(8., 24.), pt(15.1, 30.5));
    cubic(&mut points, pt(15.7, 31.), pt(16.3, 31.), pt(16.9, 30.5));
    cubic(&mut points, pt(24., 24.), pt(32., 18.6), pt(32., 11.2));
    cubic(&mut points, pt(32., 3.4), pt(22., -2.8), pt(16., 6.6));
    fan(p, center, &points, top, bottom);
}

fn star(p: &Painter, center: Pos2, size: f32, color: Color32) {
    let raw = (0..10)
        .map(|i| {
            let angle = i as f32 * PI / 5. - PI / 2.;
            center + Vec2::angled(angle) * size * (if i % 2 == 0 { 0.58 } else { 0.245 })
        })
        .collect::<Vec<_>>();
    let mut points = vec![];
    for i in 0..10 {
        let here = raw[i];
        let f = if i % 2 == 0 { 0.21 } else { 0.085 };
        points.push(here.lerp(raw[(i + 9) % 10], f));
        cubic(&mut points, here, here, here.lerp(raw[(i + 1) % 10], f));
    }
    fan(p, center, &points, color, color);
}

fn radial_burst(p: &Painter, c: Pos2, r: f32, progress: f32, starburst: bool) {
    let t = progress.clamp(0., 1.);
    let color = if starburst { GOLD } else { RED };
    let strength = (1. - t).powf(0.76);
    let distance = r * (0.50 + 1.26 * (1. - (1. - t).powi(3)));
    if t < 0.6 {
        p.circle_stroke(
            c,
            r * (0.26 + t * 1.8),
            Stroke::new(2.7 * (1. - t), color.gamma_multiply(strength)),
        );
    }
    for i in 0..12 {
        let spoke = Vec2::angled(i as f32 * TAU / 12. - 0.18);
        let tint = match i % 4 {
            0 => WHITE,
            1 if starburst => Color32::from_rgb(255, 235, 119),
            1 => Color32::from_rgb(255, 160, 188),
            _ => color,
        }
        .gamma_multiply(strength);
        let point = c + spoke * distance * (if i % 2 == 0 { 1. } else { 0.8 });
        if i % 2 == 0 {
            p.line_segment(
                [point, point + spoke * (0.36 * r * strength)],
                Stroke::new(0.11 * r * strength, tint),
            );
        } else {
            p.circle_filled(point, 0.085 * r * strength, tint);
        }
    }
}

pub(super) fn tap_flash(p: &Painter, flash: Flash, t: f32, scale: f32) {
    if !(0.0..0.85).contains(&t) {
        return;
    }
    let progress = t / 0.85;
    let pop = (t / 0.20).min(1.);
    let settle = 1. + 2.3 * (pop - 1.).powi(3) + 1.3 * (pop - 1.).powi(2);
    let alpha = ((1. - progress) / 0.42).min(1.);
    let size = (0.32 + 0.68 * settle + 0.20 * progress.powi(2)) * 86. * scale;
    let c = flash.position - vec2(0., (7. * pop + 56. * progress.powi(3)) * scale);
    if t < 0.51 {
        radial_burst(p, flash.position, 42. * scale, t / 0.51, false);
    }
    for i in 0..6 {
        let f = (progress * 1.4 - i as f32 * 0.048).clamp(0., 1.);
        let a = (1. - f) * 0.95;
        if f == 0. || f == 1. {
            continue;
        }
        let v = Vec2::angled(-2.99 + i as f32 * 0.58);
        let at = flash.position
            + v * ((1. - (1. - f).powi(3)) * scale * (74. + (i % 3) as f32 * 16.))
            - vec2(0., scale * 27. * f);
        heart(
            p,
            at,
            (12. + (i % 3) as f32 * 5.) * scale * (1. - 0.55 * f),
            v.x * 0.63,
            Color32::from_rgb(255, 121, 174).gamma_multiply(a),
            RED.gamma_multiply(a),
        );
    }
    heart(
        p,
        c + vec2(1.5, 4.),
        size * 1.01,
        -0.21,
        Color32::from_black_alpha((60. * alpha) as u8),
        Color32::from_black_alpha((55. * alpha) as u8),
    );
    heart(
        p,
        c,
        size,
        -0.21,
        Color32::from_rgb(255, 87, 144).gamma_multiply(alpha),
        Color32::from_rgb(255, 25, 65).gamma_multiply(alpha),
    );
}

pub(super) fn social_icon(
    p: &Painter,
    kind: SocialIcon,
    at: Pos2,
    size: f32,
    active: bool,
    hover: f32,
    elapsed: Option<f32>,
) {
    let t = elapsed.unwrap_or(10.);
    let pop = (t / 0.46).clamp(0., 1.);
    let bump = (pop * PI).sin() * 0.20 - (pop * TAU).sin() * 0.12;
    let c = at + vec2(0., -size * bump * 0.35);
    let size = size * (1. + bump + hover * 0.085);
    if t < 0.5 && active && matches!(kind, SocialIcon::Heart | SocialIcon::Star) {
        radial_burst(p, at, size * 0.56, t / 0.5, kind == SocialIcon::Star)
    }
    let fill = match kind {
        SocialIcon::Heart if active => RED,
        SocialIcon::Star if active => GOLD,
        _ => WHITE,
    };
    for (center, color, shade) in [(c + vec2(0., 2.), SHADOW, true), (c, fill, false)] {
        let at = |x: f32, y: f32| center + vec2(x - 16., y - 16.) * (size / 32.);
        match kind {
            SocialIcon::Heart => heart(p, center, size, 0., color, color),
            SocialIcon::Star => star(p, center, size, color),
            SocialIcon::Comment => {
                let mut points = vec![at(16., 2.)];
                cubic(&mut points, at(37., 2.), at(37., 23.), at(17., 31.));
                points.push(at(17.5, 26.));
                cubic(&mut points, at(-4., 28.), at(-5., 2.), at(16., 2.));
                fan(p, center, &points, color, color);
                if !shade {
                    for i in 0..3 {
                        let phase = (t - (i as f32) * 0.075).clamp(0., 0.32) / 0.32;
                        let rise = (phase * PI).sin();
                        p.circle_filled(
                            at(9. + 7. * i as f32, 14. - rise * 4.),
                            size * (0.069 + rise * 0.017),
                            if rise > 0.15 {
                                RED
                            } else {
                                Color32::from_black_alpha(185)
                            },
                        );
                    }
                    if t < 0.52 {
                        let k = t / 0.52;
                        for i in 0..3 {
                            let dir = Vec2::angled(-2.46 + 0.79 * i as f32);
                            p.line_segment(
                                [
                                    c + dir * size * (0.48 + 0.4 * k),
                                    c + dir * size * (0.69 + 0.3 * k),
                                ],
                                Stroke::new(2.4, WHITE.gamma_multiply(1. - k)),
                            );
                        }
                    }
                }
            }
            SocialIcon::Share => {
                // A curved tail and a rounded arrow head.
                // Build the tail as strips so its inside curve stays concave.
                let mut tail = Mesh::default();
                for i in 0..=16 {
                    let u = i as f32 / 16.;
                    let x = 0.65 + u * 17.6;
                    let top = 28.5 - 19.5 * (1. - (1. - u).powi(4)).sqrt();
                    let bottom = 29. - 9. * (1. - (1. - u).powi(3));
                    tail.colored_vertex(at(x, top), color);
                    tail.colored_vertex(at(x, bottom), color);
                    let a = i * 2;
                    if i > 0 {
                        tail.add_triangle(a - 2, a - 1, a);
                        tail.add_triangle(a - 1, a, a + 1);
                    }
                }
                p.add(Shape::mesh(tail));
                p.add(Shape::convex_polygon(
                    vec![
                        at(17., 3.),
                        at(19., 2.),
                        at(31., 13.),
                        at(31., 15.),
                        at(19., 26.),
                        at(17., 25.),
                    ],
                    color,
                    Stroke::NONE,
                ));
            }
        }
    }
}

pub(super) fn play(p: &Painter, at: Pos2, size: f32, playing: bool, color: Color32) {
    if playing {
        for dx in [-0.21, 0.21] {
            p.rect_filled(
                Rect::from_center_size(at + vec2(dx * size, 0.), vec2(size * 0.245, size * 0.96)),
                (size * 0.064).round() as u8,
                color,
            );
        }
    } else {
        let q = |x: f32, y: f32| at + vec2(x, y) * size;
        p.add(Shape::convex_polygon(
            vec![
                q(-0.34, -0.47),
                q(-0.25, -0.47),
                q(0.45, -0.05),
                q(0.45, 0.05),
                q(-0.25, 0.47),
                q(-0.34, 0.47),
            ],
            color,
            Stroke::NONE,
        ));
    }
}

pub(super) fn full(p: &Painter, c: Pos2, size: f32, restore: bool) {
    for x in [-1., 1.] {
        for y in [-1., 1.] {
            let corner = c + vec2(x, y) * (size * if restore { 0.17 } else { 0.46 });
            let d = size * if restore { 0.29 } else { -0.29 };
            p.add(Shape::line(
                vec![corner + vec2(x * d, 0.), corner, corner + vec2(0., y * d)],
                Stroke::new(2., WHITE),
            ));
        }
    }
}

pub(super) fn audio(p: &Painter, c: Pos2, size: f32, silent: bool) {
    let pt = |x: f32, y: f32| c + vec2(x, y) * size;
    p.add(Shape::line(
        vec![
            pt(-0.48, -0.16),
            pt(-0.28, -0.16),
            pt(-0.03, -0.4),
            pt(-0.03, 0.4),
            pt(-0.28, 0.16),
            pt(-0.48, 0.16),
            pt(-0.48, -0.16),
        ],
        Stroke::new(1.85, WHITE),
    ));
    if silent {
        for d in [-1., 1.] {
            p.line_segment(
                [pt(0.18, 0.13 * d), pt(0.45, -0.13 * d)],
                Stroke::new(1.8, WHITE),
            );
        }
    } else {
        for radius in [0.25, 0.45] {
            p.add(Shape::line(
                (0..=10)
                    .map(|i| c + Vec2::angled((i as f32 / 10. - 0.5) * 1.62) * size * radius)
                    .collect(),
                Stroke::new(1.8, WHITE),
            ));
        }
    }
}

fn caption_job(text: &str, width: f32, scale: f32) -> LayoutJob {
    // Tags can touch the preceding text, emoji or each other. Only include
    // combining marks after a real tag character so the # keycap stays plain.
    static HASHTAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[#＃][ \u{3000}]*[\p{L}\p{N}_][\p{L}\p{N}\p{M}_]*").unwrap());
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    job.wrap.max_rows = 3;
    job.wrap.break_anywhere = true;
    let mut append = |part: &str, color| {
        if part.is_empty() {
            return;
        }
        job.append(
            part,
            0.,
            TextFormat {
                font_id: FontId::proportional(14.5 * scale),
                color,
                line_height: Some(21. * scale),
                ..Default::default()
            },
        );
    };
    let mut offset = 0;
    for tag in HASHTAG.find_iter(text) {
        append(&text[offset..tag.start()], WHITE);
        append(tag.as_str(), TOPIC);
        offset = tag.end();
    }
    append(&text[offset..], WHITE);
    job
}

pub(super) fn caption(
    p: &Painter,
    bounds: Rect,
    author: &str,
    stamp: &str,
    text: &str,
    scale: f32,
) {
    let galley = p.layout_job(caption_job(text, bounds.width(), scale));
    let origin = bounds.left_bottom() - vec2(0., galley.size().y);
    p.galley_with_override_text_color(origin + vec2(0., 1.5), galley.clone(), SHADOW);
    p.galley(origin, galley, WHITE);
    let mut by = LayoutJob::default();
    by.wrap.max_width = bounds.width();
    by.wrap.max_rows = 1;
    by.append(
        &format!("@{}", author.trim_start_matches('@')),
        0.,
        TextFormat::simple(FontId::proportional(17.5 * scale), WHITE),
    );
    if !stamp.is_empty() {
        let short = stamp.chars().take(16).collect::<String>();
        by.append(
            &format!("   ·   {short}"),
            0.,
            TextFormat::simple(
                FontId::proportional(12.5 * scale),
                Color32::from_white_alpha(205),
            ),
        );
    }
    let by = p.layout_job(by);
    let top = origin - vec2(0., by.size().y + 5. * scale);
    p.galley_with_override_text_color(top + vec2(0., 1.5), by.clone(), SHADOW);
    p.galley(top, by, WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_tags(text: &str, expected: &[&str]) {
        let job = caption_job(text, 260., 1.);
        assert_eq!(job.text, text);
        let tags: Vec<_> = job
            .sections
            .iter()
            .filter_map(|s| {
                if s.format.color == TOPIC {
                    Some(&job.text[s.byte_range.clone()])
                } else {
                    assert_eq!(s.format.color, WHITE);
                    None
                }
            })
            .collect();
        assert_eq!(tags, expected);
    }

    #[test]
    fn topics_without_leading_spaces() {
        check_tags("今天是个好天气=ω=.💬#Test舞", &["#Test舞"]);
        check_tags(
            "公园的雨后清晨៸៸᳐⦁⩊⦁៸៸᳐ ੭ﾞ # 小水滴 # 清晨散步 # cos",
            &["# 小水滴", "# 清晨散步", "# cos"],
        );
        check_tags("一起跳舞🎶#Test舞", &["#Test舞"]);
        check_tags(
            "中文＃全角#紧邻#第2段_舞蹈",
            &["＃全角", "#紧邻", "#第2段_舞蹈"],
        );
    }

    #[test]
    fn topics_stop_at_punctuation_and_line_breaks() {
        check_tags(
            "「#春天」#日常，正文\n#旅行！🥳＃音乐.完",
            &["#春天", "#日常", "#旅行", "＃音乐"],
        );
        check_tags("# ＃ #️⃣ 。。。 #cafe\u{301}！", &["#cafe\u{301}"]);
        check_tags("普通文字 #，＃", &[]);
    }
}
