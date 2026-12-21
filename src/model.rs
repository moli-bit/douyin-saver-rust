use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    pub author: String,
    pub avatar_url: String,
    pub location: String,
    pub replies: Vec<Comment>,
    pub text: String,
    pub likes: Option<u64>,
    /// Unix seconds, or zero if the public page provided no timestamp.
    pub created_at: i64,
}

impl Comment {
    pub fn avatar_urls(rows: &[Self]) -> Vec<String> {
        let mut seen = HashSet::new();
        rows.iter()
            .flat_map(|row| std::iter::once(row).chain(&row.replies))
            .map(|row| &row.avatar_url)
            .filter(|url| !url.is_empty() && seen.insert(*url))
            .cloned()
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Social {
    pub likes: Option<u64>,
    pub comments: Option<u64>,
    pub favorites: Option<u64>,
    pub shares: Option<u64>,
    pub avatar_url: String,
    pub avatar: Vec<u8>,
    pub liked: bool,
    pub favorited: bool,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AlbumPage {
    pub name: String,
    pub bytes: u64,
}

impl AlbumPage {
    pub fn motion(&self) -> bool {
        self.name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("mp4"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Task {
    pub id: i64,
    pub work_id: String,
    pub title: String,
    pub author: String,
    pub author_uid: String,
    pub description: String,
    pub url: String,
    pub state: String,
    pub message: String,
    pub finished_at: String,
    pub path: Option<PathBuf>,
    pub bytes: u64,
    pub album: bool,
    pub pages: Vec<AlbumPage>,
    pub bgm_bytes: u64,
    pub resolution: String,
    pub social: Social,
}
