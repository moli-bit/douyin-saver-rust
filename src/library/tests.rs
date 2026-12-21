use super::*;

// Synthetic MP4 with a trailing moov. The 4K track is rotated a quarter turn.
fn video() -> Vec<u8> {
    fn atom(name: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (payload.len() as u32 + 8).to_be_bytes();
        [size.as_slice(), name, payload].concat()
    }
    let mut tk = [0u8; 84];
    tk[44..48].copy_from_slice(&65536u32.to_be_bytes());
    tk[52..56].copy_from_slice(&(-65536i32).to_be_bytes());
    tk[76..78].copy_from_slice(&3840u16.to_be_bytes());
    tk[80..82].copy_from_slice(&2160u16.to_be_bytes());
    let handler = atom(b"hdlr", b"\0\0\0\0\0\0\0\0vide");
    let track = atom(
        b"trak",
        &[atom(b"tkhd", &tk), atom(b"mdia", &handler)].concat(),
    );
    [atom(b"mdat", b"data"), atom(b"moov", &track)].concat()
}

const URL: &str = "https://v.douyin.com/G7SxT-3/";
const UID: &str = "994411";
const ID: &str = "7022222222222222222";
fn done(root: &Path, uid: &str) -> Result<Task> {
    let file = author_dir(root, uid, "小林")?.join("山风.mp4");
    fs::write(&file, video())?;
    let task = Task {
        work_id: ID.into(),
        author: "小林".into(),
        author_uid: uid.into(),
        url: URL.into(),
        description: "天空\n#山谷".into(),
        title: "山风".into(),
        state: "done".into(),
        resolution: "720×1080".into(),
        path: Some(file),
        finished_at: "2026-12-20 13:15:20".into(),
        ..Default::default()
    };
    load(root, remember(root, &task)?)
}

#[test]
fn shares_aliases_retry_and_history() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let mut error = Task {
        url: URL.into(),
        state: "error".into(),
        finished_at: "2026-12-19 13:00:00".into(),
        ..Default::default()
    };
    remember(root, &error)?;
    error.work_id = ID.into();
    remember(root, &error)?;
    error.work_id = "99999".into();
    let other = remember(root, &error)?;
    assert!(!known_url(root, URL)?);
    let task = done(root, UID)?;
    assert_eq!(task.resolution, "2160×3840");
    assert_eq!(task.bytes, video().len() as u64);
    assert!(known_url(root, URL)?);
    assert!(known_url(root, &task.url)?);
    let alias = "https://v.douyin.com/xyzQ7/";
    assert!(!known_url(root, alias)?);
    assert_eq!(existing(root, ID, alias)?.unwrap().id, task.id);
    assert!(known_url(root, alias)?);
    assert_eq!(days(root)?, ["2026-12-20", "2026-12-19"]);
    assert_eq!(list(root, "", "", 1, 1)?.0[0].id, other);
    assert_eq!(list(root, "", "", 1, 1)?.1, 2);
    for word in ["2160x3840", "小林", "#山谷", UID, ID] {
        assert_eq!(list(root, "2026-12-20", word, 200, 0)?.1, 1);
    }
    assert_eq!(list(root, "", "%", 200, 0)?.1, 0);
    assert!(fs::read_to_string(root.join(LOG))?.contains("2160×3840"));
    let json: Value = serde_json::from_slice(&fs::read(root.join(RECORDS))?)?;
    assert_eq!(json[0]["作者UID"], UID);
    assert_eq!(json[0]["作品ID"], ID);
    assert_eq!(json[0]["作品描述"], task.description);
    assert_eq!(json[0]["URL"], public_url(ID, false));
    delete(root, &load(root, other)?)?;
    assert_eq!(list(root, "", "", 200, 0)?.1, 1);
    assert!(task.path.unwrap().is_file());
    Ok(())
}

#[test]
fn retry_candidates_skip_saved_cancelled_and_duplicate_links() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    done(root, UID)?;
    let db = connect(root)?;
    db.execute_batch(
        "INSERT INTO tasks(work_id,title,author,description,url,state,message,finished_at,path)
        VALUES
        ('','','','','https://v.douyin.com/G7SxT-3/?src=share','error','','2026-12-21',''),
        ('7022222222222222222','','','','https://v.douyin.com/other/','error','','2026-12-21',''),
        ('55555','','','','https://v.douyin.com/old/','error','','2026-12-21',''),
        ('55555','','','','https://v.douyin.com/new/','error','','2026-12-21',''),
        ('','','','','https://v.douyin.com/new','cancel','','2026-12-21',''),
        ('66666','','','','https://v.douyin.com/hidden/','error','','2026-12-21',''),
        ('66666','','','','','done','','2026-12-21',''),
        ('','','','','https://v.douyin.com/again/','cancel','','2026-12-21',''),
        ('','','','','分享 https://v.douyin.com/again/?src=copy','error','','2026-12-21',''),
        ('','','','','https://v.douyin.com/again','error','','2026-12-21',''),
        ('77777','','','','https://v.douyin.com/alias/','error','','2026-12-21',''),
        ('','','','','https://www.douyin.com/note/77777?foo=1','error','','2026-12-21',''),
        ('','','','','https://other.example/test/','error','','2026-12-21',''),
        ('','','','','','error','','2026-12-21',''),
        ('','','','','https://www.douyin.com/video/12','error','','2026-12-21','')",
    )?;
    let expected = vec![
        (
            "77777".to_owned(),
            "https://www.douyin.com/note/77777".to_owned(),
        ),
        (String::new(), "https://v.douyin.com/again/".to_owned()),
    ];
    assert_eq!(retry_candidates(root)?, expected);
    assert_eq!(retry_candidates(root)?, expected);
    assert_eq!(list(root, "", "", 1, 0)?.1, 16);
    Ok(())
}

#[test]
fn retry_candidates_include_failures_beyond_recent_history() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    connect(root)?.execute_batch(
        "WITH RECURSIVE items(n) AS (VALUES(10000) UNION ALL SELECT n+1 FROM items WHERE n<10200)
         INSERT INTO tasks(work_id,title,author,description,url,state,message,finished_at,path)
         SELECT n,'','','','https://www.douyin.com/video/'||n,'error','','2026-12-21','' FROM items",
    )?;
    let candidates = retry_candidates(root)?;
    assert_eq!(candidates.len(), 201);
    assert_eq!(candidates[0].0, "10200");
    assert_eq!(candidates[200].0, "10000");
    Ok(())
}

#[test]
fn public_stats_do_not_overwrite_local_marks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let task = done(root, UID)?;
    let id = task.id;
    mark(root, id, "liked", true)?;
    mark(root, id, "favorited", true)?;
    assert!(mark(root, id, "likes", true).is_err());
    let stats = Social {
        likes: Some(21),
        comments: Some(0),
        favorites: Some(3),
        updated_at: 99,
        avatar_url: "https://p.example/avatar".into(),
        avatar: vec![1, 2],
        ..Default::default()
    };
    save_social(root, id, &stats)?;
    save_social(
        root,
        id,
        &Social {
            likes: Some(10),
            updated_at: 90,
            ..Default::default()
        },
    )?;
    init(root)?;
    let s = load(root, id)?.social;
    assert_eq!(s.likes, Some(21));
    assert_eq!(s.comments, Some(0));
    assert_eq!(s.avatar, [1, 2]);
    assert!(s.liked && s.favorited);
    mark(root, id, "liked", false)?;
    assert!(!load(root, id)?.social.liked);
    Ok(())
}

#[test]
fn recovered_video_keeps_public_data_and_fills_only_missing_values() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let mut task = done(root, UID)?;
    save_social(
        root,
        task.id,
        &Social {
            likes: Some(0),
            comments: Some(7),
            avatar_url: "https://example.test/original".into(),
            avatar: vec![1],
            updated_at: 1,
            ..Default::default()
        },
    )?;
    task.social = Social {
        likes: Some(50),
        comments: Some(10),
        shares: Some(6),
        avatar_url: "https://example.test/changed".into(),
        updated_at: 2,
        ..Default::default()
    };
    let social = load(root, remember(root, &task)?)?.social;
    assert_eq!(
        (social.likes, social.comments, social.shares),
        (Some(0), Some(7), Some(6))
    );
    assert_eq!(social.avatar_url, "https://example.test/original");
    assert_eq!(social.avatar, [1]);
    Ok(())
}

#[test]
fn comments_persist_through_restarts_and_refresh_replaces_the_whole_batch() -> Result<()> {
    use crate::model::Comment;

    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    done(root, UID)?;
    assert!(comments::load(root, ID)?.is_none());
    let avatar = "https://p.example/avatar";
    let rows = vec![Comment {
        author: "读者".into(),
        text: "很好看".into(),
        likes: Some(0),
        location: "福建".into(),
        created_at: 1_800_000_000,
        replies: vec![Comment {
            text: "谢谢".into(),
            avatar_url: avatar.into(),
            ..Default::default()
        }],
        ..Default::default()
    }];
    let batch = comments::replace(root, ID, &rows)?;
    comments::save_avatar(root, batch, avatar, b"face")?;
    assert_eq!(comments::insert_if_missing(root, ID, &[])?, None);
    init(root)?;
    assert_eq!(comments::load(root, ID)?, Some((batch, rows)));
    assert_eq!(comments::avatars(root, batch)?[avatar].as_slice(), b"face");
    assert!(comments::load(root, "99999")?.is_none());

    let empty = comments::replace(root, ID, &[])?;
    assert_ne!(batch, empty);
    assert!(comments::avatars(root, batch)?.is_empty());
    assert!(comments::save_avatar(root, batch, avatar, b"late").is_err());
    init(root)?;
    assert_eq!(comments::load(root, ID)?, Some((empty, vec![])));
    assert!(comments::avatars(root, empty)?.is_empty());
    Ok(())
}

#[test]
fn uid_migration_rebind_and_collision() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let older = done(root, "")?;
    let target = author_dir(root, UID, "小林")?;
    let unrelated = target.join("山风.mp4");
    fs::write(&unrelated, b"other")?;
    refresh_author(root, &older, UID, "小林")?;
    let task = load(root, older.id)?;
    assert_eq!(task.author_uid, UID);
    assert_eq!(task.path.as_ref().unwrap(), &target.join("山风 (2).mp4"));
    assert_eq!(fs::read(&unrelated)?, b"other");
    // A folder with unknown files cannot be renamed automatically.
    assert!(author_dir(root, UID, "改名").is_err());
    no_replace(&unrelated, &root.join("unrelated"))?;
    let moved = root.join(format!("另一个名字 [{UID}]"));
    no_replace(&target, &moved)?;
    init(root)?;
    assert_eq!(
        load(root, task.id)?.path.unwrap(),
        moved.join("山风 (2).mp4")
    );
    let latest = author_dir(root, UID, "改名")?;
    let post = load(root, task.id)?;
    assert_eq!(post.author, "改名");
    assert_eq!(post.path.unwrap(), latest.join("山风 (2).mp4"));
    assert!(existing(root, ID, URL)?.is_some());
    Ok(())
}

#[test]
fn startup_fills_missing_resolution_without_duplicating_tasks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let saved = done(root, UID)?;
    connect(root)?.execute("DELETE FROM task_resolution WHERE task_id=?1", [saved.id])?;
    init(root)?;
    init(root)?;
    let (rows, total) = list(root, "", "", 200, 0)?;
    assert_eq!(total, 1);
    assert_eq!(rows[0].id, saved.id);
    assert_eq!(rows[0].resolution, "2160×3840");
    Ok(())
}

#[test]
fn legacy_local_task_follows_unique_owner() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let dir = root.join("小林");
    fs::create_dir(&dir)?;
    fs::write(dir.join("山风.mp4"), b"old")?;
    let db = connect(root)?;
    db.execute_batch("INSERT INTO tasks(work_id,title,author,description,url,state,message,finished_at,path,sizes)
     VALUES('','山风','小林','','','done','','2024-01-01 00:00:00','小林/山风.mp4','3')")?;
    drop(db);
    mark(root, 1, "liked", true)?;
    let modern = done(root, UID)?;
    let earlier = load(root, 1)?;
    assert_eq!(earlier.author_uid, UID);
    assert!(earlier.social.liked && !modern.social.liked);
    assert_eq!(fs::read(earlier.path.unwrap())?, b"old");
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn deletion_stops_on_changes_and_rolls_back_on_shell_cancel() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let task = done(root, UID)?;
    let path = task.path.as_deref().unwrap();
    fs::write(path, b"changed")?;
    assert!(existing(root, ID, URL)?.is_none());
    assert!(removal::delete_with(root, &task, |_, _| panic!(
        "must not recycle a changed file"
    ))
    .is_err());
    fs::write(path, video())?;
    assert!(removal::delete_with(root, &task, |_, _| anyhow::bail!("cancelled")).is_err());
    assert!(path.is_file() && load(root, task.id).is_ok());
    let simulated_bin = root.join("simulated_bin");
    removal::delete_with(root, &task, |p, s| {
        assert_eq!(snapshot(p)?, *s);
        no_replace(p, &simulated_bin)
    })?;
    assert!(simulated_bin.is_file());
    assert!(load(root, task.id).is_err() && !known_url(root, URL)?);
    Ok(())
}

#[test]
fn album_retains_recorded_page_order_and_missing_pages() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let album = author_dir(root, UID, "小林")?.join("山风");
    fs::create_dir(&album)?;
    let names = ["01 山风.jpg", "2 山风.MP4", "10 山风.webp"];
    for name in names {
        fs::write(album.join(name), b"page")?;
    }
    let id = remember(
        root,
        &Task {
            state: "done".into(),
            author: "小林".into(),
            author_uid: UID.into(),
            work_id: ID.into(),
            path: Some(album.clone()),
            ..Default::default()
        },
    )?;
    let task = load(root, id)?;
    assert!(task.album && task.bytes == 12);
    assert_eq!(task.pages.len(), 3);
    for (i, name) in names.iter().enumerate() {
        assert_eq!(task.page_path(i), Some(album.join(name)));
        assert_eq!(task.pages[i].motion(), i == 1);
    }
    assert!(task.page_path(3).is_none());
    fs::remove_file(album.join(names[0]))?;
    fs::write(album.join(names[1]), b"changed")?;
    fs::write(album.join("03 额外.jpg"), b"extra")?;
    let task = list(root, "", "", 20, 0)?.0.pop().unwrap();
    assert_eq!(task.pages.len(), 3);
    assert!(task.page_path(0).is_none());
    assert!(task.page_path(1).is_none());
    assert_eq!(task.page_path(2), Some(album.join(names[2])));
    Ok(())
}

#[test]
fn only_supported_plain_files_are_album_pages() {
    let pages = album_pages(&json!({
        "../other.jpg": 1, r"..\other.mp4": 1, "NUL.jpg": 1, "file:stream.jpg": 1,
        "script.exe": 1, "empty.png": 0, "broken.gif": "x",
        "2.MP4": 7, "1.mp4": 8
    }));
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].name, "1.mp4");
    assert!(pages.iter().all(crate::model::AlbumPage::motion));
    assert!(album_pages(&json!(1234)).is_empty());
}

#[test]
fn album_bgm_is_verified_but_never_counted_as_a_page() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let (task, staged) = album_for_bgm(root)?;
    let another = remember(root, &task)?;
    let album = task.path.as_deref().unwrap();
    mark(root, task.id, "liked", true)?;
    let target = album.join(BGM);
    attach_bgm(root, &task, &staged)?;
    assert!(!staged.exists());
    assert_eq!(fs::read(&target)?, b"sound");
    init(root)?;
    for copy in [load(root, task.id)?, existing(root, ID, URL)?.unwrap()] {
        assert_eq!(copy.pages, task.pages);
        assert_eq!(copy.bgm_bytes, 5);
        assert_eq!(copy.bytes, task.bytes + 5);
        assert_eq!(copy.bgm_path().as_ref(), Some(&target));
        assert!(copy.social.liked && !record_only(root, &copy)?);
    }
    assert_eq!(load(root, another)?.bgm_bytes, 5);
    // New downloads have the soundtrack in place when first registered.
    let saved = load(root, remember(root, &task)?)?;
    assert_eq!(saved.bgm_path().as_ref(), Some(&target));
    assert_eq!(saved.pages, task.pages);
    fs::write(&staged, b"other")?;
    assert!(attach_bgm(root, &task, &staged).is_err());
    assert_eq!(fs::read(&target)?, b"sound");
    assert!(removal::delete_with(root, &task, |_, _| panic!("stale album")).is_err());
    fs::write(&target, b"changed")?;
    assert!(saved.bgm_path().is_none());
    assert!(record_only(root, &saved)?);
    Ok(())
}

fn album_for_bgm(root: &Path) -> Result<(Task, PathBuf)> {
    init(root)?;
    let album = author_dir(root, UID, "小林")?.join("风景");
    fs::create_dir(&album)?;
    fs::write(album.join("1.jpg"), b"photo")?;
    fs::write(album.join("2.mp4"), b"motion")?;
    let id = remember(
        root,
        &Task {
            state: "done".into(),
            author: "小林".into(),
            author_uid: UID.into(),
            work_id: ID.into(),
            path: Some(album),
            ..Default::default()
        },
    )?;
    let stage = root.join(".dy-BGM-test");
    fs::create_dir(&stage)?;
    let staged = stage.join(BGM);
    fs::write(&staged, b"sound")?;
    Ok((load(root, id)?, staged))
}

#[test]
fn bgm_backfill_only_updates_the_selected_copy() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let (task, staged) = album_for_bgm(root)?;
    let mut other = task.clone();
    let path = task.path.as_ref().unwrap().with_file_name("风景 (2)");
    fs::create_dir(&path)?;
    fs::write(path.join("1.png"), b"another")?;
    other.path = Some(path.clone());
    let latest = remember(root, &other)?;

    let lock = reserve(root, ID, false)?;
    assert!(attach_bgm(root, &task, &staged).is_err());
    drop(lock);
    attach_bgm(root, &task, &staged)?;
    assert_eq!(load(root, task.id)?.bgm_bytes, 5);
    let active = existing(root, ID, URL)?.unwrap();
    assert_eq!(active.id, latest);
    assert_eq!(active.bgm_bytes, 0);
    assert!(!path.join(BGM).exists());
    Ok(())
}

#[test]
fn bgm_rejects_changes_and_restores_file_on_commit_failure() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let (task, staged) = album_for_bgm(root)?;
    let path = task.path.as_ref().unwrap();
    let extra = path.join(BGM);
    fs::write(&extra, b"original")?;
    assert!(attach_bgm(root, &task, &staged).is_err());
    assert_eq!(fs::read(&extra)?, b"original");
    fs::remove_file(&extra)?;
    fs::write(path.join("1.jpg"), b"changed")?;
    assert!(attach_bgm(root, &task, &staged).is_err());
    fs::write(path.join("1.jpg"), b"photo")?;
    // Defer the constraint until the file has been published, then fail COMMIT.
    let db = connect(root)?;
    db.execute_batch(
        "CREATE TABLE fail_bgm(work TEXT REFERENCES works(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER reject_bgm AFTER UPDATE OF sizes ON works
         BEGIN INSERT INTO fail_bgm VALUES('missing'); END;",
    )?;
    let error = attach_bgm(root, &task, &staged).unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error:#}");
    assert!(!extra.exists());
    assert_eq!(fs::read(&staged)?, b"sound");
    assert_eq!(load(root, task.id)?.bgm_bytes, 0);
    assert_eq!(existing(root, ID, URL)?.unwrap().bgm_bytes, 0);
    Ok(())
}

#[test]
fn album_delete_requires_exact_membership() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let album = author_dir(root, UID, "小林")?.join("风景");
    fs::create_dir(&album)?;
    fs::write(album.join("1.jpg"), b"one")?;
    fs::write(album.join("2.jpg"), b"two")?;
    let id = remember(
        root,
        &Task {
            state: "done".into(),
            author: "小林".into(),
            author_uid: UID.into(),
            work_id: ID.into(),
            url: URL.into(),
            path: Some(album.clone()),
            ..Default::default()
        },
    )?;
    let task = load(root, id)?;
    assert!(task.album && task.bytes == 6 && task.url.contains("/note/"));
    fs::write(album.join("3.jpg"), b"extra")?;
    assert!(
        removal::delete_with(root, &task, |_, _| panic!("must not recycle extra files")).is_err()
    );
    assert!(load(root, id)?.album);
    for invalid in [
        "../file.mp4",
        "A/../file.mp4",
        "folder/CON.mp4",
        "folder/file.mp4:stream",
    ] {
        assert!(path_from(root, invalid).is_none());
    }
    Ok(())
}

#[test]
fn missing_copy_can_be_forgotten_without_losing_the_previous_one() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let first = done(root, UID)?;
    let batch = comments::replace(root, ID, &[])?;
    let mut second = first.clone();
    second.path = Some(first.path.as_ref().unwrap().with_file_name("山风 (2).mp4"));
    let path = second.path.as_ref().unwrap();
    fs::write(path, video())?;
    let id = remember(root, &second)?;
    mark(root, id, "liked", true)?;
    let latest = load(root, id)?;
    assert!(!record_only(root, &latest)?);
    no_replace(path, &root.join("moved.mp4"))?;
    assert!(record_only(root, &latest)?);
    delete(root, &latest)?;
    init(root)?;
    assert!(load(root, id).is_err());
    let retained = existing(root, ID, URL)?.unwrap();
    assert_eq!(retained.id, first.id);
    assert_eq!(comments::load(root, ID)?, Some((batch, vec![])));
    assert!(retained.social.liked && known_url(root, URL)?);
    assert_eq!(retained.author_uid, UID);
    assert_eq!(fs::read(retained.path.unwrap())?, video());
    assert_eq!(fs::read(root.join("moved.mp4"))?, video());
    Ok(())
}

#[test]
fn last_missing_copy_releases_url_and_record_only_confirmation_cannot_recycle() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let task = done(root, UID)?;
    mark(root, task.id, "liked", true)?;
    let batch = comments::replace(root, ID, &[crate::model::Comment::default()])?;
    comments::save_avatar(root, batch, "https://p.example/avatar", b"face")?;
    let path = task.path.as_ref().unwrap();
    let db = connect(root)?;
    db.execute(
        "INSERT INTO covers VALUES(?1,'old',x'01')",
        [relative(root, path)?],
    )?;
    let moved = root.join("moved.mp4");
    no_replace(path, &moved)?;
    assert!(record_only(root, &task)?);
    no_replace(&moved, path)?;
    assert!(delete_record(root, &task).is_err());
    assert!(path.is_file() && load(root, task.id).is_ok());
    no_replace(path, &moved)?;
    delete_record(root, &task)?;
    init(root)?;
    assert_eq!(list(root, "", "", 200, 0)?.1, 0);
    assert!(!known_url(root, URL)?);
    assert!(comments::replace(root, ID, &[]).is_err());
    for table in [
        "downloaded_urls",
        "works",
        "task_resolution",
        "work_authors",
        "work_social",
        "work_comments",
        "comment_avatars",
        "covers",
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, usize>(0))?,
            0,
            "{table}"
        );
    }
    assert_eq!(fs::read(&moved)?, video());
    Ok(())
}

#[test]
fn missing_without_url_and_cancelled_are_independent_rows() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let db = connect(root)?;
    db.execute_batch("INSERT INTO tasks(work_id,title,author,description,url,state,message,finished_at,path,sizes)
         VALUES('','无链接','旧名字','','','done','','2024-01-01 00:00:00','旧名字/山风.mp4','3'),
               ('','同名','旧名字','','','done','','2024-01-01 00:00:00','旧名字/山风.mp4','3'),
               ('','取消','旧名字','','','cancel','','2024-01-01 00:00:00','',NULL),
               ('','无路径','旧名字','','','done','','2024-01-01 00:00:00','',NULL)")?;
    let other = root.join("其他");
    fs::create_dir(&other)?;
    fs::write(other.join("山风.mp4"), b"abc")?;
    mark(root, 1, "liked", true)?;
    mark(root, 2, "favorited", true)?;
    for id in [1, 3, 4] {
        let task = load(root, id)?;
        assert!(record_only(root, &task)?);
        delete(root, &task)?;
        assert!(load(root, id).is_err());
    }
    assert!(load(root, 2)?.social.favorited);
    assert_eq!(list(root, "", "", 200, 0)?.1, 1);
    assert_eq!(fs::read(other.join("山风.mp4"))?, b"abc");
    Ok(())
}

#[test]
fn an_unrelated_file_at_the_old_location_is_never_recycled() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    let task = done(root, UID)?;
    let path = task.path.as_ref().unwrap();
    fs::write(path, b"different")?;
    assert!(record_only(root, &task)?);
    delete_record(root, &task)?;
    assert_eq!(fs::read(path)?, b"different");
    Ok(())
}

#[test]
fn startup_does_not_create_task_cards_from_orphaned_work_rows() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    init(root)?;
    connect(root)?.execute(
        "INSERT INTO works(id,author,description,url,path,sizes) VALUES(?1,'小林','风景',?2,'小林/风景.mp4','12')",
        params![ID, URL],
    )?;
    init(root)?;
    assert_eq!(list(root, "", "", 200, 0)?.1, 0);
    Ok(())
}
