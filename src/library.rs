//! Storage shared with the earlier downloader. Task IDs identify attempts; work IDs
//! identify public posts. An old post without an ID never borrows another post's data.
use crate::download::extract_url;
use crate::model::{Social, Task};
use anyhow::{ensure, Context, Result};
use chrono::Local;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior::Immediate};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod authors;
mod bgm;
pub mod comments;
mod files;
mod mp4;
mod removal;
#[cfg(test)]
mod tests;

pub use authors::{author_dir, refresh_author};
pub use bgm::attach_bgm;
use files::*;
pub use mp4::dimensions;
pub use removal::{delete, delete_record, record_only};

const DATABASE: &str = "下载记录.sqlite3";
const LOG: &str = "下载日志.txt";
const RECORDS: &str = "作品记录.json";
const FORMAT: &str = "%Y-%m-%d %H:%M:%S";

fn connect(root: &Path) -> Result<Connection> {
    plain_dir(root)?;
    let file = root.join(DATABASE);
    if present(&file)? {
        ensure!(plain(&file)?.is_file(), "下载记录位置无效");
    }
    let db = Connection::open(&file).context("无法打开下载记录")?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
    Ok(db)
}

pub fn init(root: &Path) -> Result<()> {
    fs::create_dir_all(root)?;
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    tx.execute_batch(include_str!("library/schema.sql"))?;
    tx.execute_batch("CREATE INDEX IF NOT EXISTS works_url ON works(url)")?;
    tx.commit()?;
    authors::repair(root, &mut db)?;
    fill_missing_resolutions(root, &db)?;
    authors::merge_previous(root, &mut db)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    clear_resolved(&tx)?;
    tx.commit()?;
    if db.query_row("SELECT EXISTS(SELECT 1 FROM tasks)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        let _ = export(root);
    }
    Ok(())
}

fn public_url(id: &str, album: bool) -> String {
    let kind = if album { "note" } else { "video" };
    format!("https://www.douyin.com/{kind}/{id}")
}

fn resolution(path: &Path) -> String {
    dimensions(path)
        .map(|(w, h)| format!("{w}×{h}"))
        .unwrap_or_default()
}

fn fill_missing_resolutions(root: &Path, db: &Connection) -> Result<()> {
    // Parsing MP4 headers can involve disk seeks. Do not hold a writer lock during this pass.
    let rows = db
        .prepare(
            "SELECT t.id,t.path,t.sizes FROM tasks t LEFT JOIN task_resolution r ON t.id=r.task_id
        WHERE t.state='done' AND t.path LIKE '%.mp4' AND r.task_id IS NULL AND t.sizes IS NOT NULL",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, raw, size) in rows {
        let Some(path) = path_from(root, &raw) else {
            continue;
        };
        if !path.is_file() || path.metadata().ok().map(|m| m.len()) != size.parse::<u64>().ok() {
            continue;
        }
        let label = resolution(&path);
        if !label.is_empty() {
            db.execute(
                "INSERT OR IGNORE INTO task_resolution(task_id,resolution)
                SELECT id,?1 FROM tasks WHERE id=?2 AND path=?3 AND sizes=?4",
                params![label, id, raw, size],
            )?;
        }
    }
    Ok(())
}

const SELECT:&str="SELECT t.id,t.work_id,t.title,t.author,coalesce(u.uid,l.uid,''),t.description,
    t.url,t.state,t.message,t.finished_at,t.path,t.sizes,coalesce(r.resolution,''),
    s.likes,s.comments,s.favorites,s.shares,coalesce(s.avatar_url,''),CASE WHEN length(s.avatar)<=2097152 THEN s.avatar END,
    coalesce(s.liked,0),coalesce(s.favorited,0),coalesce(s.updated_at,0)";
const JOIN:&str=" FROM tasks t LEFT JOIN work_authors u ON u.work_id=t.work_id
    LEFT JOIN legacy_task_folders l ON t.work_id='' AND l.task_id=t.id
    LEFT JOIN task_resolution r ON r.task_id=t.id
    LEFT JOIN work_social s ON s.work_id=CASE WHEN t.work_id='' THEN 'task:'||t.id ELSE t.work_id END";
const FILTER:&str=" WHERE (?1='' OR substr(t.finished_at,1,10)=?1) AND
    (?2='' OR instr(lower(t.author),?2)>0 OR instr(lower(t.title),?2)>0 OR instr(lower(t.description),?2)>0
    OR instr(lower(t.url),?2)>0 OR instr(t.work_id,?2)>0 OR instr(coalesce(u.uid,l.uid),?2)>0 OR instr(r.resolution,?3)>0)";
const ORDER: &str = " ORDER BY t.finished_at DESC,t.id DESC";

fn task_from_row(root: &Path, r: &Row<'_>) -> rusqlite::Result<Task> {
    let state: String = r.get(7)?;
    let raw: String = r.get(10)?;
    let sizes: Value = serde_json::from_str(&r.get::<_, Option<String>>(11)?.unwrap_or_default())
        .unwrap_or_default();
    let album = sizes.is_object();
    let path = if state == "done"
        && (album || (sizes.is_u64() && raw.to_ascii_lowercase().ends_with(".mp4")))
    {
        path_from(root, &raw)
    } else {
        None
    };
    Ok(Task {
        id: r.get(0)?,
        work_id: r.get(1)?,
        title: r.get(2)?,
        author: r.get(3)?,
        author_uid: r.get(4)?,
        description: r.get(5)?,
        url: r.get(6)?,
        state,
        message: r.get(8)?,
        finished_at: r.get(9)?,
        path,
        bytes: bytes(&sizes),
        album,
        pages: album_pages(&sizes),
        bgm_bytes: sizes[BGM].as_u64().unwrap_or_default(),
        resolution: r.get(12)?,
        social: Social {
            likes: r.get(13)?,
            comments: r.get(14)?,
            favorites: r.get(15)?,
            shares: r.get(16)?,
            avatar_url: r.get(17)?,
            avatar: r.get::<_, Option<Vec<u8>>>(18)?.unwrap_or_default(),
            liked: r.get(19)?,
            favorited: r.get(20)?,
            updated_at: r.get(21)?,
        },
    })
}

pub fn list(
    root: &Path,
    day: &str,
    keyword: &str,
    limit: usize,
    offset: usize,
) -> Result<(Vec<Task>, usize)> {
    let mut db = connect(root)?;
    let tx = db.transaction()?;
    let word = keyword.trim().to_lowercase();
    let size = word.replace(['x', '*'], "×").replace(' ', "");
    let count: usize = tx.query_row(
        &format!("SELECT count(*){JOIN}{FILTER}"),
        params![day, word, size],
        |r| r.get(0),
    )?;
    let rows = tx
        .prepare(&format!("{SELECT}{JOIN}{FILTER}{ORDER} LIMIT ?4 OFFSET ?5"))?
        .query_map(
            params![
                day,
                word,
                size,
                limit.min(i64::MAX as usize),
                offset.min(i64::MAX as usize)
            ],
            |r| task_from_row(root, r),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((rows, count))
}

pub fn days(root: &Path) -> Result<Vec<String>> {
    let db = connect(root)?;
    let rows=db.prepare("SELECT DISTINCT substr(finished_at,1,10) AS day FROM tasks WHERE finished_at<>'' ORDER BY day DESC")?
        .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn load(root: &Path, task_id: i64) -> Result<Task> {
    let db = connect(root)?;
    Ok(
        db.query_row(&format!("{SELECT}{JOIN} WHERE t.id=?1"), [task_id], |r| {
            task_from_row(root, r)
        })?,
    )
}

fn direct_id(url: &str) -> &str {
    url.rsplit('/').next().filter(|v| valid_id(v)).unwrap_or("")
}

/// Read all failed works, newest first, independently of the visible history page.
pub fn retry_candidates(root: &Path) -> Result<Vec<(String, String)>> {
    let mut db = connect(root)?;
    let tx = db.transaction()?;
    // Queued jobs can be cancelled before identification. Match those attempts
    // to an earlier known work by link, including its other share links.
    let mut aliases = HashMap::new();
    let mut attempts = Vec::new();
    let mut stmt = tx.prepare(&format!(
        "SELECT t.work_id,t.url,t.state='error' FROM tasks t
         WHERE t.finished_at >= (SELECT min(finished_at) FROM tasks WHERE state='error'){ORDER}"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut id: String = row.get(0)?;
        let link = extract_url(&row.get::<_, String>(1)?).unwrap_or_default();
        let failed: bool = row.get(2)?;
        let direct = direct_id(&link);
        let invalid_direct = link.starts_with("https://www.douyin.com/")
            && (direct.len() < 5 || (!id.is_empty() && direct != id));
        if failed && (link.is_empty() || invalid_direct) {
            continue;
        }
        if id.is_empty() {
            id = direct.to_owned();
        }
        if !id.is_empty() && !link.is_empty() {
            aliases.entry(link.clone()).or_insert_with(|| id.clone());
        }
        attempts.push((id, link, failed));
    }
    if attempts.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = HashSet::new();
    let mut links = HashSet::new();
    let mut saved =
        tx.prepare("SELECT id,url FROM works UNION ALL SELECT work_id,url FROM downloaded_urls")?;
    let mut rows = saved.query([])?;
    while let Some(row) = rows.next()? {
        ids.insert(row.get::<_, String>(0)?);
        if let Some(link) = extract_url(&row.get::<_, String>(1)?) {
            links.insert(link);
        }
    }
    let mut result = Vec::new();
    for (mut id, link, failed) in attempts {
        if id.is_empty() {
            id = aliases.remove(&link).unwrap_or_default();
        }
        // Both keys must be recorded even if one already matched.
        let new_id = id.is_empty() || ids.insert(id.clone());
        let new_link = links.insert(link.clone());
        if failed && new_id && new_link {
            result.push((id, link));
        }
    }
    Ok(result)
}

pub fn known_url(root: &Path, url: &str) -> Result<bool> {
    let Some(link) = extract_url(url) else {
        return Ok(false);
    };
    let db = connect(root)?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM works WHERE id=?1 OR url=?2
        UNION ALL SELECT 1 FROM downloaded_urls d JOIN works w ON w.id=d.work_id WHERE d.url=?2)",
        params![direct_id(&link), link],
        |r| r.get(0),
    )?)
}

fn alias(db: &Connection, id: &str, url: &str) -> Result<()> {
    if let Some(link) = extract_url(url) {
        let direct = direct_id(&link);
        if direct.is_empty() || direct == id {
            db.execute("INSERT OR REPLACE INTO downloaded_urls(url,work_id) SELECT ?1,id FROM works WHERE id=?2",params![link,id])?;
        }
    }
    Ok(())
}

pub fn existing(root: &Path, id: &str, url: &str) -> Result<Option<Task>> {
    ensure!(valid_id(id), "作品编号无效");
    let db = connect(root)?;
    alias(&db, id, url)?;
    let query = format!(
        "{SELECT},w.sizes{JOIN} JOIN works w ON t.work_id=w.id
        AND replace(t.path,char(92),'/')=replace(w.path,char(92),'/')
        WHERE t.state='done' AND w.id=?1 ORDER BY t.id DESC LIMIT 1"
    );
    let row = db
        .query_row(&query, [id], |r| {
            Ok((task_from_row(root, r)?, r.get::<_, String>(22)?))
        })
        .optional()?;
    if let Some((task, raw)) = row {
        if let Some(path) = &task.path {
            let expected = serde_json::from_str(&raw)?;
            if verify(path, &expected).is_ok() {
                return Ok(Some(task));
            }
        }
    }
    Ok(None)
}

fn clear_resolved(db: &Connection) -> Result<()> {
    let errors = db
        .prepare("SELECT id,work_id,url FROM tasks WHERE state='error'")?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if errors.is_empty() {
        return Ok(());
    }
    let latest: HashMap<String, i64> = db
        .prepare(
            "SELECT work_id,max(id) FROM tasks WHERE state='done' AND work_id<>'' GROUP BY work_id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut links = HashMap::<String, i64>::new();
    if errors.iter().any(|(_, id, _)| id.is_empty()) {
        let mut stmt = db.prepare(
            "SELECT work_id,url,id FROM tasks WHERE state='done'
            UNION ALL SELECT work_id,url,0 FROM downloaded_urls
            UNION ALL SELECT id,url,0 FROM works",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let Some(url) = extract_url(&row.get::<_, String>(1)?) else {
                continue;
            };
            if !id.is_empty() && !direct_id(&url).is_empty() && direct_id(&url) != id {
                continue;
            }
            let last = latest.get(&id).copied().unwrap_or(row.get(2)?);
            let seen = links.entry(url).or_default();
            *seen = (*seen).max(last);
        }
    }
    for (key, id, url) in errors {
        let later = if id.is_empty() {
            extract_url(&url).and_then(|u| links.get(&u).copied())
        } else {
            latest.get(&id).copied()
        };
        if later.is_some_and(|n| n > key) {
            remove_error(db, key)?;
        }
    }
    Ok(())
}

fn remove_error(db: &Connection, id: i64) -> Result<()> {
    db.execute("DELETE FROM task_resolution WHERE task_id IN (SELECT id FROM tasks WHERE id=?1 AND state='error')",[id])?;
    db.execute("DELETE FROM tasks WHERE id=?1 AND state='error'", [id])?;
    Ok(())
}

pub fn remember(root: &Path, task: &Task) -> Result<i64> {
    ensure!(
        matches!(task.state.as_str(), "done" | "error" | "cancel"),
        "任务尚未结束"
    );
    let success = task.state == "done";
    let mut raw = String::new();
    let mut sizes = None;
    let mut url = task.url.clone();
    let mut label = String::new();
    if success {
        ensure!(valid_id(&task.work_id), "作品编号无效");
        let path = task.path.as_deref().context("缺少保存位置")?;
        raw = relative(root, path)?;
        let found = snapshot(path)?;
        let album = found.sizes.is_object();
        sizes = Some(found.sizes.to_string());
        url = public_url(&task.work_id, album);
        if !album {
            label = resolution(path);
            if label.is_empty() {
                label = task.resolution.clone();
            }
        }
    }
    let now = if task.finished_at.is_empty() {
        Local::now().format(FORMAT).to_string()
    } else {
        task.finished_at.clone()
    };
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    if success {
        let work = &task.work_id;
        // Keep existing foreign keys, aliases and local marks when recovering a missing file.
        tx.execute(
            "INSERT INTO works(id,author,description,url,path,sizes) VALUES(?1,?2,?3,?4,?5,?6)
            ON CONFLICT(id) DO UPDATE SET author=excluded.author,description=excluded.description,
            url=excluded.url,path=excluded.path,sizes=excluded.sizes",
            params![work, task.author, task.description, url, raw, sizes],
        )?;
        if valid_id(&task.author_uid) {
            let uid: Option<String> = tx
                .query_row(
                    "SELECT uid FROM work_authors WHERE work_id=?1",
                    [work],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                uid.as_ref().is_none_or(|u| *u == task.author_uid),
                "作品作者 UID 与历史记录不符"
            );
            tx.execute(
                "INSERT OR IGNORE INTO work_authors(work_id,uid) VALUES(?1,?2)",
                params![work, task.author_uid],
            )?;
        }
        alias(&tx, work, &task.url)?;
    }
    tx.execute("INSERT INTO tasks(work_id,title,author,description,url,state,message,finished_at,path,sizes)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![task.work_id,task.title,task.author,task.description,url,task.state,task.message,now,raw,sizes])?;
    let id = tx.last_insert_rowid();
    if success {
        if !label.is_empty() {
            tx.execute(
                "INSERT INTO task_resolution(task_id,resolution) VALUES(?1,?2)",
                params![id, label],
            )?;
        }
        write_public(&tx, &task.work_id, &task.social)?;
        clear_resolved(&tx)?;
    }
    tx.commit()?;
    if success && valid_id(&task.author_uid) {
        let _ = authors::merge_legacy(root, &mut db, &task.author_uid);
    }
    // An open editor may lock exported reports. A committed download is still a success.
    let _ = export(root);
    Ok(id)
}

fn social_key(db: &Connection, id: i64) -> Result<String> {
    let work_id: String = db
        .query_row(
            "SELECT work_id FROM tasks WHERE id=?1 AND state='done'",
            [id],
            |r| r.get(0),
        )
        .context("未找到对应的下载记录")?;
    if work_id.is_empty() {
        return Ok(format!("task:{id}"));
    }
    ensure!(valid_id(&work_id), "作品编号无效");
    Ok(work_id)
}

pub fn mark(root: &Path, task_id: i64, field: &str, value: bool) -> Result<()> {
    ensure!(matches!(field, "liked" | "favorited"), "未知的互动标记");
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let key = social_key(&tx, task_id)?;
    tx.execute(
        &format!(
            "INSERT INTO work_social(work_id,{field}) VALUES(?1,?2)
        ON CONFLICT(work_id) DO UPDATE SET {field}=excluded.{field}"
        ),
        params![key, value],
    )?;
    tx.commit()?;
    Ok(())
}

fn write_public(db: &Connection, key: &str, s: &Social) -> Result<()> {
    let valid = |count: Option<u64>| count.and_then(|n| i64::try_from(n).ok());
    let counts = [
        valid(s.likes),
        valid(s.comments),
        valid(s.favorites),
        valid(s.shares),
    ];
    let avatar_url = if s.avatar_url.starts_with("https://") && s.avatar_url.len() <= 8192 {
        s.avatar_url.as_str()
    } else {
        ""
    };
    let avatar =
        (!s.avatar.is_empty() && s.avatar.len() <= 2_097_152).then_some(s.avatar.as_slice());
    let when = if counts.iter().any(Option::is_some) {
        if s.updated_at > 0 {
            s.updated_at
        } else {
            Local::now().timestamp()
        }
    } else {
        0
    };
    if when == 0 && avatar_url.is_empty() && avatar.is_none() {
        return Ok(());
    }
    db.execute(
        "INSERT OR IGNORE INTO work_social(work_id) VALUES(?1)",
        [key],
    )?;
    let (previous, stamp): (String, i64) = db.query_row(
        "SELECT avatar_url,updated_at FROM work_social WHERE work_id=?1",
        [key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let changed =
        !avatar_url.is_empty() && previous.split('?').next() != avatar_url.split('?').next();
    if (when > 0 && stamp > when) || (when == 0 && changed && !previous.is_empty()) {
        return Ok(());
    }
    // A recovered file or a late worker may only fill gaps in the saved snapshot.
    db.execute("UPDATE work_social SET likes=coalesce(likes,?2),comments=coalesce(comments,?3),
        favorites=coalesce(favorites,?4),shares=coalesce(shares,?5),
        avatar_url=CASE WHEN avatar IS NULL THEN coalesce(nullif(?6,''),avatar_url) ELSE avatar_url END,
        avatar=coalesce(avatar,?7),updated_at=max(updated_at,?8) WHERE work_id=?1",
        params![key,counts[0],counts[1],counts[2],counts[3],avatar_url,avatar,when])?;
    Ok(())
}

pub fn save_social(root: &Path, task_id: i64, social: &Social) -> Result<()> {
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let key = social_key(&tx, task_id)?;
    write_public(&tx, &key, social)?;
    tx.commit()?;
    Ok(())
}

pub fn export(root: &Path) -> Result<()> {
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let mut log = tempfile::NamedTempFile::new_in(root)?;
    writeln!(
        log,
        "时间\t状态\t作者\t标题\t分辨率\t相对路径\t作品ID\t信息"
    )?;
    {
        let mut stmt=tx.prepare("SELECT t.finished_at,t.state,t.author,t.title,coalesce(r.resolution,''),t.path,t.work_id,t.message
            FROM tasks t LEFT JOIN task_resolution r ON r.task_id=t.id ORDER BY t.finished_at DESC,t.id DESC")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let mut line = Vec::with_capacity(8);
            for i in 0..8 {
                let field: String = r.get(i)?;
                let field = if i == 1 {
                    match field.as_str() {
                        "done" => "已完成",
                        "cancel" => "已取消",
                        _ => "失败",
                    }
                } else {
                    &field
                };
                line.push(
                    field
                        .split(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            writeln!(log, "{}", line.join("\t"))?;
        }
    }
    let mut records = tempfile::NamedTempFile::new_in(root)?;
    {
        let mut stmt=tx.prepare("SELECT w.id,w.author,u.uid,w.description,w.url,r.resolution
            FROM works w LEFT JOIN work_authors u ON w.id=u.work_id
            LEFT JOIN task_resolution r ON r.task_id=(SELECT t.id FROM tasks t WHERE t.state='done' AND t.work_id=w.id
             AND replace(t.path,char(92),'/')=replace(w.path,char(92),'/') ORDER BY t.id DESC LIMIT 1)
            WHERE w.id<>'' ORDER BY w.rowid DESC")?;
        let mut rows = stmt.query([])?;
        let mut entries = Vec::new();
        while let Some(r) = rows.next()? {
            let mut v = json!({"作品ID": r.get::<_,String>(0)?, "作者":r.get::<_,String>(1)?,
                "作品描述":r.get::<_,String>(3)?,"URL":r.get::<_,String>(4)?});
            if let Some(uid) = r.get::<_, Option<String>>(2)? {
                v["作者UID"] = json!(uid);
            }
            if let Some(label) = r.get::<_, Option<String>>(5)? {
                v["分辨率"] = json!(label);
            }
            entries.push(v);
        }
        serde_json::to_writer_pretty(&mut records, &entries)?;
        writeln!(records)?;
    }
    let log_export = log.persist(root.join(LOG));
    let records_export = records.persist(root.join(RECORDS));
    log_export.context("无法更新下载日志")?;
    records_export.context("无法更新作品记录")?;
    tx.commit()?;
    Ok(())
}
