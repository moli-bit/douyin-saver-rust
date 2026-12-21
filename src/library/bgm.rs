//! Add one staged soundtrack to a verified album without adopting any other files.
use super::*;

pub fn attach_bgm(root: &Path, task: &Task, staged_file: &Path) -> Result<()> {
    ensure!(
        task.album && !task.pages.is_empty() && task.bgm_bytes == 0 && valid_id(&task.work_id),
        "此作品无法补充背景音乐"
    );
    let album = task.path.as_deref().context("图集目录不可用")?;
    let stage = staged_file.parent().context("背景音乐暂存目录无效")?;
    ensure!(
        stage.parent() == Some(root)
            && entry_name(stage)?.starts_with(".dy-BGM-")
            && entry_name(staged_file)? == BGM,
        "背景音乐暂存位置无效"
    );
    plain_dir(stage)?;
    let target = album.join(BGM);
    let mut db = connect(root)?;
    let saved = removal::lock_saved(&mut db, root, task)?;
    let mut expected = saved.before;
    ensure!(!present(&target)?, "图集已有背景音乐");
    expected.add_bgm(staged_file)?;
    let sizes = expected.sizes.to_string();
    let tx = saved.tx;
    for id in saved.ids {
        ensure!(
            tx.execute("UPDATE tasks SET sizes=?1 WHERE id=?2", params![sizes, id])? == 1,
            "更新图集任务失败"
        );
    }
    // The active copy of the same work may be in a different album directory.
    if saved.current {
        ensure!(
            tx.execute(
                "UPDATE works SET sizes=?1 WHERE id=?2",
                params![sizes, task.work_id]
            )? == 1,
            "更新图集作品失败"
        );
    }

    no_replace(staged_file, &target)?;
    let commit = (|| -> Result<()> {
        ensure!(snapshot(album)? == expected, "图集内容发生变化，已取消操作");
        tx.commit()?;
        Ok(())
    })();
    if let Err(error) = commit {
        // Never move a replacement file into the auto-cleaned staging directory.
        plain_dir(stage)?;
        plain_dir(album.parent().context("图集位置无效")?)?;
        plain_dir(album)?;
        ensure!(expected.same_bgm(&target), "背景音乐文件已变化，无法回退");
        no_replace(&target, staged_file).context("未能回退背景音乐文件，请检查图集目录")?;
        return Err(error);
    }
    // Neither exported report contains the size manifest.
    Ok(())
}
