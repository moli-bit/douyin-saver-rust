//! Finish a saved video on the download worker, before reporting completion.
use super::missing_social;
use anyhow::{ensure, Result};
use douyin_saver_rust::{
    download::{self, CommentPage},
    library::{self, comments},
    model::{Comment, Social, Task},
};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

pub(super) fn save(root: &Path, task: &Task, stop: &AtomicBool) -> String {
    save_with(
        root,
        task,
        stop,
        || download::comment_page(&task.work_id, false, stop),
        download::resolve_social,
        download::fetch_image,
    )
}

fn store_page(
    root: &Path,
    task: &Task,
    stop: &AtomicBool,
    fetch: impl FnOnce() -> Result<CommentPage>,
) -> Result<Option<(i64, CommentPage)>> {
    if comments::load(root, &task.work_id)?.is_some() {
        return Ok(None);
    }
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    let page = if task.social.comments == Some(0) {
        CommentPage {
            rows: Vec::new(),
            total: Some(0),
        }
    } else {
        fetch()?
    };
    ensure!(!stop.load(Ordering::Relaxed), "已取消");
    Ok(comments::insert_if_missing(root, &task.work_id, &page.rows)?.map(|batch| (batch, page)))
}

fn save_with(
    root: &Path,
    task: &Task,
    stop: &AtomicBool,
    page: impl FnOnce() -> Result<CommentPage>,
    resolve: impl FnOnce(&str, &AtomicBool) -> Result<Social>,
    image: impl Fn(&str) -> Result<Vec<u8>> + Sync,
) -> String {
    let mut missing = Vec::new();
    let fresh = store_page(root, task, stop, page).unwrap_or_else(|_| {
        missing.push("公开评论");
        None
    });
    if stop.load(Ordering::Relaxed) {
        return "，已停止补充互动数据".into();
    }

    // The first page can contain fewer comments than the published count.
    // Only a reported total can fill a missing count.
    let mut saved = task.clone();
    let total = fresh
        .as_ref()
        .and_then(|(_, page)| page.total)
        .filter(|_| task.social.comments.is_none());
    saved.social.comments = saved.social.comments.or(total);
    let mut patch = missing_social(&saved, stop, resolve, &image);
    if total.is_some() {
        patch.get_or_insert_default().comments = total;
    }
    if let Some(update) = patch {
        match library::save_social(root, task.id, &update)
            .and_then(|_| library::load(root, task.id))
        {
            Ok(current) => saved = current,
            Err(_) => missing.push("互动数据"),
        }
    }
    let social = &saved.social;
    if social.avatar.is_empty() {
        missing.push("作者头像");
    }
    if social.likes.is_none() || social.comments.is_none() || social.shares.is_none() {
        missing.push("互动数");
    }
    if let Some((batch, page)) = fresh {
        let faces = Comment::avatar_urls(&page.rows);
        if !save_faces(root, batch, &faces, stop, &image) {
            missing.push("部分评论头像");
        }
    }
    if stop.load(Ordering::Relaxed) {
        "，已停止补充互动数据".into()
    } else if missing.is_empty() {
        String::new()
    } else {
        format!("，未保存{}", missing.join("、"))
    }
}

// Join the bounded image workers before the job finishes. A failed image
// leaves the saved text and other images usable offline.
fn save_faces(
    root: &Path,
    batch: i64,
    urls: &[String],
    stop: &AtomicBool,
    image: &(impl Fn(&str) -> Result<Vec<u8>> + Sync),
) -> bool {
    let complete = AtomicBool::new(true);
    thread::scope(|scope| {
        for offset in 0..urls.len().min(3) {
            let complete = &complete;
            let worker = thread::Builder::new().name("saved-comment-avatar".into());
            if worker
                .spawn_scoped(scope, move || {
                    for url in urls.iter().skip(offset).step_by(3) {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if image(url)
                            .and_then(|bytes| comments::save_avatar(root, batch, url, &bytes))
                            .is_err()
                        {
                            complete.store(false, Ordering::Relaxed);
                        }
                    }
                })
                .is_err()
            {
                complete.store(false, Ordering::Relaxed);
            }
        }
    });
    complete.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn video(root: &Path, count: Option<u64>) -> Result<Task> {
        library::init(root)?;
        let file = library::author_dir(root, "85551", "小林")?.join("风景.mp4");
        std::fs::write(&file, b"sample")?;
        let task = Task {
            work_id: "7222211115551111111".into(),
            state: "done".into(),
            author: "小林".into(),
            author_uid: "85551".into(),
            path: Some(file),
            social: Social {
                likes: Some(0),
                comments: count,
                favorites: Some(9),
                shares: Some(11),
                avatar_url: "https://example.test/author".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        library::load(root, library::remember(root, &task)?)
    }

    fn no_resolve(_: &str, _: &AtomicBool) -> Result<Social> {
        panic!("unexpected work page request")
    }

    #[test]
    fn saves_video_stats_reply_and_avatars_before_playback_and_reuses_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let task = video(root, None)?;
        let stop = AtomicBool::new(false);
        let rows = vec![Comment {
            text: "在哪里".into(),
            avatar_url: "reader".into(),
            replies: vec![Comment {
                text: "北京".into(),
                likes: Some(3),
                avatar_url: "reader".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let images = AtomicUsize::new(0);
        let notice = save_with(
            root,
            &task,
            &stop,
            || {
                Ok(CommentPage {
                    rows: rows.clone(),
                    total: Some(146),
                })
            },
            no_resolve,
            |url| {
                images.fetch_add(1, Ordering::Relaxed);
                Ok(url.as_bytes().to_vec())
            },
        );
        assert!(notice.is_empty(), "{notice}");
        assert_eq!(images.load(Ordering::Relaxed), 2);
        library::init(root)?;
        let saved = library::load(root, task.id)?;
        let s = &saved.social;
        assert_eq!(
            (s.likes, s.comments, s.favorites, s.shares),
            (Some(0), Some(146), Some(9), Some(11))
        );
        assert_eq!(s.avatar, task.social.avatar_url.as_bytes());
        let (batch, list) = comments::load(root, &task.work_id)?.unwrap();
        assert_eq!(list, rows);
        assert_eq!(comments::avatars(root, batch)?["reader"], b"reader");
        assert!(save_with(
            root,
            &saved,
            &stop,
            || panic!("cached"),
            no_resolve,
            |_| panic!("cached")
        )
        .is_empty());
        assert_eq!(comments::load(root, &task.work_id)?, Some((batch, rows)));
        Ok(())
    }

    #[test]
    fn zero_comments_are_saved_without_opening_a_comment_page() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let task = video(root, Some(0))?;
        let notice = save_with(
            root,
            &task,
            &AtomicBool::new(false),
            || panic!("zero comments"),
            no_resolve,
            |_| Ok(vec![1]),
        );
        assert!(notice.is_empty());
        assert!(comments::load(root, &task.work_id)?.unwrap().1.is_empty());
        Ok(())
    }

    #[test]
    fn unavailable_image_does_not_lose_comments_or_other_avatars() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let task = video(root, Some(88))?;
        let notice = save_with(
            root,
            &task,
            &AtomicBool::new(false),
            || {
                Ok(CommentPage {
                    total: Some(90),
                    rows: vec![Comment {
                        text: "问题".into(),
                        avatar_url: "unavailable".into(),
                        replies: vec![Comment {
                            text: "回答".into(),
                            avatar_url: "reply".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                })
            },
            no_resolve,
            |url| {
                ensure!(url != "unavailable", "image missing");
                Ok(vec![1])
            },
        );
        assert!(notice.contains("评论头像"));
        let (batch, rows) = comments::load(root, &task.work_id)?.unwrap();
        assert_eq!(rows[0].replies[0].text, "回答");
        let avatars = comments::avatars(root, batch)?;
        assert_eq!(avatars.len(), 1);
        assert!(avatars.contains_key("reply"));
        assert_eq!(library::load(root, task.id)?.social.comments, Some(88));
        Ok(())
    }

    #[test]
    fn restricted_comments_and_late_cancellation_keep_the_download_retryable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let task = video(root, Some(12))?;
        let stop = AtomicBool::new(false);
        let notice = save_with(
            root,
            &task,
            &stop,
            || anyhow::bail!("login"),
            no_resolve,
            |_| Ok(vec![4]),
        );
        assert!(notice.contains("公开评论"));
        assert!(comments::load(root, &task.work_id)?.is_none());
        let saved = library::load(root, task.id)?;
        assert_eq!(saved.social.avatar, [4]);
        let notice = save_with(
            root,
            &saved,
            &stop,
            || {
                stop.store(true, Ordering::Relaxed);
                Ok(CommentPage {
                    rows: vec![Comment::default()],
                    total: Some(1),
                })
            },
            no_resolve,
            |_| panic!("cancelled"),
        );
        assert!(notice.contains("停止"));
        assert!(comments::load(root, &task.work_id)?.is_none());
        let saved = library::load(root, task.id)?;
        assert_eq!(saved.state, "done");
        assert_eq!(saved.social.comments, Some(12));
        assert!(saved.path.unwrap().is_file());
        Ok(())
    }
}
