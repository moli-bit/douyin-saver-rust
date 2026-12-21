//! A work keeps its identity while its pages switch between stills and MP4s.
use super::{Engine, Instant, Player, Status};

const STILL_MS: i64 = 5_000;

#[derive(Default)]
pub(super) struct Still {
    elapsed: f64,
    last: Option<f64>,
    paused: bool,
}

impl Still {
    // Only count time after the image is on screen, at the chosen playback speed.
    pub(super) fn tick(&mut self, now: f64, rate: f32) {
        if let Some(last) = self.last.replace(now) {
            if !self.paused {
                self.elapsed += (now - last).max(0.) * 1000. * f64::from(rate);
            }
        }
    }

    pub(super) fn status(&self) -> Status {
        Status {
            time: (self.elapsed as i64).min(STILL_MS),
            duration: STILL_MS,
            paused: self.paused,
            ended: self.elapsed >= STILL_MS as f64,
            ..Default::default()
        }
    }

    pub(super) fn seek(&mut self, ms: i64) {
        self.elapsed = ms.clamp(0, STILL_MS - 1) as f64;
        self.last = None;
    }

    pub(super) fn toggle(&mut self) {
        self.paused = !self.paused;
        self.last = None;
    }
}

impl Player {
    pub(super) fn status(&self) -> Status {
        if let Some(still) = &self.scene.still {
            still.status()
        } else {
            self.engine.as_ref().map(Engine::status).unwrap_or_default()
        }
    }

    pub(super) fn turn_page(&mut self, delta: isize) {
        let count = self.tasks[self.current].pages.len();
        if count > 1 {
            let index = (self.scene.page as isize + delta).rem_euclid(count as isize);
            self.change_page(index as usize);
        }
    }

    pub(super) fn change_page(&mut self, index: usize) {
        if !self.scene.busy && index < self.tasks[self.current].pages.len() {
            self.load_media(index, self.status().paused);
        }
    }

    pub(super) fn load_media(&mut self, index: usize, paused: bool) {
        self.scene.page = index;
        self.scene.still = None;
        self.scene.image = None;
        self.scene.poster = None;
        self.scene.background = None;
        self.scene.error = None;
        self.scene.pending_click = None;
        self.scene.preview_seek = None;
        self.scene.reported_end = false;
        self.scene.started = None;

        let task = &self.tasks[self.current];
        let path = if task.album {
            let Some(path) = task.page_path(index) else {
                if let Some(engine) = &mut self.engine {
                    engine.stop();
                    // Keep a paused album paused on retry or on the next page.
                    if paused {
                        engine.pause(true);
                    }
                }
                self.scene.error = Some(format!("第 {} 页文件缺失或大小有变化", index + 1));
                return;
            };
            path
        } else {
            task.path.clone().expect("playable video")
        };
        let volume = self.effective_volume();
        let engine = self.engine.get_or_insert_with(Engine::new);
        self.scene.started = Some(Instant::now());
        if task.album && !task.pages[index].motion() {
            self.scene.still = Some(Still {
                paused,
                ..Default::default()
            });
            engine.still(path);
        } else {
            engine.play(path, if paused { 0 } else { volume }, self.rate);
            if paused {
                engine.pause(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        tests::{click, frame},
        *,
    };
    use crate::model::AlbumPage;
    use std::{fs, path::Path, thread};

    fn album(root: &Path, id: i64, count: u32) -> Task {
        let dir = root.join(id.to_string());
        fs::create_dir(&dir).unwrap();
        let mut task = Task {
            id,
            album: true,
            path: Some(dir.clone()),
            ..Default::default()
        };
        for i in 1..=count {
            let name = format!("{i:02}.webp");
            let path = dir.join(&name);
            image::RgbImage::new(i * 10, 30).save(&path).unwrap();
            task.pages.push(AlbumPage {
                name,
                bytes: path.metadata().unwrap().len(),
            });
        }
        task
    }

    fn wait_frame(p: &mut Player, ctx: &egui::Context, now: f64) {
        let start = Instant::now();
        loop {
            frame(p, ctx, now, vec![]);
            assert!(p.scene.error.is_none(), "{:?}", p.scene.error);
            if p.scene.image.is_some() {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "page {}",
                p.scene.page
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn keys_arrows_track_and_horizontal_drag_only_change_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        p.open(vec![album(dir.path(), 1, 3), album(dir.path(), 2, 1)], 1);
        wait_frame(&mut p, &ctx, 0.);
        click(&mut p, &ctx, 0.1, pos2(324., 347.));
        assert_eq!(p.scene.page, 1);
        wait_frame(&mut p, &ctx, 0.2);
        assert_eq!(p.scene.image.as_ref().unwrap().size(), [20, 30]);
        click(&mut p, &ctx, 0.3, pos2(50., 347.));
        assert_eq!(p.scene.page, 0);
        click(&mut p, &ctx, 0.4, pos2(362., 702.));
        assert_eq!(p.scene.page, 2);
        frame(&mut p, &ctx, 0.5, vec![key(Key::ArrowRight)]);
        assert_eq!(p.scene.page, 0);
        frame(&mut p, &ctx, 0.6, vec![key(Key::ArrowLeft)]);
        assert_eq!(p.scene.page, 2);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        let a = pos2(300., 285.);
        let b = pos2(140., 292.);
        frame(
            &mut p,
            &ctx,
            0.7,
            vec![button(a, true), Event::PointerMoved(b)],
        );
        frame(&mut p, &ctx, 0.8, vec![button(b, false)]);
        wait_frame(&mut p, &ctx, 0.9);
        assert_eq!((p.current, p.scene.page), (0, 0));
        assert!(p.scene.pending_click.is_none());
        assert_eq!(p.actions, [Action::Selected(1)]);
        frame(&mut p, &ctx, 1., vec![key(Key::ArrowDown)]);
        frame(&mut p, &ctx, 1.3, vec![]);
        assert_eq!((p.current, p.scene.page), (1, 0));
        assert_eq!(p.actions, [Action::Selected(1), Action::Selected(2)]);
    }

    #[test]
    fn arrow_release_at_end_does_not_skip_a_page() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        p.open(vec![album(dir.path(), 1, 3)], 1);
        wait_frame(&mut p, &ctx, 0.);
        click(&mut p, &ctx, 4.995, pos2(324., 347.));
        wait_frame(&mut p, &ctx, 5.1);
        assert_eq!(p.scene.page, 1);
    }

    #[test]
    fn still_clock_pauses_and_loops_album_before_advancing_to_next_work() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        p.open(vec![album(dir.path(), 1, 2), album(dir.path(), 2, 1)], 1);
        wait_frame(&mut p, &ctx, 0.);
        frame(&mut p, &ctx, 1., vec![key(Key::Space)]);
        let mut release = key(Key::Space);
        if let Event::Key { pressed, .. } = &mut release {
            *pressed = false;
        }
        frame(&mut p, &ctx, 12., vec![release]);
        assert!(p.status().paused);
        assert_eq!(p.status().time, 1000);
        frame(&mut p, &ctx, 13., vec![key(Key::ArrowRight)]);
        wait_frame(&mut p, &ctx, 14.);
        assert_eq!(p.scene.page, 1);
        assert!(p.status().paused);
        frame(&mut p, &ctx, 15., vec![key(Key::Space)]);
        assert!(!p.status().paused);
        p.rate = 2.;
        frame(&mut p, &ctx, 15.1, vec![]);
        frame(&mut p, &ctx, 17.7, vec![]);
        assert_eq!((p.current, p.scene.page), (0, 0));
        p.auto = true;
        wait_frame(&mut p, &ctx, 18.);
        frame(&mut p, &ctx, 20.6, vec![]);
        assert_eq!((p.current, p.scene.page), (0, 1));
        wait_frame(&mut p, &ctx, 21.);
        frame(&mut p, &ctx, 23.6, vec![]);
        assert_eq!((p.current, p.scene.page), (1, 0));
        assert_eq!(p.actions, [Action::Selected(1), Action::Selected(2)]);
    }

    #[test]
    fn missing_page_can_be_retried_without_resetting_the_album() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        let task = album(dir.path(), 1, 3);
        let path = task.page_path(1).unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        p.open(vec![task], 1);
        p.toggle(&p.status());
        p.change_page(1);
        assert!(p.scene.error.as_deref().unwrap().contains("第 2 页"));
        fs::write(&path, bytes).unwrap();
        p.toggle(&p.status());
        wait_frame(&mut p, &ctx, 1.);
        assert_eq!(p.scene.page, 1);
        assert!(p.status().paused);
        assert_eq!(p.actions, [Action::Selected(1)]);
    }

    #[test]
    #[ignore = "Requires TEST_VLC and a complete offline TEST_ALBUM_ROOT library"]
    fn saved_albums_decode_in_recorded_order() {
        let root = std::path::PathBuf::from(std::env::var_os("TEST_ALBUM_ROOT").unwrap());
        assert!(root.join("下载记录.sqlite3").is_file());
        let (tasks, _) = crate::library::list(&root, "", "", usize::MAX, 0).unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        p.engine = Some(Engine::start(
            std::env::var_os("TEST_VLC").unwrap().into(),
            true,
        ));
        let mut pages = 0;
        for task in tasks.into_iter().filter(|t| t.album) {
            let id = task.id;
            let count = task.pages.len();
            assert!(count > 0);
            p.open(vec![task], id);
            for i in 0..count {
                if i > 0 {
                    p.turn_page(1);
                }
                wait_frame(&mut p, &ctx, pages as f64);
                assert_eq!(p.scene.page, i);
                assert_eq!(p.scene.still.is_none(), p.tasks[0].pages[i].motion());
                pages += 1;
            }
            assert_eq!(std::mem::take(&mut p.actions), [Action::Selected(id)]);
            eprintln!(
                "Decoded {count} pages, {} MP4",
                p.tasks[0].pages.iter().filter(|p| p.motion()).count()
            );
        }
        assert!(pages > 0);
    }

    #[test]
    #[ignore = "Requires TEST_VIDEO and TEST_VLC"]
    fn motion_page_alone_and_between_stills_uses_only_one_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut p = Player::default();
        p.engine = Some(Engine::start(
            std::env::var_os("TEST_VLC").unwrap().into(),
            true,
        ));
        let mut task = album(dir.path(), 1, 2);
        let bytes = fs::copy(
            std::env::var_os("TEST_VIDEO").unwrap(),
            task.path.as_ref().unwrap().join("motion.mp4"),
        )
        .unwrap();
        task.pages.insert(
            1,
            AlbumPage {
                name: "motion.mp4".into(),
                bytes,
            },
        );
        let mut single = task.clone();
        single.id = 2;
        single.pages = vec![task.pages[1].clone()];
        p.open(vec![task, single], 2);
        wait_frame(&mut p, &ctx, 0.);
        assert!(p.scene.still.is_none());
        p.turn_page(1);
        assert_eq!((p.current, p.scene.page), (1, 0));
        p.select(0);
        wait_frame(&mut p, &ctx, 1.);
        assert_eq!(p.engine.as_ref().unwrap().status().duration, 0);
        p.toggle(&p.status());
        p.turn_page(1);
        wait_frame(&mut p, &ctx, 2.);
        assert!(p.scene.still.is_none() && p.status().paused);
        p.toggle(&p.status());
        let start = Instant::now();
        while p.status().time == 0 || p.status().paused {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(20));
        }
        p.seek(&p.status(), p.status().duration - 400);
        while p.scene.page == 1 {
            frame(&mut p, &ctx, 2. + start.elapsed().as_secs_f64(), vec![]);
            assert!(start.elapsed() < Duration::from_secs(6));
            thread::sleep(Duration::from_millis(16));
        }
        wait_frame(&mut p, &ctx, 9.);
        assert_eq!(p.scene.image.as_ref().unwrap().size(), [20, 30]);
        assert_eq!(p.engine.as_ref().unwrap().status().duration, 0);
        assert_eq!(p.actions, [Action::Selected(2), Action::Selected(1)]);
    }
}
