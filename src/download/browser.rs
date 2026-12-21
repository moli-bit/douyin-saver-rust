//! Private, short-lived Chromium. Never use the user's profile, cookies or browser tabs.
use super::{
    check,
    detail::{current_page, embedded, Details},
    first, links, variants, Info,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tungstenite::{client, Message, WebSocket};

mod comments;
pub use comments::{comment_page, comments, CommentPage};

const BLOCK_MEDIA: &[&str] = &[
    "*douyinvod.com/*",
    "*bytevod.com/*",
    "*/video/tos/*",
    "*/aweme/v1/play/*",
    "*mime_type=video*",
    "*.mp4*",
    "*.mp3*",
    "*.jpg*",
    "*.webp*",
    "*.woff*",
    "*.png*",
];

const PAGE: &str = r#"(() => ({
    href:location.href, ua:navigator.userAgent,
    desc:document.querySelector('meta[name="description"]')?.content||'',
    title:document.querySelector('h1')?.innerText||'',
    author:document.querySelector('[data-e2e="user-info"] a[href*="/user/"]')?.innerText||'',
    image:document.head?.querySelector('meta[property="og:image"]')?.content||'',
    ogUrl:document.head?.querySelector('meta[property="og:url"]')?.content||'',
    canonical:document.head?.querySelector('link[rel="canonical"]')?.href||'',
    message:(document.body?.innerText||'').slice(0,1800),
    ready:[...document.querySelectorAll('video')].some(v=>v.videoWidth>0),
    scripts:[...document.scripts].filter(s=>s.id==='RENDER_DATA'||s.textContent.trimStart().startsWith('self.__pace_f.push('))
                  .map(s=>s.textContent)
}))()"#;

struct Slot(&'static AtomicUsize);
impl Slot {
    fn acquire(background: bool, cancel: &AtomicBool) -> Result<Self> {
        static FOREGROUND: AtomicUsize = AtomicUsize::new(2);
        static BACKGROUND: AtomicUsize = AtomicUsize::new(1);
        let slots = if background { &BACKGROUND } else { &FOREGROUND };
        loop {
            check(cancel)?;
            if slots
                .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok()
            {
                return Ok(Self(slots));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

struct Browser {
    child: Child,
    profile: TempDir,
    socket: Option<WebSocket<TcpStream>>,
    next: u64,
    session: Option<String>,
    startup_deadline: Instant,
}

impl Browser {
    fn launch(cancel: &AtomicBool) -> Result<Self> {
        Self::launch_before(cancel, Instant::now() + Duration::from_secs(30))
    }
    fn launch_before(cancel: &AtomicBool, deadline: Instant) -> Result<Self> {
        for rel in [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
        ] {
            for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(env::var_os)
            {
                let exe = std::path::PathBuf::from(root).join(rel);
                if !exe.is_file() {
                    continue;
                }
                check(cancel)?;
                ensure!(Instant::now() < deadline, "临时浏览器启动超时");
                let profile = tempfile::Builder::new()
                    .prefix("douyin-public-")
                    .tempdir()
                    .context("无法创建临时浏览器目录")?;
                let mut user_data = std::ffi::OsString::from("--user-data-dir=");
                user_data.push(profile.path());
                let Ok(child) = Command::new(exe)
                    .arg(user_data)
                    .args([
                        "--headless=new",
                        "--remote-debugging-port=0",
                        "--remote-debugging-address=127.0.0.1",
                        "--no-first-run",
                        "--no-default-browser-check",
                        "--disable-extensions",
                        "--disable-background-networking",
                        "--mute-audio",
                        "--lang=zh-CN",
                        "--window-size=1440,960",
                        "about:blank",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(0x08000000)
                    .spawn()
                else {
                    continue;
                };
                let mut browser = Browser {
                    child,
                    profile,
                    socket: None,
                    next: 0,
                    session: None,
                    startup_deadline: deadline,
                };
                if browser.connect(cancel).is_ok() {
                    return Ok(browser);
                }
            }
        }
        check(cancel)?;
        bail!("无法启动临时浏览器，请检查 Chrome 或 Edge 是否可用")
    }
    fn connect(&mut self, cancel: &AtomicBool) -> Result<()> {
        let file = self.profile.path().join("DevToolsActivePort");
        let deadline = self
            .startup_deadline
            .min(Instant::now() + Duration::from_secs(7));
        while Instant::now() < deadline {
            check(cancel)?;
            ensure!(self.child.try_wait()?.is_none(), "临时浏览器已关闭");
            thread::sleep(Duration::from_millis(50));
            let Ok(data) = fs::read_to_string(&file) else {
                continue;
            };
            let mut lines = data.lines();
            let Some(port) = lines.next().and_then(|s| s.parse::<u16>().ok()) else {
                continue;
            };
            let Some(path) = lines.next().filter(|s| s.starts_with("/devtools/browser/")) else {
                continue;
            };
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let Ok(socket) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
                continue;
            };
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            socket.set_write_timeout(Some(Duration::from_secs(2)))?;
            let Ok((ws, _)) = client(format!("ws://{addr}{path}"), socket) else {
                continue;
            };
            ws.get_ref()
                .set_read_timeout(Some(Duration::from_millis(140)))?;
            self.socket = Some(ws);
            return Ok(());
        }
        bail!("临时浏览器启动超时")
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next += 1;
        let mut command = json!({"id":self.next,"method":method,"params":params});
        if let Some(session) = self.session.as_ref() {
            command["sessionId"] = Value::String(session.clone());
        }
        self.socket
            .as_mut()
            .context("临时浏览器未连接")?
            .send(Message::Text(command.to_string().into()))
            .context("无法访问作品页面")?;
        Ok(self.next)
    }
    fn read(&mut self) -> Result<Option<Value>> {
        match self.socket.as_mut().context("临时浏览器未连接")?.read() {
            Ok(Message::Text(event)) => Ok(serde_json::from_str(&event).ok()),
            Ok(Message::Close(_)) => bail!("临时浏览器已关闭"),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(_) => bail!("访问作品页面中断，请重试"),
        }
    }
    fn init_call(&mut self, method: &str, params: Value, cancel: &AtomicBool) -> Result<Value> {
        let call = self.send(method, params)?;
        let until = self
            .startup_deadline
            .min(Instant::now() + Duration::from_secs(5));
        while Instant::now() < until {
            check(cancel)?;
            if let Some(mut reply) = self.read()? {
                if reply["id"] == call {
                    ensure!(reply.get("error").is_none(), "临时浏览器不支持此操作");
                    return Ok(reply["result"].take());
                }
            }
        }
        bail!("临时浏览器未就绪，请重试")
    }
    fn start(&mut self, url: &str, blocked: &[&str], cancel: &AtomicBool) -> Result<()> {
        let target = self.init_call("Target.createTarget", json!({"url":"about:blank"}), cancel)?;
        let page = self.init_call(
            "Target.attachToTarget",
            json!({"targetId":target["targetId"],"flatten":true}),
            cancel,
        )?;
        self.session = Some(
            page["sessionId"]
                .as_str()
                .context("无法打开临时标签页")?
                .to_owned(),
        );
        self.init_call(
            "Network.enable",
            json!({"maxTotalBufferSize":32_000_000,"maxResourceBufferSize":12_000_000}),
            cancel,
        )?;
        if !blocked.is_empty() {
            self.init_call("Network.setBlockedURLs", json!({"urls":blocked}), cancel)?;
        }
        self.send("Page.navigate", json!({"url":url}))?;
        Ok(())
    }
}
impl Drop for Browser {
    fn drop(&mut self) {
        if self.socket.is_some() {
            self.session = None;
            let _ = self.send("Browser.close", json!({}));
            for _ in 0..20 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(40));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn response_body(result: &Value) -> Option<Value> {
    let raw = result["body"].as_str()?;
    if result["base64Encoded"] == true {
        serde_json::from_slice(&STANDARD.decode(raw).ok()?).ok()
    } else {
        serde_json::from_str(raw).ok()
    }
}

pub(super) fn load(id: &str, kind: &str, cancel: &AtomicBool, background: bool) -> Result<Info> {
    load_page(id, kind, cancel, background, background)
}

fn load_page(
    id: &str,
    kind: &str,
    cancel: &AtomicBool,
    background: bool,
    block_media: bool,
) -> Result<Info> {
    ensure!(
        links::valid_id(id) && matches!(kind, "note" | "video"),
        "作品 ID 或类型无效"
    );
    let _slot = Slot::acquire(background, cancel)?;
    let mut browser = Browser::launch(cancel)?;
    // Only the explicit comment reader should trigger the page's comment requests.
    let mut blocked = vec!["*/aweme/v1/web/comment/*"];
    if block_media {
        blocked.extend_from_slice(BLOCK_MEDIA);
    }
    browser.start(
        &format!("https://www.douyin.com/{kind}/{id}"),
        &blocked,
        cancel,
    )?;
    let mut pending = HashSet::<String>::new();
    let mut bodies = HashSet::<u64>::new();
    let mut pages = HashMap::<u64, Instant>::new();
    let mut details = Details::new();
    let started = Instant::now();
    let mut next_meta = started + Duration::from_millis(650);
    let limit = Duration::from_secs(if background { 9 } else { 26 });
    let mut next_check = started;
    while started.elapsed() < limit {
        check(cancel)?;
        if next_check <= Instant::now() {
            let fallback = started.elapsed() >= Duration::from_secs(if background { 8 } else { 5 });
            if let Some(info) = details.info(id, kind, background, fallback)? {
                if !details.page.is_null() || started.elapsed() > Duration::from_secs(2) {
                    return Ok(info);
                }
            }
            next_check = Instant::now() + Duration::from_millis(220);
        }
        if next_meta <= Instant::now() {
            pages.retain(|_, t| t.elapsed() < Duration::from_secs(3));
            if pages.is_empty() {
                let call = browser.send(
                    "Runtime.evaluate",
                    json!({"expression":PAGE,"returnByValue":true,"timeout":2400}),
                )?;
                pages.insert(call, Instant::now());
            }
            next_meta = Instant::now() + Duration::from_millis(1100);
        }
        let Some(mut msg) = browser.read()? else {
            continue;
        };
        let params = &msg["params"];
        match msg["method"].as_str() {
            Some("Network.responseReceived") => {
                let response = &params["response"];
                if !matches!(response["status"].as_f64(), Some(200.0 | 206.0)) {
                    continue;
                }
                let Some(raw) = response["url"].as_str() else {
                    continue;
                };
                if raw.contains("/aweme/detail/")
                    && links::trusted_url(raw, &["douyin.com"]).is_some()
                {
                    if let Some(request) = params["requestId"].as_str() {
                        pending.insert(request.to_owned());
                    }
                } else if raw.contains("/video/tos/") || raw.contains("mime_type=video_mp4") {
                    if let Some(source) = variants::source(raw) {
                        details
                            .tracks
                            .entry(source)
                            .or_insert_with(|| raw.to_owned());
                    }
                }
            }
            Some("Network.loadingFinished") => {
                if let Some(request) = params["requestId"].as_str().filter(|s| pending.remove(*s)) {
                    let call =
                        browser.send("Network.getResponseBody", json!({"requestId":request}))?;
                    bodies.insert(call);
                }
            }
            _ => {
                let Some(call) = msg["id"].as_u64() else {
                    continue;
                };
                if bodies.remove(&call) {
                    if let Some(obj) = response_body(&msg["result"]) {
                        let item = first(&obj, &["aweme_detail", "awemeDetail"]);
                        details.add(item.clone(), id);
                    }
                } else if pages.remove(&call).is_some() {
                    let Some(page) = msg.pointer_mut("/result/result/value") else {
                        continue;
                    };
                    let mut page = page.take();
                    if !current_page(page["href"].as_str().unwrap_or(""), id) {
                        continue;
                    }
                    embedded(&page["scripts"], id, &mut details);
                    page["scripts"] = Value::Null;
                    details.page = page;
                }
            }
        }
    }
    check(cancel)?;
    details
        .info(id, kind, background, true)?
        .context(if background {
            "未读取到公开互动数据"
        } else {
            "未获取到公开作品，请确认链接有效并稍后重试"
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "optional, requires DOUYIN_ALBUM_ID and FFMPEG_EXE"]
    fn public_album_music() {
        let id = env::var("DOUYIN_ALBUM_ID").unwrap();
        let stop = AtomicBool::new(false);
        let info = load_page(&id, "note", &stop, false, true).unwrap();
        assert_eq!(info.id, id);
        assert!(!info.slides.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = std::path::PathBuf::from(env::var_os("FFMPEG_EXE").unwrap());
        let saved = crate::download::save(&info, dir.path(), &ffmpeg, &stop, &|_, _| {}).unwrap();
        let track = fs::read(saved.join("BGM.m4a")).unwrap();
        eprintln!("pages={}, track bytes={}", info.slides.len(), track.len());
        assert_eq!(&track[4..8], b"ftyp");
        assert_eq!(fs::read_dir(saved).unwrap().count(), info.slides.len() + 1);
    }
    #[test]
    #[ignore = "optional, requires DOUYIN_PUBLIC_ID and a public page"]
    fn public_detail_without_media() {
        let id = env::var("DOUYIN_PUBLIC_ID").expect("set DOUYIN_PUBLIC_ID to a public work ID");
        let stop = AtomicBool::new(false);
        let info = load_page(&id, "video", &stop, false, true).unwrap();
        assert_eq!(info.id, id);
        assert!(!info.author.is_empty());
        assert!(!info.streams.is_empty() || !info.slides.is_empty());
        let s = &info.social;
        eprintln!(
            "author_uid={} streams={} slides={} best={:?} counts={:?} avatar={} cover={}",
            !info.author_uid.is_empty(),
            info.streams.len(),
            info.slides.len(),
            info.streams.first().map(|v| v.label.as_str()),
            (s.likes, s.comments, s.favorites, s.shares),
            !s.avatar_url.is_empty(),
            !info.cover_url.is_empty()
        );
        assert!(s.updated_at > 0);
        if !s.avatar_url.is_empty() {
            let avatar = crate::download::fetch_image(&s.avatar_url).unwrap();
            assert!(image::load_from_memory(&avatar).is_ok());
        }
    }
    #[test]
    fn raw_json_preserves_work_ids() {
        let body = r#"{"aweme_detail":{"aweme_id":7000000000000000001}}"#;
        let b64 = json!({"body":STANDARD.encode(body),"base64Encoded":true});
        assert_eq!(
            response_body(&b64).unwrap()["aweme_detail"]["aweme_id"],
            7000000000000000001u64
        );
        assert_eq!(response_body(&b64), response_body(&json!({"body":body})));
        assert!(response_body(&json!({"body":"<!doctype html>"})).is_none());
    }
    #[test]
    #[ignore = "Optional smoke test of the installed browser in a fresh blank profile"]
    fn empty_browser_lifecycle() {
        let stop = AtomicBool::new(false);
        let mut b = Browser::launch(&stop).unwrap();
        b.start("about:blank", &[], &stop).unwrap();
        let result = b
            .init_call(
                "Runtime.evaluate",
                json!({"expression":"location.href","returnByValue":true}),
                &stop,
            )
            .unwrap();
        assert_eq!(result["result"]["value"], "about:blank");
    }
}
