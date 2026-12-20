//! Run with a local MP4 path (or TEST_VIDEO) and vlc/ beside the demo executable.
//! This harness does not use the production database, browser, or clipboard.
use douyin_saver_rust::{
    model::{Social, Task},
    player::{Action, Player},
};
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::path::PathBuf;

struct Demo {
    player: Player,
    queue: Vec<Task>,
    status: String,
}

impl eframe::App for Demo {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("竖屏播放测试");
            ui.label("双击点赞 · 滚轮切换 · Z 点赞 · C 收藏 · P 评论");
            ui.label("所有操作仅在测试窗口中生效");
            ui.separator();
            if ui.button("重新播放").clicked() {
                self.player.open(self.queue.clone(), 1)
            }
            ui.label(&self.status);
        });
        for action in self.player.show(ctx) {
            self.status = format!("{action:?}");
            eprintln!("{}", self.status);
            if let Action::Mark(id, field, value) = action {
                if let Some(task) = self.queue.iter_mut().find(|t| t.id == id) {
                    if field == "liked" {
                        task.social.liked = value
                    }
                    if field == "favorited" {
                        task.social.favorited = value
                    }
                }
            }
        }
    }
}

fn demo_task(id: i64, path: PathBuf) -> Task {
    let title = format!("色彩与光影 · 第 {id} 段");
    Task {
        id,
        author: "测试作者".into(),
        description: format!("{title}  #光影 #生活记录"),
        title,
        path: Some(path),
        state: "done".into(),
        social: Social {
            likes: Some(154000),
            comments: Some(3788),
            favorites: Some(8867),
            shares: Some(31000),
            liked: id == 2,
            favorited: id == 3,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn main() -> eframe::Result {
    let mut paths = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if paths.is_empty() {
        if let Some(path) = std::env::var_os("TEST_VIDEO") {
            paths.push(path.into());
        }
    }
    if paths.is_empty() {
        eprintln!("Usage: portrait_demo.exe <movie.mp4> [other.mp4 ...]");
        return Ok(());
    }
    if paths.len() == 1 {
        paths.resize(3, paths[0].clone())
    }
    let queue = paths
        .into_iter()
        .enumerate()
        .map(|(i, p)| demo_task(i as i64 + 1, p))
        .collect::<Vec<_>>();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([380., 175.]),
        ..Default::default()
    };
    eframe::run_native(
        "Player demo",
        options,
        Box::new(move |cc| {
            if let Ok(data) = std::fs::read(r"C:\Windows\Fonts\msyh.ttc") {
                let mut fonts = FontDefinitions::default();
                fonts
                    .font_data
                    .insert("zh".into(), FontData::from_owned(data).into());
                fonts
                    .families
                    .get_mut(&FontFamily::Proportional)
                    .unwrap()
                    .push("zh".into());
                cc.egui_ctx.set_fonts(fonts)
            }
            let mut player = Player::default();
            player.open(queue.clone(), 1);
            Ok(Box::new(Demo {
                player,
                queue,
                status: String::new(),
            }))
        }),
    )
}
