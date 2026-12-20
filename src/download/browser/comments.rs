//! Observe the first public comment list loaded by the work page itself.
use super::{response_body, Browser, Slot};
use crate::{
    download::{
        check,
        detail::{avatar_url, current_page, matches_work},
        links, number, text,
    },
    model::Comment,
};
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

const MAX_COMMENTS: usize = 20;
const LIMITED: &str = "抖音未公开这部分评论，请在抖音中查看";
const LOGIN: &str = "需登录抖音或完成验证后才能查看更多评论";

#[derive(Debug)]
pub struct CommentPage {
    pub rows: Vec<Comment>,
    /// Public total for the work, independent of the first batch's display limit.
    pub total: Option<u64>,
}

impl CommentPage {
    fn empty() -> Self {
        Self {
            rows: Vec::new(),
            total: Some(0),
        }
    }
}

// A sign-in prompt for *posting* is common on a publicly readable comment list.
// Only interact with an unobstructed, visible comment icon on the target work.
const SNAPSHOT: &str = r#"((target, interact) => {
  const href = location.href;
  if (location.hostname !== 'www.douyin.com' ||
      !['/video/'+target, '/note/'+target].includes(location.pathname.replace(/\/$/, '')) ||
      new URL(href).searchParams.getAll('modal_id').some(id=>id!==target)) return {href};
  const body = document.body?.innerText || '';
  const box = document.querySelector('[data-e2e="comment-list"]');
  const list = box?.innerText || '';
  const challenge = /完成验证后继续|请完成(下列|安全)验证|登录后才可观看/.test(body);
  const gone = /作品已删除|视频不见了|作品不存在|私密作品/.test(body.slice(0,800));
  const empty = /^(暂无评论|还没有评论|暂时没有评论)$/m.test(list);
  const login = /登录后(才能|即可|可)?(查看|浏览)(更多|全部)?评论|登录查看更多评论/.test(list);
  const closed = /评论已关闭|作者已关闭评论|评论暂不可见/.test(list);
  let acted = false;
  if (interact && !challenge && !gone && !closed && !empty && !login) {
    if (box) {
      if (box.getBoundingClientRect().top >= innerHeight) {
        box.scrollIntoView({block:'center'}); acted = true;
      }
    } else {
      const icons = [...document.querySelectorAll('[data-e2e="feed-comment-icon"]')];
      const visible = icons.filter(el => {
        const r = el.getBoundingClientRect();
        return r.width && r.height && el.contains(document.elementFromPoint(r.left+r.width/2, r.top+r.height/2));
      });
      if (visible.length===1) { visible[0].click(); acted = true; }
    }
  }
  return {href, challenge, gone, empty, login, closed, acted};
})"#;

fn list_url(raw: &str, id: &str) -> bool {
    let Some(url) = links::trusted_url(raw, &["douyin.com"]) else {
        return false;
    };
    if url.path().trim_end_matches('/') != "/aweme/v1/web/comment/list" {
        return false;
    }
    let mut target = false;
    for (key, value) in url.query_pairs() {
        if key == "aweme_id" {
            if value != id {
                return false;
            }
            target = true;
        }
    }
    target
}

fn region(item: &Value) -> String {
    // Only display a public region label. Do not use address fields or infer locations.
    let label = text(item, &["ip_label", "ipLabel"]).trim();
    let label = label
        .strip_prefix("IP属地")
        .unwrap_or(label)
        .trim_start_matches(['：', ':', ' ']);
    if label.chars().count() <= 32
        && label
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '·' | ' ' | '-'))
    {
        label.to_owned()
    } else {
        String::new()
    }
}

fn key(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.is_empty() && *s != "0")
        .map(str::to_owned)
        .or_else(|| v.as_u64().filter(|n| *n > 0).map(|n| n.to_string()))
}

fn comment(item: &Value, seen: &mut HashSet<String>) -> Option<Comment> {
    let content = text(item, &["text"]).trim();
    if content.is_empty() || item["is_folded"] == true || number(&item["is_folded"]) == Some(1) {
        return None;
    }
    let user = &item["user"];
    let author = text(user, &["nickname", "nickName"]).trim();
    let timestamp = number(&item["create_time"]).unwrap_or(0);
    let content = content.chars().take(2000).collect::<String>();
    let identity =
        key(&item["cid"]).unwrap_or_else(|| format!("no-id:{timestamp}:{author}:{content}"));
    if !seen.insert(identity) {
        return None;
    }
    Some(Comment {
        author: if author.is_empty() {
            "抖音用户".into()
        } else {
            author.chars().take(100).collect()
        },
        avatar_url: avatar_url(user).unwrap_or_default(),
        location: region(item),
        text: content,
        likes: number(&item["digg_count"]),
        created_at: i64::try_from(if timestamp > 1_000_000_000_000 {
            timestamp / 1000
        } else {
            timestamp
        })
        .unwrap_or(0),
        ..Default::default()
    })
}

fn parse_list(obj: &Value, id: &str) -> Result<CommentPage> {
    ensure!(number(&obj["status_code"]) == Some(0), "{LIMITED}");
    if obj.get("aweme_id").is_some() || obj.get("awemeId").is_some() {
        ensure!(matches_work(obj, id), "{LIMITED}");
    }
    let total = number(&obj["total"]);
    let entries = obj["comments"].as_array();
    if entries.is_none_or(|v| v.is_empty()) {
        ensure!(
            total == Some(0) && (entries.is_some() || obj["comments"].is_null()),
            "{LIMITED}"
        );
        return Ok(CommentPage::empty());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut sources = Vec::new();
    for item in entries.unwrap() {
        if !matches_work(item, id) {
            continue;
        }
        if let Some(row) = comment(item, &mut seen) {
            sources.push(item);
            out.push(row);
        }
        if out.len() == MAX_COMMENTS {
            break;
        }
    }
    // Prioritize top-level comments. Only use replies already present on this
    // page, without following links, expanding threads, or recursing.
    for (row, source) in out.iter_mut().zip(sources) {
        let parent = key(&source["cid"]);
        for reply in source["reply_comment"].as_array().into_iter().flatten() {
            if seen.len() >= MAX_COMMENTS {
                break;
            }
            if (reply.get("aweme_id").is_some() || reply.get("awemeId").is_some())
                && !matches_work(reply, id)
            {
                continue;
            }
            if key(&reply["reply_id"]).is_some_and(|to| parent.as_ref() != Some(&to)) {
                continue;
            }
            if let Some(child) = comment(reply, &mut seen) {
                row.replies.push(child);
            }
        }
    }
    ensure!(!out.is_empty(), "{LIMITED}");
    Ok(CommentPage { rows: out, total })
}

/// Public first batch only. An empty vector means the page explicitly reported zero comments.
pub fn comments(id: &str, album: bool, cancel: &AtomicBool) -> Result<Vec<Comment>> {
    Ok(comment_page(id, album, cancel)?.rows)
}

pub fn comment_page(id: &str, album: bool, cancel: &AtomicBool) -> Result<CommentPage> {
    check(cancel)?;
    ensure!(links::valid_id(id), "作品 ID 无效");
    static SLOTS: AtomicUsize = AtomicUsize::new(2);
    let deadline = Instant::now() + Duration::from_secs(15);
    let _slot = loop {
        check(cancel)?;
        if SLOTS
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
        {
            break Slot(&SLOTS);
        }
        ensure!(Instant::now() < deadline, "评论加载超时，请稍后重试");
        thread::sleep(Duration::from_millis(80))
    };
    let kind = if album { "note" } else { "video" };
    let mut browser = Browser::launch_before(cancel, deadline)?;
    browser.start(
        &format!("https://www.douyin.com/{kind}/{id}"),
        super::BLOCK_MEDIA,
        cancel,
    )?;
    let started = Instant::now();
    let mut next = started + Duration::from_millis(650);
    let mut action = false;
    let mut waiting = None;
    let mut pending = HashSet::new();
    let mut bodies = HashSet::new();
    let mut matched = false;
    let mut batch = None;
    let mut warning = None;
    while Instant::now() < deadline {
        check(cancel)?;
        if matched {
            if let Some(result) = batch.take() {
                return Ok(result);
            }
        }
        if Instant::now() >= next {
            let interact = !action && started.elapsed() > Duration::from_secs(3);
            let js = format!("{SNAPSHOT}('{id}',{interact})");
            let call = browser.send(
                "Runtime.evaluate",
                json!({"expression":js,"returnByValue":true,"timeout":1000}),
            )?;
            waiting = Some(call);
            next = Instant::now() + Duration::from_millis(900);
        }
        let Some(msg) = browser.read()? else { continue };
        let p = &msg["params"];
        match msg["method"].as_str() {
            Some("Network.responseReceived") => {
                let response = &p["response"];
                if !response["url"]
                    .as_str()
                    .is_some_and(|url| list_url(url, id))
                {
                    continue;
                }
                if response["status"].as_f64() == Some(200.) {
                    if let Some(req) = p["requestId"].as_str() {
                        pending.insert(req.to_owned());
                    }
                } else {
                    warning = Some(LIMITED)
                }
            }
            Some("Network.loadingFinished") => {
                if let Some(req) = p["requestId"].as_str().filter(|r| pending.remove(*r)) {
                    bodies
                        .insert(browser.send("Network.getResponseBody", json!({"requestId":req}))?);
                }
            }
            _ => {
                let Some(call) = msg["id"].as_u64() else {
                    continue;
                };
                if bodies.remove(&call) {
                    // The page may produce a transient empty response before its public list.
                    if let Some(obj) = response_body(&msg["result"]) {
                        match parse_list(&obj, id) {
                            Ok(v) => batch = Some(v),
                            Err(_) => warning = Some(LIMITED),
                        }
                    }
                } else if Some(call) == waiting {
                    waiting = None;
                    let page = &msg["result"]["result"]["value"];
                    matched = current_page(text(page, &["href"]), id);
                    if !matched {
                        continue;
                    }
                    if page["gone"] == true {
                        bail!("作品已失效或不可公开访问")
                    }
                    if page["challenge"] == true {
                        bail!("{LOGIN}")
                    }
                    if page["closed"] == true {
                        bail!("该作品评论已关闭或暂不可见")
                    }
                    if page["login"] == true {
                        warning = Some(LOGIN)
                    } else if page["empty"] == true && batch.is_none() {
                        return Ok(CommentPage::empty());
                    }
                    action |= page["acted"] == true;
                }
            }
        }
    }
    check(cancel)?;
    bail!("{}", warning.unwrap_or("未读取到公开评论，请稍后重试"))
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "7000000000000000001";

    #[test]
    fn never_use_unrelated_work_or_reply_list() {
        assert!(list_url(
            &format!("https://www.douyin.com/aweme/v1/web/comment/list/?aweme_id={ID}&cursor=0"),
            ID
        ));
        for url in [
            "https://www.douyin.com/aweme/v1/web/comment/list/reply/?aweme_id=7000000000000000001",
            "https://www.douyin.com/aweme/v1/web/comment/list/?aweme_id=7000000000000000001&aweme_id=11111",
            "https://douyin.com.invalid/aweme/v1/web/comment/list/?aweme_id=7000000000000000001",
            "https://www.douyin.com/aweme/v1/web/comment/list/?aweme_id=11111",
        ]{assert!(!list_url(url,ID))}
        let obj = json!({"status_code":0,"comments":[
            {"aweme_id":"12345","text":"别的作品"},
            {"aweme_id":ID,"is_folded":true,"text":"折叠"},
            {"aweme_id":ID,"cid":"1","text":"有趣","user":{"nickname":"小张","avatar_thumb":{"url_list":["https://evil.invalid/a.jpg","https://p3.douyinpic.com/face.jpg"]}},"ip_label":"辽宁","digg_count":"0","create_time":1721311311},
            {"aweme_id":ID,"cid":"1","text":"重复"},
            {"aweme_id":ID,"text":"  ","video_list":[{}]},
            {"aweme_id":ID,"image_list":[{}]}]});
        let rows = parse_list(&obj, ID).unwrap().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0],
            Comment {
                author: "小张".into(),
                text: "有趣".into(),
                likes: Some(0),
                created_at: 1721311311,
                avatar_url: "https://p3.douyinpic.com/face.jpg".into(),
                location: "辽宁".into(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn only_public_labels_and_direct_replies() {
        let obj = json!({"status_code":0,"comments":[
            {"aweme_id":ID,"cid":"21","text":"问题","ip_label":"192.0.2.2","reply_comment":[
                {"aweme_id":ID,"cid":"22","reply_id":21,"text":"回答","ip_label":"IP属地：辽宁",
                  "user":{"nickname":"甲","avatar_thumb":{"url_list":["https://p3.byteimg.com/aa.webp"]}},
                  "reply_comment":[{"text":"下一级"}]},
                {"aweme_id":ID,"cid":22,"text":"重复"},
                {"aweme_id":"12345","cid":"23","text":"其他作品"},
                {"aweme_id":ID,"reply_id":"88","text":"错误关联"},
                {"cid":24,"text":"第二条","ip":"192.0.2.1","ip_label":"2001:db8::"},
                {"cid":25,"text":"","image_list":[{}]},
                {"cid":26,"text":"隐藏","is_folded":true}
            ]},
            {"aweme_id":ID,"cid":27,"text":"有回复数无正文","reply_comment_total":10}
        ]});
        let CommentPage { rows, total } = parse_list(&obj, ID).unwrap();
        assert_eq!(total, None);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].location.is_empty());
        let replies = &rows[0].replies;
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].author, "甲");
        assert_eq!(replies[0].text, "回答");
        assert_eq!(replies[0].location, "辽宁");
        assert_eq!(replies[0].avatar_url, "https://p3.byteimg.com/aa.webp");
        assert!(replies[0].replies.is_empty());
        assert!(replies[1].location.is_empty());
        assert!(rows[1].replies.is_empty());
    }

    #[test]
    fn explicit_zero_only_and_cap_results() {
        for invalid in [
            json!({}),
            json!({"status_code":0,"comments":[]}),
            json!({"status_code":0,"aweme_id":"12345","total":0,"comments":[]}),
            json!({"status_code":0,"total":1,"comments":[{"aweme_id":"12345","text":"其他作品"}]}),
            json!({"status_code":0,"total":88,"comments":[]}),
            json!({"status_code":1,"total":0,"comments":[]}),
        ] {
            assert!(parse_list(&invalid, ID).is_err())
        }
        let empty = parse_list(&json!({"status_code":0,"total":0,"comments":[]}), ID).unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.total, Some(0));
        let items = (1..=35)
            .map(|i| json!({"aweme_id":ID,"text":format!("评论 {i}")}))
            .collect::<Vec<_>>();
        let obj = json!({"status_code":0,"total":"635","comments":items});
        let page = parse_list(&obj, ID).unwrap();
        assert_eq!(page.rows.len(), 20);
        assert_eq!(page.total, Some(635));
        assert!(comments(ID, false, &AtomicBool::new(true)).is_err());
        assert!(comments("invalid", true, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn only_explicit_list_total_counts() {
        let mut obj = json!({"status_code":0, "aweme_id":ID, "comment_count":17,
            "comments":[{"aweme_id":ID,"text":"问题","reply_comment_total":8}]});
        assert_eq!(parse_list(&obj, ID).unwrap().total, None);
        for invalid in [json!(null), json!(true), json!(-1), json!("8条")] {
            obj["total"] = invalid;
            assert_eq!(parse_list(&obj, ID).unwrap().total, None);
        }
        obj["total"] = json!(120);
        assert_eq!(parse_list(&obj, ID).unwrap().total, Some(120));
    }

    #[test]
    #[ignore = "optional public comment test, requires DOUYIN_PUBLIC_ID"]
    fn public_first_batch() {
        let id = std::env::var("DOUYIN_PUBLIC_ID").unwrap();
        let rows = comments(&id, false, &AtomicBool::new(false)).unwrap();
        let all = rows
            .iter()
            .flat_map(|c| std::iter::once(c).chain(c.replies.iter()))
            .collect::<Vec<_>>();
        eprintln!(
            "comments={} replies={} author={} likes={} time={} location={} avatar_url={}",
            rows.len(),
            all.len() - rows.len(),
            all.iter().filter(|c| !c.author.is_empty()).count(),
            all.iter().filter(|c| c.likes.is_some()).count(),
            all.iter().filter(|c| c.created_at > 0).count(),
            all.iter().filter(|c| !c.location.is_empty()).count(),
            all.iter().filter(|c| !c.avatar_url.is_empty()).count()
        );
        assert!((1..=20).contains(&all.len()));
        assert!(all.iter().all(|c| !c.text.trim().is_empty()));
        if std::env::var_os("CHECK_COMMENT_AVATARS").is_some() {
            let avatars: HashSet<_> = all
                .iter()
                .map(|c| c.avatar_url.as_str())
                .filter(|u| !u.is_empty())
                .collect();
            let valid = avatars
                .iter()
                .filter(|u| {
                    crate::download::fetch_image(u)
                        .is_ok_and(|bytes| image::load_from_memory(&bytes).is_ok())
                })
                .count();
            eprintln!("decoded avatars={valid}/{}", avatars.len());
            assert!(valid > 0);
        }
    }
}
