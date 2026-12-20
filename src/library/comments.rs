//! Public comments belong to a work, including when the saved list is empty.
use super::*;
use crate::model::Comment;

const MAX_AVATAR_BYTES: usize = 4 * 1024 * 1024;

pub fn load(root: &Path, work_id: &str) -> Result<Option<(i64, Vec<Comment>)>> {
    ensure!(valid_id(work_id), "作品编号无效");
    let saved = connect(root)?
        .query_row(
            "SELECT batch_id,comments_json FROM work_comments WHERE work_id=?1",
            [work_id],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((batch, json)) = saved else {
        return Ok(None);
    };
    Ok(Some((batch, serde_json::from_str(&json)?)))
}

/// Replace the list and discard its old avatars in one statement. Each refresh
/// gets a new batch ID so late avatar writes cannot affect the current list.
pub fn replace(root: &Path, work_id: &str, rows: &[Comment]) -> Result<i64> {
    store(root, work_id, rows, true)?.context("未找到对应的下载记录")
}

/// A download finishing after a manual refresh must leave the refreshed list intact.
pub fn insert_if_missing(root: &Path, work_id: &str, rows: &[Comment]) -> Result<Option<i64>> {
    store(root, work_id, rows, false)
}

fn store(root: &Path, work_id: &str, rows: &[Comment], replace: bool) -> Result<Option<i64>> {
    ensure!(valid_id(work_id), "作品编号无效");
    let db = connect(root)?;
    let written = db.execute(
        "INSERT OR REPLACE INTO work_comments(work_id,comments_json)
         SELECT ?1,?2 WHERE EXISTS(SELECT 1 FROM tasks WHERE work_id=?1 AND state='done')
         AND (?3 OR NOT EXISTS(SELECT 1 FROM work_comments WHERE work_id=?1))",
        params![work_id, serde_json::to_string(rows)?, replace],
    )?;
    Ok((written == 1).then(|| db.last_insert_rowid()))
}

pub fn avatars(root: &Path, batch_id: i64) -> Result<HashMap<String, Vec<u8>>> {
    let db = connect(root)?;
    let mut stmt = db.prepare(
        "SELECT url,image FROM comment_avatars WHERE batch_id=?1 AND length(image) BETWEEN 1 AND ?2",
    )?;
    let images = stmt.query_map(params![batch_id, MAX_AVATAR_BYTES], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    Ok(images.collect::<rusqlite::Result<_>>()?)
}

pub fn save_avatar(root: &Path, batch_id: i64, url: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        !url.is_empty() && (1..=MAX_AVATAR_BYTES).contains(&bytes.len()),
        "评论头像无效"
    );
    connect(root)?.execute(
        "INSERT OR REPLACE INTO comment_avatars(batch_id,url,image) VALUES(?1,?2,?3)",
        params![batch_id, url, bytes],
    )?;
    Ok(())
}
