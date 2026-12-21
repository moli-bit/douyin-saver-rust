//! Resolve published Douyin works in a temporary browser and stage media safely.
use crate::model::Social;
use anyhow::{ensure, Context, Result};
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

mod animation;
mod browser;
mod detail;
mod links;
mod transfer;
mod variants;

pub use browser::{comment_page, comments, CommentPage};
pub use links::{extract_url, identify};
pub use transfer::{fetch_image, save, save_bgm};

#[derive(Debug)]
pub struct Info {
    pub id: String,
    pub author: String,
    pub author_uid: String,
    pub title: String,
    pub description: String,
    pub cover_url: String,
    pub social: Social,
    referer: String,
    user_agent: String,
    streams: Vec<variants::Stream>,
    slides: Vec<detail::Slide>,
    music: Option<detail::Music>,
}

impl Info {
    pub fn has_bgm(&self) -> bool {
        self.music.is_some()
    }
}

pub fn resolve(id: &str, kind: &str, cancel: &AtomicBool) -> Result<Info> {
    browser::load(id, kind, cancel, false)
}

pub fn resolve_social(id: &str, cancel: &AtomicBool) -> Result<Social> {
    resolve_social_for(id, false, cancel)
}

pub fn resolve_social_for(id: &str, album: bool, cancel: &AtomicBool) -> Result<Social> {
    let kind = if album { "note" } else { "video" };
    Ok(browser::load(id, kind, cancel, true)?.social)
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "已取消");
    Ok(())
}

fn client(timeout: u64) -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(timeout))
        .build()
        .context("无法初始化网络连接")
}

fn first<'a>(obj: &'a Value, fields: &[&str]) -> &'a Value {
    fields
        .iter()
        .find_map(|key| {
            obj.get(*key)
                .filter(|v| !v.is_null() && **v != "$undefined")
        })
        .unwrap_or(&Value::Null)
}

fn text<'a>(obj: &'a Value, fields: &[&str]) -> &'a str {
    fields
        .iter()
        .find_map(|key| {
            obj[*key]
                .as_str()
                .filter(|s| !s.trim().is_empty() && *s != "$undefined")
        })
        .unwrap_or_default()
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let raw = value.as_str()?.trim();
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse().ok()
    })
}
