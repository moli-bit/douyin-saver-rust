//! Extract metadata exclusively from a detail response or SSR entry for the requested ID.
use super::{
    first, links, number, text,
    variants::{self, urls, Source, Stream},
    Info, Social,
};
use anyhow::{bail, ensure, Result};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub(super) struct Slide {
    pub urls: Vec<String>,
    pub motion: bool,
}

#[derive(Debug)]
pub(super) struct Music {
    pub urls: Vec<String>,
    pub clip_ms: Option<(u64, u64)>,
}

// Take only the soundtrack attached to the work itself. A slide's video
// audio or another playing element on the page need not be the album music.
fn soundtrack(record: &Value) -> Option<Music> {
    let music = &record["music"];
    if [
        "canNotPlay",
        "can_not_play",
        "isRestricted",
        "is_restricted",
    ]
    .iter()
    .any(|k| music[*k] == true || number(&music[*k]) == Some(1))
    {
        return None;
    }
    let urls: Vec<_> = urls(first(music, &["playUrl", "play_url"]))
        .into_iter()
        .filter(|url| links::music_url(url))
        .take(3)
        .collect();
    let edit = first(record, &["imageAlbumMusicInfo", "image_album_music_info"]);
    let start = number(first(edit, &["beginTime", "begin_time"])).unwrap_or(0);
    let clip_ms = number(first(edit, &["endTime", "end_time"]))
        .filter(|&end| end > start)
        .map(|end| (start, end));
    (!urls.is_empty()).then_some(Music { urls, clip_ms })
}

fn id_string(v: &Value) -> String {
    v.as_str()
        .map(|s| s.trim().to_owned())
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .unwrap_or_default()
}
pub(super) fn matches_work(item: &Value, id: &str) -> bool {
    let mut found = false;
    for key in ["aweme_id", "awemeId"] {
        let candidate = id_string(&item[key]);
        if !candidate.is_empty() {
            if candidate != id {
                return false;
            }
            found = true;
        }
    }
    found
}

// A preview and the full post can occur in different fragments of the same page.
// Keep matching records together, as we do for separate detail responses.
fn collect_embedded(v: &Value, id: &str, details: &mut Details) {
    match v {
        Value::Object(m) => {
            if matches_work(v, id)
                && (v["video"].is_object()
                    || v["images"].is_array()
                    || v["statistics"].is_object()
                    || v["stats"].is_object())
            {
                details.add(v.clone(), id);
            }
            for item in m.values() {
                collect_embedded(item, id, details);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_embedded(item, id, details);
            }
        }
        _ => (),
    }
}

fn decode_json(raw: &str) -> Option<Value> {
    serde_json::Deserializer::from_str(raw)
        .into_iter()
        .next()?
        .ok()
}

/// Serialized fragments may be split in the middle of a field. Only parse JSON, never run the page strings.
pub(super) fn embedded(scripts: &Value, id: &str, details: &mut Details) {
    static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[0-9a-f]+:|"(?:aweme|detail)"\s*:\s*)(?:\[|\{)"#).unwrap()
    });
    let mut fragments = String::new();
    for raw in scripts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
    {
        if let Some(data) = raw.strip_prefix("self.__pace_f.push(") {
            if let Some(row) = decode_json(data) {
                if let Some(s) = row[1].as_str() {
                    fragments.push_str(s)
                }
            }
        } else if raw.starts_with("%7B") || raw.starts_with("%7b") {
            fragments.push_str(&percent_decode_str(raw).decode_utf8_lossy());
            fragments.push('\n');
        } else if raw.starts_with(['[', '{']) {
            fragments.push_str(raw);
            fragments.push('\n');
        }
    }
    for line in fragments.lines().filter(|line| line.contains(id)) {
        for m in BOUNDARY.find_iter(line).take(40) {
            if let Some(obj) = decode_json(&line[m.end() - 1..]) {
                collect_embedded(&obj, id, details);
            }
        }
    }
}

fn author_uid(records: &[Value]) -> String {
    let mut ids = HashSet::new();
    for record in records {
        for (source, keys) in std::iter::once((
            record,
            &[
                "author_user_id",
                "authorUserId",
                "author_uid",
                "authorUid",
                "author_id",
                "authorId",
            ][..],
        ))
        .chain(
            profiles(record).map(|p| (p, &["uid", "uid_str", "uidStr", "user_id", "userId"][..])),
        ) {
            for key in keys {
                let raw = id_string(&source[*key]);
                if !raw.is_empty()
                    && !raw.starts_with('0')
                    && raw.len() <= 25
                    && raw.bytes().all(|b| b.is_ascii_digit())
                {
                    ids.insert(raw);
                }
            }
        }
    }
    if ids.len() == 1 {
        ids.into_iter().next().unwrap()
    } else {
        String::new()
    }
}

fn profiles(record: &Value) -> impl Iterator<Item = &Value> {
    ["author", "author_info", "authorInfo"]
        .into_iter()
        .filter_map(move |k| record.get(k).filter(|v| v.is_object()))
}
fn image(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .flat_map(|k| urls(&obj[*k]))
        .find(|url| links::image_url(url))
}
pub(super) fn avatar_url(author: &Value) -> Option<String> {
    image(
        author,
        &[
            "avatar_thumb",
            "avatarThumb",
            "avatar_medium",
            "avatarMedium",
            "avatar_larger",
            "avatarLarger",
            "avatar_url",
            "avatarUrl",
            "avatar",
        ],
    )
}
fn social(records: &[Value], id: &str) -> Social {
    let mut s = Social::default();
    for item in records {
        if !matches_work(item, id) {
            continue;
        }
        for author in profiles(item) {
            if let Some(url) = avatar_url(author) {
                s.avatar_url = url;
                break;
            }
        }
        let stats = first(item, &["statistics", "stats"]);
        if (stats.get("aweme_id").is_some() || stats.get("awemeId").is_some())
            && !matches_work(stats, id)
        {
            continue;
        }
        for (slot, keys) in [
            (
                &mut s.likes,
                &["digg_count", "diggCount", "like_count", "likeCount"][..],
            ),
            (&mut s.comments, &["comment_count", "commentCount"][..]),
            (
                &mut s.favorites,
                &[
                    "collect_count",
                    "collectCount",
                    "favorite_count",
                    "favoriteCount",
                ][..],
            ),
            (&mut s.shares, &["share_count", "shareCount"][..]),
        ] {
            if let Some(n) = keys
                .iter()
                .find_map(|k| number(&stats[*k]).filter(|n| *n <= i64::MAX as u64))
            {
                *slot = Some(n);
                s.updated_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
            }
        }
    }
    s
}

fn slide(item: &Value, index: usize) -> Result<Slide> {
    let video = &item["video"];
    let mut media: Vec<_> = variants::ranked(&[video])
        .into_iter()
        .filter(|s| s.audio.is_empty())
        .flat_map(|s| s.urls)
        .collect();
    for key in [
        "playAddr",
        "playAddrH264",
        "playAddrH265",
        "play_addr",
        "play_addr_h264",
        "play_addr_265",
    ] {
        for raw in urls(&video[key]) {
            if variants::source(&raw) == Some(Source::Mp4) && !media.contains(&raw) {
                media.push(raw)
            }
        }
    }
    if !media.is_empty() {
        return Ok(Slide {
            urls: media,
            motion: true,
        });
    }
    ensure!(
        number(first(item, &["livePhotoType", "live_photo_type"])) != Some(1)
            && number(&video["duration"]).unwrap_or(0) == 0,
        "未获取到第 {index} 张实况照片的视频，请重试"
    );
    for key in ["urlList", "url_list", "display_image", "displayImage"] {
        for raw in urls(&item[key]) {
            if links::image_url(&raw) && !media.contains(&raw) {
                media.push(raw)
            }
        }
    }
    ensure!(!media.is_empty(), "未获取到第 {index} 项的图片地址");
    Ok(Slide {
        urls: media,
        motion: false,
    })
}

pub(super) fn current_page(raw: &str, id: &str) -> bool {
    links::trusted_url(raw, &["douyin.com"]).is_some_and(|url| {
        let path = url.path().trim_end_matches('/');
        (path == format!("/video/{id}") || path == format!("/note/{id}"))
            && url.query_pairs().all(|(k, v)| k != "modal_id" || v == id)
    })
}

pub(super) struct Details {
    pub records: Vec<Value>,
    pub page: Value,
    pub tracks: HashMap<Source, String>,
}

impl Details {
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            page: Value::Null,
            tracks: HashMap::new(),
        }
    }
    pub fn add(&mut self, item: Value, id: &str) -> bool {
        if self.records.len() < 12 && matches_work(&item, id) && !self.records.contains(&item) {
            self.records.push(item);
            return true;
        }
        false
    }
    pub fn info(
        &self,
        id: &str,
        kind: &str,
        stats_only: bool,
        allow_fallback: bool,
    ) -> Result<Option<Info>> {
        static PUBLISHED: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?s)^(.+?) - (.+?)于[0-9]{8}发布在抖音").unwrap());
        let records = &self.records;
        let page = &self.page;
        let summary = text(page, &["message"]);
        if ["作品已删除", "视频不见了", "作品不存在", "私密作品"]
            .iter()
            .any(|m| summary.contains(m))
        {
            bail!("作品已失效或不可公开访问")
        }
        if [
            "完成验证后继续",
            "请完成下列验证",
            "请完成安全验证",
            "登录后才可观看",
        ]
        .iter()
        .any(|m| summary.contains(m))
        {
            bail!("抖音要求验证或登录，当前无法读取该作品")
        }
        let social = social(records, id);
        let mut info = Info {
            id: id.into(),
            title: String::new(),
            author: String::new(),
            description: String::new(),
            author_uid: author_uid(records),
            social,
            cover_url: String::new(),
            streams: Vec::new(),
            slides: Vec::new(),
            music: None,
            referer: format!("https://www.douyin.com/{kind}/{id}"),
            user_agent: text(page, &["ua"]).into(),
        };
        if stats_only {
            return Ok((info.social.updated_at > 0
                || allow_fallback && !info.social.avatar_url.is_empty())
            .then_some(info));
        }
        let published = PUBLISHED.captures(text(page, &["desc"]));
        let name = records
            .iter()
            .flat_map(profiles)
            .map(|p| text(p, &["nickname", "nickName", "nick_name"]))
            .find(|n| !n.is_empty())
            .or_else(|| {
                published
                    .as_ref()
                    .and_then(|p| p.get(2))
                    .map(|m| m.as_str())
            })
            .unwrap_or_else(|| text(page, &["author"]))
            .trim();
        if name.is_empty() {
            return Ok(None);
        }
        info.author = name.to_owned();
        info.description = records
            .iter()
            .map(|v| text(v, &["desc"]))
            .find(|s| !s.is_empty())
            .or_else(|| {
                published
                    .as_ref()
                    .and_then(|p| p.get(1))
                    .map(|m| m.as_str())
            })
            .or_else(|| {
                records
                    .iter()
                    .map(|v| text(v, &["item_title", "itemTitle"]))
                    .find(|s| !s.is_empty())
            })
            .unwrap_or_else(|| text(page, &["desc", "title"]))
            .to_owned();
        // Choose one ordered list, never concatenate duplicate responses or use
        // the work-level preview video as a substitute for any individual page.
        let album = records
            .iter()
            .rev()
            .filter_map(|v| {
                let pages = v["images"].as_array().filter(|a| !a.is_empty())?;
                let slides = pages
                    .iter()
                    .enumerate()
                    .map(|(i, page)| slide(page, i + 1))
                    .collect::<Result<Vec<_>>>();
                let motion = slides
                    .as_ref()
                    .ok()
                    .map(|s| s.iter().filter(|p| p.motion).count());
                Some(((pages.len(), motion), v, slides))
            })
            .max_by_key(|(rank, _, _)| *rank);
        if let Some((_, album, slides)) = album {
            info.music = soundtrack(album).or_else(|| records.iter().find_map(soundtrack));
            info.title = links::title(text(album, &["itemTitle", "item_title"]));
            info.slides = slides?;
            info.referer = format!("https://www.douyin.com/note/{id}");
        } else {
            if kind == "note" || text(page, &["href"]).contains("/note/") {
                return Ok(None);
            }
            let videos: Vec<_> = records
                .iter()
                .filter_map(|r| r.get("video").filter(|v| v.is_object()))
                .collect();
            info.streams = variants::ranked(&videos);
            if info.streams.is_empty()
                && allow_fallback
                && page["ready"] == true
                && current_page(text(page, &["href"]), id)
            {
                // Media requests are used only on the verified work's own page, after JSON alternatives.
                if let Some(url) = self.tracks.get(&Source::Mp4) {
                    info.streams.push(Stream::direct(url.clone(), None))
                } else if let (Some(video), Some(audio)) = (
                    self.tracks.get(&Source::Video),
                    self.tracks.get(&Source::Audio),
                ) {
                    info.streams
                        .push(Stream::direct(video.clone(), Some(audio.clone())))
                }
            }
            if info.streams.is_empty() {
                return Ok(None);
            }
            info.cover_url = videos
                .iter()
                .find_map(|v| image(v, &["cover", "origin_cover", "originCover"]))
                .unwrap_or_default();
            if info.cover_url.is_empty()
                && links::image_url(text(page, &["image"]))
                && current_page(text(page, &["href"]), id)
                && ["canonical", "ogUrl"].iter().all(|k| {
                    let url = text(page, &[k]);
                    url.is_empty() || current_page(url, id)
                })
            {
                info.cover_url = text(page, &["image"]).to_string()
            }
        }
        if info.title.is_empty() {
            info.title = links::title(&info.description)
        }
        if info.title.is_empty() {
            info.title = format!("抖音作品 {id}")
        }
        Ok(Some(info))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const ID: &str = "7000000000000000001";
    #[test]
    fn album_music_only_uses_the_current_works_playable_soundtrack() {
        let audio = "https://sf6-cdn-tos.douyinstatic.com/track";
        let mut data = Details::new();
        data.add(json!({
            "awemeId":ID, "author":{"nickname":"作者"},
            "images":[{"video":{"playAddr":"https://v.douyinvod.com/01.mp4"}}],
            "music":{"playUrl":[{"src":audio},{"src":audio},{"src":"https://invalid.example/a.mp3"}]},
            "imageAlbumMusicInfo":{"beginTime":1500,"endTime":14027}
        }), ID);
        let info = data.info(ID, "note", false, true).unwrap().unwrap();
        assert!(info.has_bgm());
        let music = info.music.unwrap();
        assert_eq!(music.urls, [audio]);
        assert_eq!(music.clip_ms, Some((1500, 14027)));
        assert!(soundtrack(&json!({"music":{"play_url":{"url_list":[audio]}}})).is_some());
        data.records[0]["music"]["canNotPlay"] = json!(true);
        assert!(!data.add(json!({"awemeId":"999999","music":{"playUrl":audio}}), ID));
        let unavailable = data.info(ID, "note", false, true).unwrap().unwrap();
        assert!(!unavailable.has_bgm());
        assert_eq!(unavailable.slides.len(), 1);
        assert!(unavailable.slides[0].motion);
    }
    #[test]
    fn only_the_requested_work_and_its_own_counts() {
        let mut data = Details::new();
        assert!(!data.add(json!({"aweme_id":"12345","author":{"uid":"99"}}), ID));
        assert!(!data.add(json!({"aweme_id":ID,"awemeId":"12345"}), ID));
        assert!(data.add(json!({"aweme_id":ID,"author":{"uid":12345,"nickname":"名字","unique_id":"808080","avatar_thumb":{"url_list":["https://p3.douyinpic.com/face.jpg"]}},
                "desc":"夜色\n#好看","video":{"play_addr":{"url_list":["https://v.douyinvod.com/clip"]}},
                "statistics":{"digg_count":0,"shareCount":"10","collectCount":true,"commentCount":-1}}),ID));
        let out = data.info(ID, "video", false, false).unwrap().unwrap();
        assert_eq!(out.author_uid, "12345");
        assert_eq!(out.author, "名字");
        assert_eq!(out.description, "夜色\n#好看");
        assert_eq!(out.title, "夜色");
        assert_eq!(out.social.likes, Some(0));
        assert_eq!(out.social.shares, Some(10));
        assert_eq!(out.social.favorites, None);
        assert_eq!(out.social.comments, None);
        assert_eq!(out.social.avatar_url, "https://p3.douyinpic.com/face.jpg");
        data.add(json!({"aweme_id":ID,"authorUserId":"56789","statistics":{"aweme_id":"12345","digg_count":999}}),ID);
        let out = data.info(ID, "video", true, false).unwrap().unwrap();
        assert_eq!(out.author_uid, "");
        assert_eq!(out.social.likes, Some(0));
    }
    #[test]
    fn one_live_page_honors_its_own_mp4_even_on_a_video_link() {
        let mut data = Details::new();
        data.add(
            json!({
                "aweme_id": ID, "author": {"nickname":"名字"},
                "video": {"play_addr":"https://v.douyinvod.com/preview.mp4"},
                "images": [{
                    "live_photo_type": 1,
                    "url_list": ["https://p3.douyinpic.com/still.jpg"],
                    "video": {"play_addr":{"url_list":["https://v.douyinvod.com/01.mp4"]}}
                }]
            }),
            ID,
        );
        let out = data.info(ID, "video", false, true).unwrap().unwrap();
        assert!(out.streams.is_empty());
        assert_eq!(out.slides.len(), 1);
        assert!(out.slides[0].motion);
        assert_eq!(out.slides[0].urls, ["https://v.douyinvod.com/01.mp4"]);
        assert_eq!(out.referer, format!("https://www.douyin.com/note/{ID}"));
    }

    #[test]
    fn complete_motion_pages_win_over_preview_and_stills_without_duplication() {
        let mut data = Details::new();
        let still = json!({"urlList":["https://p3.douyinpic.com/still.jpg"], "video":{}});
        let preview = json!({
            "awemeId":ID, "author":{"nickname":"名字"},
            "video":{"playAddr":"https://v.douyinvod.com/preview.mp4"}
        });
        let motion = json!({"awemeId":ID, "images":[
            {"video":{"playAddr":"https://v.douyinvod.com/02.mp4"}},
            {"video":{"playAddr":"https://v.douyinvod.com/01.mp4"}}
        ]});
        let scripts = json!([
            preview.to_string(),
            json!([
                {"awemeId":ID, "images":[still]},
                {"awemeId":"999999", "images":[still,still,still]},
                {"awemeId":ID, "images":[still,still]},
                motion
            ])
            .to_string()
        ]);
        embedded(&scripts, ID, &mut data);
        assert!(!data.add(motion, ID));
        let out = data.info(ID, "video", false, true).unwrap().unwrap();
        assert!(out.streams.is_empty());
        assert_eq!(out.slides.len(), 2);
        assert!(out.slides.iter().all(|p| p.motion));
        assert_eq!(out.slides[0].urls, ["https://v.douyinvod.com/02.mp4"]);
        assert_eq!(out.slides[1].urls, ["https://v.douyinvod.com/01.mp4"]);
    }

    #[test]
    fn split_scripts_and_motion_album() {
        let detail = json!({"awemeId":ID,"authorInfo":{"userId":"12345","nickName":"名字"},"images":[
         {"urlList":["https://p3.douyinpic.com/original"]},
         {"livePhotoType":1,"video":{"playAddr":[{"src":"https://v.douyinvod.com/live"}]}}]});
        let raw = format!("1f:{}\n", json!({"works":[{"awemeId":"98765"},detail]}));
        let scripts = json!([
            format!("self.__pace_f.push({});", json!([1, &raw[..24]])),
            format!("self.__pace_f.push({});", json!([1, &raw[24..]]))
        ]);
        let mut data = Details::new();
        embedded(&scripts, ID, &mut data);
        let out = data.info(ID, "note", false, false).unwrap().unwrap();
        assert_eq!(out.slides.len(), 2);
        assert!(!out.slides[0].motion);
        assert!(out.slides[1].motion);
        assert!(slide(
            &json!({"livePhotoType":1,"urlList":["https://p3.douyinpic.com/1"]}),
            1
        )
        .is_err());
    }
}
