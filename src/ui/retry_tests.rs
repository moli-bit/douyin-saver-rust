use super::*;

#[test]
fn retry_button_fits_toolbar_and_handles_empty_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    library::init(dir.path())?;
    let ctx = Ctx::default();
    let mut app = App::new(&ctx, dir.path().into(), logo()?)?;
    app.share = "未提交的分享内容".into();
    for width in [720., 1200.] {
        app.notice.clear();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 514.));
        let frame = |app: &mut App, events| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| app.draw(ctx))
        };
        let _ = frame(&mut app, vec![]);
        let out = frame(&mut app, vec![]);
        let mut labels = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t, s.clip_rect)),
            _ => None,
        });
        let (button, clip) = labels
            .clone()
            .find(|(t, _)| t.galley.text() == "一键重试")
            .expect("retry button visible on task page");
        let bounds = button.visual_bounding_rect();
        assert!(!button.galley.elided && button.galley.rows.len() == 1);
        assert!(
            screen.intersect(clip).contains_rect(bounds),
            "width {width}"
        );
        assert!(!labels.any(|(t, _)| {
            !std::ptr::eq(t, button) && t.visual_bounding_rect().intersects(bounds)
        }));
        let pos = bounds.center();
        for pressed in [true, false] {
            let events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = frame(&mut app, events);
        }
        assert!(app.notice.contains("没有可重试"), "width {width}");
        assert!(app.workers.active.is_empty());
        assert_eq!(app.share, "未提交的分享内容");
    }
    Ok(())
}
