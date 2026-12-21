//! Plan changes in an uncommitted transaction. Roll back on refusal or cancellation.
use super::*;

#[cfg(windows)]
#[path = "recycle.rs"]
mod shell;

const CHANGED: &str = "作品位置或下载记录已更新，请刷新后重试";

fn verified(root: &Path, raw: &str, sizes: Option<&str>) -> bool {
    let Some(path) = path_from(root, raw) else {
        return false;
    };
    let Some(expected) = sizes.and_then(|s| serde_json::from_str(s).ok()) else {
        return false;
    };
    verify(&path, &expected).is_ok()
}

/// Only allow recycling when the exact saved task is still on disk, unchanged
/// and with unambiguous ownership. Orphaned rows may be forgotten independently.
fn inspect(root: &Path, db: &Connection, task: &Task) -> Result<(bool, String)> {
    ensure!(
        task.id > 0 && matches!(task.state.as_str(), "error" | "cancel" | "done"),
        "无效的任务"
    );
    let (id, state, raw, sizes): (String, String, String, Option<String>) = db
        .query_row(
            "SELECT work_id,state,path,sizes FROM tasks WHERE id=?1",
            [task.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .context(CHANGED)?;
    ensure!(id == task.work_id && state == task.state, CHANGED);
    let key = raw.replace('\\', "/");
    if state != "done" {
        return Ok((true, key));
    }
    let Some(path) = path_from(root, &raw) else {
        return Ok((true, key));
    };
    ensure!(task.path.as_ref().is_none_or(|p| *p == path), CHANGED);
    if (!id.is_empty() && !valid_id(&id)) || !verified(root, &raw, sizes.as_deref()) {
        return Ok((true, key));
    }
    ensure!(task.path.is_some(), CHANGED);
    let conflicting: bool = db.query_row(
        "SELECT EXISTS(
        SELECT 1 FROM tasks WHERE state='done' AND replace(path,char(92),'/')=?1 COLLATE NOCASE
          AND (work_id<>?2 OR (?2='' AND author<>?3))
        UNION ALL SELECT 1 FROM works WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE AND id<>?2
        UNION ALL SELECT 1 FROM author_folders WHERE folder=?4 COLLATE NOCASE AND uid<>?5)",
        params![
            key,
            id,
            task.author,
            entry_name(path.parent().context(CHANGED)?)?,
            task.author_uid
        ],
        |r| r.get(0),
    )?;
    Ok((conflicting, key))
}

pub fn record_only(root: &Path, task: &Task) -> Result<bool> {
    Ok(inspect(root, &connect(root)?, task)?.0)
}

fn remove_attempt(db: &Connection, key: i64) -> Result<()> {
    db.execute("DELETE FROM task_resolution WHERE task_id=?1", [key])?;
    db.execute("DELETE FROM legacy_task_folders WHERE task_id=?1", [key])?;
    db.execute(
        "DELETE FROM work_social WHERE work_id=?1",
        [format!("task:{key}")],
    )?;
    db.execute("DELETE FROM tasks WHERE id=?1", [key])?;
    Ok(())
}

/// If the active copy was removed, prefer another verified download, keeping
/// its aliases, author binding and local marks. Never claim an unrelated file.
fn reconcile(root: &Path, db: &Connection, id: &str, removed: &str) -> Result<()> {
    if !id.is_empty() {
        db.execute(
            "DELETE FROM work_comments WHERE work_id=?1
             AND NOT EXISTS(SELECT 1 FROM tasks WHERE work_id=?1 AND state='done')",
            [id],
        )?;
        let current: Option<String> = db
            .query_row(
                "SELECT replace(path,char(92),'/') FROM works WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if current
            .as_ref()
            .is_none_or(|path| path.eq_ignore_ascii_case(removed))
        {
            let mut any = false;
            let mut replacement = None;
            {
                let mut stmt=db.prepare("SELECT id,path,sizes FROM tasks WHERE work_id=?1 AND state='done' ORDER BY id DESC")?;
                let mut rows = stmt.query([id])?;
                while let Some(row) = rows.next()? {
                    any = true;
                    let path: String = row.get(1)?;
                    if verified(root, &path, row.get::<_, Option<String>>(2)?.as_deref()) {
                        replacement = Some(row.get::<_, i64>(0)?);
                        break;
                    }
                }
            }
            if let Some(key) = replacement {
                db.execute("INSERT INTO works(id,author,description,url,path,sizes)
                   SELECT work_id,author,description,url,path,sizes FROM tasks WHERE id=?1
                   ON CONFLICT(id) DO UPDATE SET author=excluded.author,description=excluded.description,
                   url=excluded.url,path=excluded.path,sizes=excluded.sizes",[key])?;
            } else {
                db.execute("DELETE FROM downloaded_urls WHERE work_id=?1", [id])?;
                db.execute("DELETE FROM work_authors WHERE work_id=?1", [id])?;
                db.execute("DELETE FROM works WHERE id=?1", [id])?;
                if !any {
                    db.execute("DELETE FROM work_social WHERE work_id=?1", [id])?;
                }
            }
        }
    }
    if !removed.is_empty() {
        db.execute("DELETE FROM covers WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE
            AND NOT EXISTS(SELECT 1 FROM tasks WHERE state='done' AND replace(path,char(92),'/')=?1 COLLATE NOCASE
            UNION ALL SELECT 1 FROM works WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE)",[removed])?;
    }
    Ok(())
}

/// Never escalate a record-only confirmation to touching a file, even if a
/// missing file reappeared while the confirmation dialog was open.
pub fn delete_record(root: &Path, task: &Task) -> Result<()> {
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let (only, raw) = inspect(root, &tx, task)?;
    ensure!(only, CHANGED);
    remove_attempt(&tx, task.id)?;
    if task.state == "done" {
        reconcile(root, &tx, &task.work_id, &raw)?;
    }
    tx.commit()?;
    let _ = export(root);
    Ok(())
}

pub fn delete(root: &Path, task: &Task) -> Result<()> {
    if record_only(root, task)? {
        return delete_record(root, task);
    }
    #[cfg(windows)]
    return delete_with(root, task, shell::recycle);

    #[cfg(not(windows))]
    delete_with(root, task, |_, _| {
        anyhow::bail!("此位置不支持安全回收，未执行删除。")
    })
}

/// Both recycling and attaching a soundtrack modify the whole saved album.
/// Hold its reservations until the filesystem and all matching rows agree.
pub(super) struct Saved<'a> {
    pub tx: rusqlite::Transaction<'a>,
    pub raw: String,
    pub ids: Vec<i64>,
    pub current: bool,
    pub before: Snapshot,
    _work: Option<Reservation>,
    _author: Option<Reservation>,
}

pub(super) fn lock_saved<'a>(
    db: &'a mut Connection,
    root: &Path,
    task: &Task,
) -> Result<Saved<'a>> {
    ensure!(task.id > 0, "无效的任务编号");
    let id = &task.work_id;
    let path = task.path.as_deref().context("未找到作品文件")?;
    ensure!(
        root.is_absolute() && path.is_absolute() && task.state == "done",
        "作品位置无效"
    );
    let raw = relative(root, path)?.replace('\\', "/");
    let folder = entry_name(path.parent().context("作品目录无效")?)?;
    let _work = if id.is_empty() {
        None
    } else {
        Some(reserve(root, id, false)?)
    };
    let tx = db.transaction_with_behavior(Immediate)?;

    let mut ids = Vec::new();
    let mut owner = None;
    let mut sizes = None;
    {
        let mut stmt = tx.prepare(
            "SELECT t.id,t.work_id,t.sizes,t.author,coalesce(a.uid,l.uid,'')
          FROM tasks t LEFT JOIN work_authors a ON t.work_id=a.work_id
          LEFT JOIN legacy_task_folders l ON t.work_id='' AND t.id=l.task_id
          WHERE t.state='done' AND replace(t.path,char(92),'/')=?1 COLLATE NOCASE",
        )?;
        let mut rows = stmt.query([&raw])?;
        while let Some(r) = rows.next()? {
            let size: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
            let uid: String = r.get(4)?;
            ensure!(
                r.get::<_, String>(1)? == *id
                    && (!id.is_empty() || r.get::<_, String>(3)? == task.author)
                    && sizes.as_ref().is_none_or(|s| *s == size)
                    && owner.as_ref().is_none_or(|u| *u == uid),
                "同一位置有冲突的任务记录，已取消操作"
            );
            sizes = Some(size);
            owner = Some(uid);
            ids.push(r.get::<_, i64>(0)?);
        }
    }
    ensure!(
        ids.contains(&task.id),
        "作品位置或下载记录已更新，请刷新后重试"
    );
    let owner = owner.context("作品作者记录无效")?;
    let expected = sizes.context("作品大小记录无效")?;
    ensure!(
        owner == task.author_uid
            && task.album == expected.is_object()
            && (!task.album
                || (task.bytes == bytes(&expected)
                    && task.pages == album_pages(&expected)
                    && task.bgm_bytes == expected[BGM].as_u64().unwrap_or_default())),
        CHANGED
    );
    let mut current = false;
    {
        let mut stmt = tx.prepare(
            "SELECT id,sizes FROM works WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE",
        )?;
        let mut rows = stmt.query([&raw])?;
        while let Some(row) = rows.next()? {
            let size: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            ensure!(
                !id.is_empty() && row.get::<_, String>(0)? == *id && size == expected,
                "同一位置有冲突的作品记录，已取消操作"
            );
            current = true;
        }
    }
    let conflict: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM author_folders WHERE folder=?1 COLLATE NOCASE AND uid<>?2)",
        params![folder, owner],
        |r| r.get(0),
    )?;
    ensure!(!conflict, "作者目录归属不一致，已取消操作");
    let _author = if owner.is_empty() {
        None
    } else {
        Some(reserve(root, &owner, true)?)
    };
    let before = verify(path, &expected)?;
    Ok(Saved {
        tx,
        raw,
        ids,
        current,
        before,
        _work,
        _author,
    })
}

pub(super) fn delete_with(
    root: &Path,
    task: &Task,
    recycle: impl FnOnce(&Path, &Snapshot) -> Result<()>,
) -> Result<()> {
    let mut db = connect(root)?;
    let saved = lock_saved(&mut db, root, task)?;
    let path = task.path.as_deref().context(CHANGED)?;
    let Saved {
        tx,
        raw,
        ids,
        before,
        ..
    } = saved;
    for key in ids {
        remove_attempt(&tx, key)?;
    }
    reconcile(root, &tx, &task.work_id, &raw)?;
    recycle(path, &before)?;
    ensure!(!present(path)?, "未能移入回收站，保留了下载记录");
    tx.commit()
        .context("作品已移入回收站，但记录未能更新。如需恢复，请在回收站中还原。")?;
    let _ = export(root);
    Ok(())
}
