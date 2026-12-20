//! Keep mirrors and any matching DASH audio with the exact rendition they belong to.
use super::{
    first,
    links::{domain, trusted_url},
    number, text,
};
use regex::Regex;
use serde_json::Value;
use std::{cmp::Reverse, collections::HashSet, sync::LazyLock};

const PLAY: &[&str] = &[
    "play_addr_h264",
    "playAddrH264",
    "play_addr",
    "playAddr",
    "play_addr_265",
    "play_addr_h265",
    "playAddrH265",
    "play_addr_bytevc1",
    "playAddrBytevc1",
];
const RATES: &[&str] = &["bit_rate", "bitRate", "bitRateList", "bit_rate_list"];
const LABELS: &[&str] = &[
    "resolution",
    "res_enum",
    "resEnum",
    "definition",
    "ratio",
    "gear_name",
    "gearName",
    "quality",
];
pub(super) const MEDIA_HOSTS: &[&str] = &[
    "douyinvod.com",
    "douyin.com",
    "bytevod.com",
    "douyinpic.com",
    "zjcdn.com",
];

#[derive(Debug, Default)]
pub(super) struct Stream {
    pub urls: Vec<String>,
    pub audio: Vec<String>,
    pub label: String,
    pixels: u64,
    rate: u64,
}
impl Stream {
    pub fn direct(url: String, audio: Option<String>) -> Self {
        Self {
            urls: vec![url],
            audio: audio.into_iter().collect(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Source {
    Mp4,
    Video,
    Audio,
}

pub(super) fn source(raw: &str) -> Option<Source> {
    let url = trusted_url(raw, MEDIA_HOSTS)?;
    let path = url.path().to_ascii_lowercase();
    if path.contains("/playwm/") || [".m3u8", ".mpd", ".webm"].iter().any(|e| path.ends_with(e)) {
        None
    } else if path.contains("/media-audio-") {
        Some(Source::Audio)
    } else if path.contains("/media-video-") {
        Some(Source::Video)
    } else if path.contains("/dash/") {
        None
    } else {
        Some(Source::Mp4)
    }
}

pub(super) fn urls(data: &Value) -> Vec<String> {
    fn collect(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) if s.starts_with("https://") && !out.contains(s) => {
                out.push(s.clone())
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, out)
                }
            }
            Value::Object(obj) => {
                for k in [
                    "url_list",
                    "urlList",
                    "src",
                    "url",
                    "main_url",
                    "mainUrl",
                    "backup_url",
                    "backupUrl",
                ] {
                    if let Some(child) = obj.get(k) {
                        collect(child, out)
                    }
                }
            }
            _ => (),
        }
    }
    let mut result = Vec::new();
    collect(data, &mut result);
    result
}

fn cdn(addr: &Value, allowed: &[Source]) -> Vec<String> {
    urls(addr)
        .into_iter()
        .filter(|s| {
            source(s).is_some_and(|kind| allowed.contains(&kind))
                && trusted_url(s, MEDIA_HOSTS)
                    .is_some_and(|url| !domain(url.host_str().unwrap_or(""), "douyin.com"))
        })
        .collect()
}

fn exact(value: &Value) -> Option<(u64, u64)> {
    let w = number(&value["width"])?;
    let h = number(&value["height"])?;
    ((1..=65535).contains(&w) && (1..=65535).contains(&h)).then_some((w, h))
}

fn dimensions(addr: &Value, variant: &Value, aspect: f64) -> (u64, String) {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^0-9])([0-9]{2,5})\s*[x×*]\s*([0-9]{2,5})(?:$|[^0-9])").unwrap()
    });
    static TIER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[^0-9])([0-9]{1,2})k(?:$|[^a-z0-9])").unwrap());
    static SHORT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])([0-9]{3,5})p?(?:$|[^a-z0-9])").unwrap());
    if let Some((w, h)) = exact(addr).or_else(|| exact(variant)) {
        return (w * h, format!("{w}×{h}"));
    }
    let mut labels = Vec::new();
    for &key in LABELS {
        for obj in [addr, variant] {
            if let Some(v) = obj.get(key) {
                let s = v
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .or_else(|| number(v).map(|n| n.to_string()));
                if let Some(label) = s {
                    if let Some(pair) = PAIR.captures(&label) {
                        if let (Ok(w @ 1..), Ok(h @ 1..)) =
                            (pair[1].parse::<u16>(), pair[2].parse::<u16>())
                        {
                            return (u64::from(w) * u64::from(h), format!("{w}×{h}"));
                        }
                    }
                    labels.push(label)
                }
            }
        }
    }
    for label in labels {
        let edge = if let Some(m) = TIER.captures(&label) {
            match m[1].parse::<u64>().unwrap_or(0) {
                2 => 1440,
                n => n * 540,
            }
        } else if let Some(m) = SHORT.captures(&label) {
            m[1].parse::<u64>().unwrap_or(0)
        } else {
            0
        };
        if (1..=65535).contains(&edge) {
            return (
                ((edge * edge) as f64 * aspect).round() as u64,
                format!("{edge}p"),
            );
        }
    }
    (0, String::new())
}
fn bitrate(data: &Value) -> Option<u64> {
    ["bit_rate", "bitRate", "bitrate"]
        .iter()
        .find_map(|k| number(&data[*k]).filter(|n| (1..=2_000_000_000).contains(n)))
}

struct Audio<'a> {
    id: &'a Value,
    rate: u64,
    links: Vec<String>,
}
fn audio_tracks(video: &Value) -> Vec<Audio<'_>> {
    let mut tracks = Vec::new();
    for key in ["bit_rate_audio", "bitRateAudio", "bitRateAudioList"] {
        for item in video[key].as_array().into_iter().flatten() {
            let nested = first(item, &["audio_meta", "audioMeta"]);
            let meta = if nested.is_object() { nested } else { item };
            let address = first(meta, &["play_addr", "playAddr"]);
            let links = cdn(
                if address.is_null() { meta } else { address },
                &[Source::Audio, Source::Mp4],
            );
            if !links.is_empty() {
                tracks.push(Audio {
                    id: first(meta, &["file_id", "fileId"]),
                    rate: bitrate(meta).unwrap_or(0),
                    links,
                });
            }
        }
    }
    tracks
}
fn audio_for(item: &Value, tracks: &[Audio<'_>]) -> Vec<String> {
    let explicit = cdn(
        first(item, &["audio_addr", "audioAddr"]),
        &[Source::Audio, Source::Mp4],
    );
    if !explicit.is_empty() || tracks.is_empty() {
        return explicit;
    }
    let extra = first(item, &["video_extra", "videoExtra"]);
    let decoded = extra
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let audio_id = first(
        decoded.as_ref().unwrap_or(extra),
        &["audio_file_id", "audioFileId"],
    );
    tracks
        .iter()
        .max_by_key(|t| (!audio_id.is_null() && t.id == audio_id, t.rate))
        .map(|t| t.links.clone())
        .unwrap_or_default()
}

pub(super) fn ranked(videos: &[&Value]) -> Vec<Stream> {
    let aspect = videos
        .iter()
        .find_map(|v| exact(v))
        .map_or(16. / 9., |(w, h)| w.max(h) as f64 / w.min(h) as f64);
    let mut streams = Vec::new();
    for &video in videos {
        let tracks = audio_tracks(video);
        let alternatives = RATES
            .iter()
            .flat_map(|k| video[*k].as_array().into_iter().flatten())
            .filter(|v| v.is_object());
        let has_alts = alternatives.clone().next().is_some();
        for item in alternatives.chain(std::iter::once(video)) {
            let fmt = text(item, &["format"]).to_ascii_lowercase();
            if matches!(fmt.as_str(), "hls" | "m3u8" | "webm") {
                continue;
            }
            for &k in PLAY {
                let Some(value) = item.get(k) else { continue };
                let addresses = value
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(value));
                for addr in addresses {
                    // A top-level canvas can describe the upload, not this default encode.
                    let variant = if std::ptr::eq(video, item) && has_alts {
                        &Value::Null
                    } else {
                        item
                    };
                    let (pixels, label) = dimensions(addr, variant, aspect);
                    let rate = bitrate(item).or_else(|| bitrate(addr)).unwrap_or_default();
                    let dash =
                        fmt == "dash" || text(addr, &["format"]).eq_ignore_ascii_case("dash");
                    if !dash {
                        let urls = cdn(addr, &[Source::Mp4]);
                        if !urls.is_empty() {
                            streams.push(Stream {
                                urls,
                                audio: Vec::new(),
                                pixels,
                                label: label.clone(),
                                rate,
                            });
                        }
                    }
                    let urls = cdn(
                        addr,
                        if dash {
                            &[Source::Video, Source::Mp4]
                        } else {
                            &[Source::Video]
                        },
                    );
                    if !urls.is_empty() {
                        let audio = audio_for(item, &tracks);
                        if !audio.is_empty() {
                            streams.push(Stream {
                                urls,
                                audio,
                                pixels,
                                label,
                                rate,
                            });
                        }
                    }
                }
            }
        }
    }
    streams.sort_by_key(|s| Reverse((s.pixels, s.rate, s.audio.is_empty())));
    let mut seen = HashSet::new();
    streams.retain_mut(|s| {
        s.urls.retain(|u| seen.insert(u.clone()));
        !s.urls.is_empty()
    });
    streams
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn quality_by_area_then_bitrate() {
        let a = json!({"width":7680,"height":4320,"play_addr":{"url_list":["https://v.douyinvod.com/default"]},"bit_rate":[
            {"width":1280,"height":720,"bit_rate":8000000,"play_addr":{"url_list":["https://v.douyinvod.com/720"]}},
            {"width":"2160","height":3840,"bit_rate":4000000,"play_addr":{"url_list":["https://v.douyinvod.com/4kslow"]}},
            {"width":2160,"height":"3840","bitRate":6000000,"play_addr":{"url_list":["https://v.douyinvod.com/4k"]}}]});
        let b = json!({"bitRateList":[
            {"gearName":"normal_h265_1080_0","playAddr":[{"src":"https://v.douyinvod.com/1080"}]},
            {"gearName":"normal_2K_0","playAddr":{"urlList":["https://v.douyinvod.com/2k"]}},
            {"resolution":"5020x2400","playAddr":"https://v.douyinvod.com/custom"},
            {"resolution":"8k","playAddr":"https://v.douyinvod.com/8k"}]});
        let s = ranked(&[&a, &b]);
        assert_eq!(
            s.iter().map(|v| v.label.as_str()).collect::<Vec<_>>(),
            [
                "4320p",
                "5020×2400",
                "2160×3840",
                "2160×3840",
                "1440p",
                "1080p",
                "1280×720",
                ""
            ]
        );
        assert!(s[2].urls[0].ends_with("4k"));
    }
    #[test]
    fn rejects_invalid_hosts_and_incomplete_dash() {
        let mut v = json!({"bit_rate":[
        {"format":"dash","width":3840,"height":2160,"play_addr":{"url_list":["https://v.douyinvod.com/media-video-avc1/4k"]},
         "video_extra":"{\"audio_file_id\":\"two\"}"},
        {"play_addr":{"url_list":["https://www.douyin.com/aweme/play/","https://v.douyinvod.com.evil.test/1","https://user@v.douyinvod.com/1","https://v.douyinvod.com/web.m3u8","https://v.douyinvod.com/playwm/1"]}}]});
        assert!(ranked(&[&v]).is_empty());
        v["bit_rate_audio"] = json!([{"audio_meta":{"file_id":"one","bitrate":100000,"url_list":["https://v.douyinvod.com/media-audio-a/a1"]}},{"audio_meta":{"file_id":"two","bitrate":90000,"url_list":{"main_url":"https://v.douyinvod.com/media-audio-b/a2","backup_url":"https://v.douyinvod.com/media-audio-b/b2"}}}]);
        let s = ranked(&[&v]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].audio.len(), 2);
        assert!(s[0].audio[0].ends_with("a2"));
    }
}
