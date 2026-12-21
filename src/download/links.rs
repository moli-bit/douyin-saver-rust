use std::sync::{atomic::AtomicBool, LazyLock};

use super::{check, client};
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use reqwest::header::LOCATION;
use url::{form_urlencoded, Url};

static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:https?://)?(?:(v)\s*\.\s*|(?:(?:www|m)\s*\.\s*)?(?:ies)?)douyin\s*\.\s*com",
        r"(?:\s*/\s*([a-z0-9_~%/.-]*))?(?:\?([a-z0-9_~%/?&=+.-]*))?"
    ))
    .unwrap()
});
static HTTP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)https?\s*[:：]\s*/\s*/\s*").unwrap());
static UNSLASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\([.:/?&=_#-])").unwrap());
static PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:share/)?(video|slides|note)/([0-9]{1,25})/?$").unwrap());
static TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^A-Za-z0-9+])((?:[#＃] *[^ #＃]+ *)+)$").unwrap());

fn visible(raw: &str) -> String {
    html_escape::decode_html_entities(raw).replace(
        ['\u{200b}', '\u{200e}', '\u{200f}', '\u{2060}', '\u{feff}'],
        "",
    )
}
pub(super) fn title(raw: &str) -> String {
    let s = visible(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let Some(tags) = TAGS.captures(&s) else {
        return s;
    };
    let prefix = s[..tags.get(1).unwrap().start()].trim();
    if prefix.is_empty() {
        s.replace(['#', '＃'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        prefix.to_string()
    }
}
pub(super) fn valid_id(id: &str) -> bool {
    (5..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn work(path: &str, query: &str) -> Option<(String, String)> {
    let found = PATH.captures(path);
    if let Some(m) = &found {
        if &m[1] != "video" {
            return Some((m[2].into(), "note".into()));
        }
    }
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        if k == "modal_id" && (1..=25).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()) {
            return Some((v.into_owned(), "video".into()));
        }
    }
    found.map(|m| (m[2].into(), "video".into()))
}

/// Normalize only Douyin work links, without keeping analytics parameters or share text.
pub fn extract_url(raw: &str) -> Option<String> {
    let visible = visible(raw);
    let escaped = UNSLASH.replace_all(&visible, "$1");
    let s = HTTP.replace_all(&escaped, "https://");
    for parts in LINK.captures_iter(&s) {
        let whole = parts.get(0).unwrap();
        // A path component on somebody else's site must not become a short code.
        if s[..whole.start()]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || "_.@/=&%-".contains(c))
            || s[whole.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "_.@:/%-".contains(c))
        {
            continue;
        }
        let path = parts
            .get(2)
            .map_or("", |m| m.as_str())
            .trim_end_matches('.');
        if parts.get(1).is_some() {
            let code = path.strip_suffix('/').unwrap_or(path);
            if (2..=128).contains(&code.len())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Some(format!("https://v.douyin.com/{code}/"));
            }
        } else if let Some((id, kind)) = work(path, parts.get(3).map_or("", |m| m.as_str())) {
            return Some(format!("https://www.douyin.com/{kind}/{id}"));
        }
    }
    None
}

pub(super) fn domain(host: &str, suffix: &str) -> bool {
    host == suffix
        || host
            .strip_suffix(suffix)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

pub(super) fn trusted_url(raw: &str, hosts: &[&str]) -> Option<Url> {
    if raw.bytes().any(|b| b <= 32 || b == 127 || b == b'\\') {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    let host = u.host_str()?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port().is_some()
        || raw.split('/').nth(2)?.contains('@')
        || !hosts.iter().any(|suffix| domain(host, suffix))
    {
        return None;
    }
    Some(u)
}

pub(super) fn music_url(raw: &str) -> bool {
    trusted_url(
        raw,
        &[
            "douyinstatic.com",
            "douyinvod.com",
            "bytevod.com",
            "douyin.com",
            "zjcdn.com",
            "bytetos.com",
        ],
    )
    .is_some_and(|url| url.path().len() > 1)
}

pub(super) fn image_url(raw: &str) -> bool {
    trusted_url(
        raw,
        &[
            "douyinpic.com",
            "byteimg.com",
            "douyin.com",
            "douyinstatic.com",
            "pstatp.com",
            "zjcdn.com",
            "bytetos.com",
        ],
    )
    .is_some_and(|url| {
        let path = url.path().to_ascii_lowercase();
        path.len() > 1
            && ![".mp4", ".webm", ".mov", ".m3u8", ".mpd"]
                .iter()
                .any(|e| path.ends_with(e))
    })
}

pub fn identify(url: &str, cancel: &AtomicBool) -> Result<(String, String)> {
    check(cancel)?;
    let mut link = extract_url(url).context("未找到抖音视频或图文链接")?;
    let mut session = None;
    for _ in 0..5 {
        check(cancel)?;
        let part =
            trusted_url(&link, &["douyin.com", "iesdouyin.com"]).context("短链接没有跳转到抖音")?;
        if let Some((id, kind)) = work(
            part.path().trim_start_matches('/'),
            part.query().unwrap_or(""),
        ) {
            ensure!(valid_id(&id), "作品 ID 无效");
            return Ok((id, kind));
        }
        if session.is_none() {
            session = Some(client(12)?)
        }
        let response = session
            .as_ref()
            .unwrap()
            .get(part.clone())
            .send()
            .context("短链接访问失败，请检查网络或粘贴完整作品网址")?;
        if !response.status().is_redirection() {
            break;
        }
        let target = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .context("短链接已失效")?;
        link = part.join(target).context("短链接无效")?.to_string();
    }
    bail!("找不到对应的作品，请确认分享链接仍然有效")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_share_text() {
        for raw in [r"0.51 1pm 标题 😊 https\://v.douyin.com/Test-1_2/ 复制", "https ： / / v . douyin . com / Test-\u{200b}1_2 /",
                    "https://example.org/abc https://www.douyin.com/user/w\nHTTP://V.DOUYIN.COM/Test-1_2/?t=0",
                    r"https\:\/\/v\.douyin\.com\/Test-1_2\/","&#x20;https&#58;//v.douyin.com/Test-1_2/。https://v.douyin.com/other/"] {
            assert_eq!(extract_url(raw).as_deref(),Some("https://v.douyin.com/Test-1_2/"),"{raw}");
        }
        for raw in [
            "https://www.douyin.com/user/a?tab=post&amp;modal_id=123456",
            "www.iesdouyin.com/share/video/123456/?x=y",
        ] {
            assert_eq!(
                identify(raw, &AtomicBool::new(false)).unwrap(),
                ("123456".into(), "video".into())
            );
        }
        assert_eq!(
            identify(
                "m.iesdouyin.com/share/slides/123456/?modal_id=12",
                &AtomicBool::new(false)
            )
            .unwrap(),
            ("123456".into(), "note".into())
        );
    }
    #[test]
    fn rejects_impostors() {
        for raw in [
            "https://v.douyin.com.evil.test/abc/",
            "https://v.douyin.com@evil.test/abc/",
            "https://bad.example/v.douyin.com/abc/",
            "ftp://v.douyin.com/abc/",
            "v.iesdouyin.com/abc/",
            "www.douyin.com/note/123abc",
            "www.douyin.com/?modal_id=123a",
            "notdouyin.com/video/123",
        ] {
            assert!(extract_url(raw).is_none(), "{raw}");
        }
        for raw in [
            "https://u@v.douyinpic.com/test",
            "https://v.douyinpic.com.evil.test/i",
            "https://p3.byteimg.com:9000/escape",
            "http://p3.douyin.com/p",
            "https://p3.byteimg.com/clip.mp4?y=1",
        ] {
            assert!(!image_url(raw))
        }
        for raw in [
            "https://douyinstatic.com.invalid.test/track",
            "https://user@v.douyinvod.com/track",
            "https://sf6.douyinstatic.com:4430/track",
            "http://sf6.douyinstatic.com/track",
            "https://127.0.0.1/track",
        ] {
            assert!(!music_url(raw))
        }
        assert!(identify("v.douyin.com/abc/", &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn cleans_titles() {
        assert_eq!(title("清末\n民初#美食#北京"), "清末 民初");
        assert_eq!(title("#AIGC # 美食＃北京"), "AIGC 美食 北京");
        assert_eq!(title("C# 编程 #技术"), "C# 编程");
        assert_eq!(title("今天 #小猫 去哪了？ #日常"), "今天 #小猫 去哪了？");
    }
}
