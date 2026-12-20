//! Folder names are mutable. Keep all paths relative to the same root and identify authors by UID.
use super::*;
use std::collections::BTreeMap;

fn registered(root: &Path, uid: &str, folder: &str) -> Result<PathBuf> {
    ensure!(
        valid_id(uid) && plain_name(folder) && folder.ends_with(&format!("[{uid}]")),
        "作者目录记录无效"
    );
    let path = root.join(folder);
    if present(&path)? {
        plain_dir(&path)?;
    }
    Ok(path)
}

fn folder_row(db: &Connection, uid: &str) -> Result<Option<(String, String)>> {
    Ok(db
        .query_row(
            "SELECT nickname,folder FROM author_folders WHERE uid=?1",
            [uid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn index(root: &Path) -> Result<HashMap<String, Vec<String>>> {
    let mut by_uid = HashMap::<String, Vec<String>>::new();
    for entry in fs::read_dir(root)? {
        let p = entry?.path();
        let Ok(name) = entry_name(&p) else { continue };
        let Some((_, id)) = name.strip_suffix(']').and_then(|s| s.rsplit_once('[')) else {
            continue;
        };
        if valid_id(id) && p.is_dir() {
            by_uid
                .entry(id.to_owned())
                .or_default()
                .push(name.to_owned());
        }
    }
    Ok(by_uid)
}

fn update_paths(db: &Connection, uid: &str, author: &str, old: &str, new: &str) -> Result<()> {
    for table in ["works", "tasks"] {
        db.execute(
            &format!(
                "UPDATE {table} SET author=?1,path=?2||substr(path,length(?3)+1)
            WHERE substr(replace(path,char(92),'/'),1,length(?3)+1)=?3||'/'"
            ),
            params![author, new, old],
        )?;
    }
    db.execute(
        "UPDATE OR REPLACE covers SET path=?1||substr(path,length(?2)+1)
        WHERE substr(replace(path,char(92),'/'),1,length(?2)+1)=?2||'/'",
        params![new, old],
    )?;
    db.execute(
        "UPDATE author_folders SET folder=?1,nickname=?2 WHERE uid=?3",
        params![new, author, uid],
    )?;
    Ok(())
}

/// A manually changed folder may be rebound only when its UID is unique and every
/// file in it is a previously recorded work with the expected name and size.
fn verify_directory(
    db: &Connection,
    uid: &str,
    old: &str,
    folder: &Path,
    allow_empty: bool,
) -> Result<()> {
    plain_dir(folder)?;
    let new = entry_name(folder)?;
    let conflict: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM author_folders
        WHERE folder=?1 COLLATE NOCASE AND uid<>?2)",
        params![new, uid],
        |r| r.get(0),
    )?;
    ensure!(!conflict, "该目录已属于其他作者");
    let mut claims = HashMap::<String, Value>::new();
    let mut stmt=db.prepare("WITH paths(path,sizes,owner) AS (
        SELECT replace(w.path,char(92),'/'),w.sizes,a.uid FROM works w
        LEFT JOIN work_authors a ON a.work_id=w.id UNION ALL
        SELECT replace(t.path,char(92),'/'),t.sizes,coalesce(a.uid,l.uid) FROM tasks t
        LEFT JOIN work_authors a ON a.work_id=t.work_id
        LEFT JOIN legacy_task_folders l ON t.work_id='' AND l.task_id=t.id WHERE t.state='done')
        SELECT path,sizes,coalesce(owner,'') FROM paths WHERE substr(path,1,instr(path,'/')-1) COLLATE NOCASE IN (?1,?2)")?;
    let mut rows = stmt.query(params![old, new])?;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        let (parent, file) = raw.split_once('/').context("作品路径无效")?;
        ensure!(
            parent == old && plain_name(file) && row.get::<_, String>(2)? == uid,
            "目录中存在其他作者的作品"
        );
        let sizes: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if let Some(known) = claims.get(file) {
            ensure!(*known == sizes, "同一路径存在冲突的记录");
        } else {
            claims.insert(file.to_owned(), sizes);
        }
    }
    let mut matched = false;
    for item in fs::read_dir(folder)? {
        let p = item?.path();
        let sizes = claims
            .get(entry_name(&p)?)
            .context("作者目录中有未登记的文件")?;
        verify(&p, sizes)?;
        matched = true;
    }
    ensure!(allow_empty || matched, "没有可核对的作品");
    Ok(())
}

fn rebind(
    root: &Path,
    db: &Connection,
    uid: &str,
    author: &str,
    old: &str,
    found: &str,
) -> Result<()> {
    let original = registered(root, uid, old)?;
    let current = registered(root, uid, found)?;
    verify_directory(db, uid, old, &current, false)?;
    ensure!(!present(&original)?, "原目录仍存在，请检查保存位置");
    update_paths(db, uid, author, old, found)
}

pub(super) fn repair(root: &Path, db: &mut Connection) -> Result<()> {
    let candidates = index(root)?;
    let registered = db
        .prepare("SELECT uid,folder FROM author_folders")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (uid, old) in registered {
        let Some([found]) = candidates.get(&uid).map(Vec::as_slice) else {
            continue;
        };
        if *found == old {
            continue;
        }
        let Ok(_lock) = reserve(root, &uid, true) else {
            continue;
        };
        let tx = db.transaction_with_behavior(Immediate)?;
        if let Some((nickname, name)) = folder_row(&tx, &uid)? {
            if name == old && rebind(root, &tx, &uid, &nickname, &old, found).is_ok() {
                tx.commit()?;
            }
        }
    }
    Ok(())
}

// Keep file system changes reversible until SQLite has committed.
#[derive(Default)]
struct Moves {
    pairs: Vec<(PathBuf, PathBuf)>,
    created: Option<PathBuf>,
}
impl Moves {
    fn rename(&mut self, from: &Path, to: &Path) -> Result<()> {
        no_replace(from, to)?;
        self.pairs.push((from.to_owned(), to.to_owned()));
        Ok(())
    }
    fn committed(mut self) {
        self.pairs.clear();
        self.created = None;
    }
}
impl Drop for Moves {
    fn drop(&mut self) {
        for (from, to) in self.pairs.iter().rev() {
            let _ = no_replace(to, from);
        }
        if let Some(new) = self.created.take() {
            let _ = fs::remove_dir(new);
        }
    }
}

fn prepare(
    root: &Path,
    db: &Connection,
    uid: &str,
    author: &str,
    moves: &mut Moves,
) -> Result<PathBuf> {
    let base = nickname(author);
    let mut row = folder_row(db, uid)?;
    if let Some((previous, old)) = &row {
        if !present(&registered(root, uid, old)?)? {
            if let Some(found) = index(root)?.get(uid) {
                ensure!(found.len() == 1, "该 UID 对应多个文件夹，请先检查目录");
                rebind(root, db, uid, previous, old, &found[0])?;
                row = Some((previous.clone(), found[0].clone()));
            }
        }
    }
    let mut target = String::new();
    for i in 1..=10000 {
        let name = if i == 1 {
            format!("{base} [{uid}]")
        } else {
            format!("{base} ({i}) [{uid}]")
        };
        if let Some((_, old)) = &row {
            if old.eq_ignore_ascii_case(&name) {
                target = old.clone();
                break;
            }
        }
        if !present(&root.join(&name))?
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM author_folders WHERE folder=? COLLATE NOCASE)",
                [&name],
                |r| r.get::<_, bool>(0),
            )?
        {
            target = name;
            break;
        }
    }
    ensure!(!target.is_empty(), "作者目录重名过多");
    let folder = root.join(&target);
    if let Some((previous, old)) = row {
        let source = registered(root, uid, &old)?;
        if !present(&source)? {
            fs::create_dir(&folder)?;
            moves.created = Some(folder.clone());
        } else if old != target {
            verify_directory(db, uid, &old, &source, true)?;
            moves
                .rename(&source, &folder)
                .context("无法更新作者目录，请先关闭占用该目录的程序")?;
        }
        if old != target || previous != author {
            update_paths(db, uid, author, &old, &target)?;
        }
    } else {
        fs::create_dir(&folder)?;
        moves.created = Some(folder.clone());
        db.execute(
            "INSERT INTO author_folders(uid,nickname,folder) VALUES(?1,?2,?3)",
            params![uid, author, target],
        )?;
    }
    Ok(folder)
}

pub fn author_dir(root: &Path, uid: &str, author: &str) -> Result<PathBuf> {
    let author = author.trim();
    if !valid_id(uid) || author.is_empty() {
        let folder = root.join(nickname(author));
        ensure_dir(&folder)?;
        return Ok(folder);
    }
    let _guard = reserve(root, uid, true)?;
    let mut db = connect(root)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let mut moves = Moves::default();
    let path = prepare(root, &tx, uid, author, &mut moves)?;
    tx.commit()?;
    moves.committed();
    Ok(path)
}

fn free_name(root: &Path, db: &Connection, folder: &Path, source: &Path) -> Result<PathBuf> {
    let original = entry_name(source)?;
    let (stem, extension) = if source.is_dir() {
        (original, "")
    } else {
        (
            &original[..original.len() - 4],
            &original[original.len() - 4..],
        )
    };
    for n in 1..=10000 {
        let path = if n == 1 {
            folder.join(original)
        } else {
            folder.join(format!("{stem} ({n}){extension}"))
        };
        if present(&path)? {
            continue;
        }
        let rel = relative(root, &path)?.replace('\\', "/");
        let taken: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE
            UNION ALL SELECT 1 FROM works WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE)",
            [rel],
            |r| r.get(0),
        )?;
        if !taken {
            return Ok(path);
        }
    }
    anyhow::bail!("同名作品过多")
}

fn move_cover(db: &Connection, old: &str, new: &str) -> Result<()> {
    db.execute(
        "UPDATE OR REPLACE covers SET path=?1 WHERE replace(path,char(92),'/')=?2",
        params![new, old.replace('\\', "/")],
    )?;
    Ok(())
}

pub fn refresh_author(root: &Path, task: &Task, uid: &str, author: &str) -> Result<()> {
    let author = author.trim();
    ensure!(
        valid_id(uid) && !author.is_empty() && valid_id(&task.work_id),
        "缺少可验证的作者或作品编号"
    );
    let _work = reserve(root, &task.work_id, false)?;
    let mut db = connect(root)?;
    {
        let _owner = reserve(root, uid, true)?;
        let tx = db.transaction_with_behavior(Immediate)?;
        let (raw, size, owner): (String, String, String) = tx.query_row(
            "SELECT w.path,w.sizes,coalesce(u.uid,'')
             FROM works w LEFT JOIN work_authors u ON u.work_id=w.id WHERE w.id=?1",
            [&task.work_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let file = path_from(root, &raw).context("保存路径无效")?;
        ensure!(
            task.state == "done"
                && task.path.as_ref() == Some(&file)
                && (owner.is_empty() || owner == uid),
            "文件位置或作者已变更，请重新选择"
        );
        let size: Value = serde_json::from_str(&size)?;
        verify(&file, &size)?;
        let folder = entry_name(file.parent().unwrap())?;
        let prior: Option<String> = tx
            .query_row(
                "SELECT uid FROM author_folders WHERE folder=?1 COLLATE NOCASE",
                [folder],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            prior.as_deref().is_none_or(|x| x == uid),
            "该目录已绑定其他作者"
        );
        let old = raw.replace('\\', "/");
        let conflict:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE state='done' AND replace(path,char(92),'/')=?1 COLLATE NOCASE
            AND work_id<>?2 UNION ALL SELECT 1 FROM works WHERE replace(path,char(92),'/')=?1 COLLATE NOCASE AND id<>?2)",params![old,task.work_id],|r|r.get(0))?;
        ensure!(!conflict, "原目录存在冲突记录，已保留原位置");
        tx.execute(
            "INSERT OR IGNORE INTO work_authors(work_id,uid) VALUES(?1,?2)",
            params![task.work_id, uid],
        )?;
        let mut moves = Moves::default();
        let dest = prepare(root, &tx, uid, author, &mut moves)?;
        if prior.is_none() {
            let target = free_name(root, &tx, &dest, &file)?;
            let new = relative(root, &target)?;
            tx.execute(
                "UPDATE works SET path=?1,author=?2 WHERE id=?3",
                params![new, author, task.work_id],
            )?;
            tx.execute("UPDATE tasks SET path=?1,author=?2 WHERE work_id=?3 AND state='done' AND replace(path,char(92),'/')=?4 COLLATE NOCASE",
                params![new,author,task.work_id,old])?;
            move_cover(&tx, &old, &new)?;
            moves.rename(&file, &target)?;
        }
        tx.commit()?;
        moves.committed();
    }
    let _ = merge_legacy(root, &mut db, uid);
    let _ = export(root);
    Ok(())
}

pub(super) fn merge_previous(root: &Path, db: &mut Connection) -> Result<()> {
    let ids=db.prepare("SELECT DISTINCT f.uid FROM author_folders f JOIN tasks t ON t.author=f.nickname
        LEFT JOIN legacy_task_folders l ON t.id=l.task_id WHERE t.work_id='' AND t.state='done' AND t.url='' AND l.uid IS NULL")?
        .query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for uid in ids {
        let _ = merge_legacy(root, db, &uid);
    }
    Ok(())
}

// Plain nickname folders predate public work IDs. File a directory only when all
// entries are unambiguous local tasks for the same unique nickname and UID.
pub(super) fn merge_legacy(root: &Path, db: &mut Connection, uid: &str) -> Result<()> {
    let _owner = reserve(root, uid, true)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let Some((name, folder)) = folder_row(&tx, uid)? else {
        return Ok(());
    };
    if name == "未知作者" || name != nickname(&name) || !present(&root.join(&name))? {
        return Ok(());
    }
    let source = root.join(&name);
    let destination = registered(root, uid, &folder)?;
    plain_dir(&source)?;
    plain_dir(&destination)?;
    let conflict:bool=tx.query_row("SELECT EXISTS(
        SELECT 1 FROM author_folders WHERE folder=?1 COLLATE NOCASE OR (nickname=?1 COLLATE NOCASE AND uid<>?2)
        UNION ALL SELECT 1 FROM works w JOIN work_authors a ON w.id=a.work_id WHERE w.author=?1 COLLATE NOCASE AND a.uid<>?2
        UNION ALL SELECT 1 FROM works WHERE substr(replace(path,char(92),'/'),1,length(?1)+1)=?1||'/' COLLATE NOCASE)",
        params![name,uid],|r|r.get(0))?;
    if conflict {
        return Ok(());
    }
    let known:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM works w JOIN work_authors a ON w.id=a.work_id
        WHERE a.uid=?1 AND w.author=?2 AND substr(replace(w.path,char(92),'/'),1,length(?3)+1)=?3||'/')",
        params![uid,name,folder],|r|r.get(0))?;
    if !known {
        return Ok(());
    }
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(&source)? {
        let path = entry?.path();
        let old = relative(root, &path)?.replace('\\', "/");
        let matches=tx.prepare("SELECT t.id,t.work_id,t.author,t.url,t.sizes,l.uid FROM tasks t
            LEFT JOIN legacy_task_folders l ON t.id=l.task_id WHERE t.state='done' AND replace(t.path,char(92),'/')=?1 COLLATE NOCASE")?
            .query_map([&old], |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
                r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let [(task_id, id, author, url, raw, None)] = matches.as_slice() else {
            return Ok(());
        };
        if !id.is_empty() || !url.is_empty() || *author != name {
            return Ok(());
        }
        verify(&path, &serde_json::from_str(raw)?)?;
        entries.insert(*task_id, (path, old));
    }
    if entries.is_empty() {
        return Ok(());
    }
    let mut moves = Moves::default();
    for (task_id, (path, old)) in entries {
        let target = free_name(root, &tx, &destination, &path)?;
        let new = relative(root, &target)?;
        tx.execute(
            "UPDATE tasks SET path=?1 WHERE id=?2",
            params![new, task_id],
        )?;
        tx.execute(
            "INSERT INTO legacy_task_folders(task_id,uid) VALUES(?1,?2)",
            params![task_id, uid],
        )?;
        move_cover(&tx, &old, &new)?;
        moves.rename(&path, &target)?;
    }
    tx.commit()?;
    moves.committed();
    let _ = fs::remove_dir(source); // non-recursive, empty directory only
    Ok(())
}
