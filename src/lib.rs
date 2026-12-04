//! YouTube channels as podcasts for rpodder.
//!
//! - `resolve`: a channel, handle or video address a user pastes becomes the
//!   channel's podcast (yt-dlp reads the channel page).
//! - `episodes`: the channel's newest uploads, from its Atom feed, without an
//!   audio URL (`describe.media`).
//! - `media`: yt-dlp downloads one episode's audio to rpodder's `dest`.
//! - `podcasts` is empty: every podcast comes from `resolve`.
//!
//! yt-dlp and its JavaScript runtime (QuickJS-NG) are pinned in
//! [`tools`](crate::tools) and downloaded into the work dir on first use.

mod atom;
mod cookies;
mod run;
mod tools;
mod urls;

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rpodder_provider_sdk::{
    Config, ConfigField, Describe, FieldKind, Media, MediaRequest, Provider, ProviderEpisode,
    ProviderError, ProviderPodcast,
};
use tokio::sync::OnceCell;

pub use tools::{ToolPaths, YT_DLP_VERSION};
pub use urls::SOURCES;

/// The plugin id.
pub const ID: &str = "ytdlp";

const USER_AGENT: &str = concat!(
    "rpodder-provider-ytdlp/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/thekoma/rpodder-provider-ytdlp)"
);
const FEED_TIMEOUT: Duration = Duration::from_secs(20);
/// Prefer YouTube's m4a (AAC), which every podcast app plays.
const AUDIO_FORMAT: &str = "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio";
/// Websites in the data rpodder stores.
const SITE: &str = "https://www.youtube.com";

/// Where the plugin reaches things. The defaults are the real services;
/// tests point them elsewhere.
#[derive(Clone, Debug)]
pub struct Options {
    /// Tools, yt-dlp's cache and the cookies file go here; the process's
    /// working directory (rpodder's work dir for the plugin) when None.
    pub work_dir: Option<PathBuf>,
    /// The Atom feeds and the pages yt-dlp reads.
    pub youtube: String,
    /// Release downloads of the pinned tools.
    pub github: String,
    /// Use these programs instead of the pinned downloads.
    pub tools: Option<ToolPaths>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            work_dir: None,
            youtube: SITE.to_owned(),
            github: "https://github.com".to_owned(),
            tools: None,
        }
    }
}

pub struct YtDlp {
    options: Options,
    http: reqwest::Client,
    tools: OnceCell<ToolPaths>,
    /// Set once yt-dlp has run here, so `check` starts it once per process.
    probed: OnceCell<()>,
}

impl Default for YtDlp {
    fn default() -> Self {
        Self::new()
    }
}

impl YtDlp {
    pub fn new() -> Self {
        Self::with_options(Options::default())
    }

    pub fn with_options(options: Options) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .expect("an HTTP client with default settings");
        Self {
            options,
            http,
            tools: OnceCell::new(),
            probed: OnceCell::new(),
        }
    }

    fn work_dir(&self) -> Result<PathBuf, ProviderError> {
        match &self.options.work_dir {
            Some(dir) => Ok(dir.clone()),
            None => std::env::current_dir().map_err(|e| {
                ProviderError::Internal(format!("no working directory: {}", e.kind()))
            }),
        }
    }

    /// The programs, installed once per process.
    async fn tools(&self) -> Result<&ToolPaths, ProviderError> {
        self.tools.get_or_try_init(|| self.install()).await
    }

    async fn install(&self) -> Result<ToolPaths, ProviderError> {
        if let Some(paths) = &self.options.tools {
            return Ok(paths.clone());
        }
        let work = self.work_dir()?;
        let bin = work.join("bin");
        let arch = std::env::consts::ARCH;
        let (yt_dlp, qjs) = tools::pinned(arch)
            .ok_or_else(|| ProviderError::Internal(format!("no yt-dlp build for {arch}")))?;
        tools::sweep(&work).await;
        Ok(ToolPaths {
            yt_dlp: tools::install(&self.http, &self.options.github, &yt_dlp, &bin).await?,
            qjs: tools::install(&self.http, &self.options.github, &qjs, &bin).await?,
        })
    }

    /// Runs `yt-dlp --version`. Only `check` calls it, in the long-lived
    /// process: media and resolve run in fresh processes, and every start
    /// unpacks yt-dlp's one-file build again.
    async fn probe(&self) -> Result<(), ProviderError> {
        let tools = self.tools().await?;
        let ran = run::yt_dlp(tools, &self.work_dir()?, None, &["--version".to_owned()]).await?;
        if !ran.ok() {
            return Err(ProviderError::Internal(format!(
                "yt-dlp does not run on this host (exit {:?})",
                ran.code
            )));
        }
        eprintln!("ytdlp: yt-dlp {} runs", ran.stdout.trim());
        Ok(())
    }

    /// The Atom feed for one query (`channel_id` or `playlist_id`); `None`
    /// when YouTube answers 404.
    async fn feed(&self, query: (&str, &str)) -> Result<Option<String>, ProviderError> {
        let resp = self
            .http
            .get(format!("{}/feeds/videos.xml", self.options.youtube))
            .query(&[query])
            .timeout(FEED_TIMEOUT)
            .send()
            .await
            .map_err(|e| ProviderError::Internal(feed_reason(&e)))?;
        match resp.status().as_u16() {
            200..=299 => {}
            404 => return Ok(None),
            429 => return Err(ProviderError::Limited("YouTube feed: HTTP 429".into())),
            403 => return Err(ProviderError::Blocked("YouTube feed: HTTP 403".into())),
            code => {
                return Err(ProviderError::Internal(format!(
                    "YouTube feed: HTTP {code}"
                )));
            }
        }
        resp.text()
            .await
            .map(Some)
            .map_err(|e| ProviderError::Internal(feed_reason(&e)))
    }

    /// yt-dlp's JSON for `url`, after `args`.
    async fn dump(
        &self,
        config: &Config,
        args: &[&str],
        url: &str,
        item: &str,
    ) -> Result<serde_json::Value, ProviderError> {
        let tools = self.tools().await?;
        let work = self.work_dir()?;
        let mut all: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        all.extend(["-J".to_owned(), "--".to_owned(), url.to_owned()]);
        let cookies = cookies_of(config);
        let ran = run::yt_dlp(tools, &work, cookies, &all).await?;
        if !ran.ok() {
            return Err(run::failure(&ran, cookies.is_some(), "resolve", item));
        }
        serde_json::from_str(ran.stdout.trim())
            .map_err(|_| ProviderError::Internal("yt-dlp printed no JSON".into()))
    }

    /// The channel of a video.
    async fn channel_of_video(
        &self,
        config: &Config,
        video: &str,
    ) -> Result<String, ProviderError> {
        let url = format!("{}/watch?v={video}", self.options.youtube);
        let args = [
            "--no-playlist",
            "--skip-download",
            "--ignore-no-formats-error",
        ];
        let json = self.dump(config, &args, &url, video).await?;
        json["channel_id"]
            .as_str()
            .filter(|id| urls::is_channel_id(id))
            .map(str::to_owned)
            .ok_or_else(|| ProviderError::BadRequest("the video has no channel".into()))
    }
}

/// The pasted cookies, None when the field is empty.
fn cookies_of(config: &Config) -> Option<&str> {
    config
        .str("cookies")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The podcast of a channel, from yt-dlp's JSON for its videos tab.
fn channel_podcast(json: &serde_json::Value) -> Option<ProviderPodcast> {
    let id = json["channel_id"]
        .as_str()
        .or_else(|| json["id"].as_str())
        .filter(|id| urls::is_channel_id(id))?;
    let title = ["channel", "uploader", "title"]
        .iter()
        .filter_map(|key| json[*key].as_str())
        .map(|t| t.trim().trim_end_matches(" - Videos").trim())
        .find(|t| !t.is_empty())?
        .to_owned();
    Some(ProviderPodcast {
        id: id.to_owned(),
        author: Some(title.clone()),
        title,
        description: json["description"].as_str().unwrap_or_default().to_owned(),
        image: avatar(&json["thumbnails"]),
        link: Some(format!("{SITE}/channel/{id}")),
        language: None,
    })
}

/// The channel's avatar: `avatar_uncropped`, else the largest square image.
fn avatar(thumbnails: &serde_json::Value) -> Option<String> {
    let list = thumbnails.as_array()?;
    let https =
        |t: &&serde_json::Value| t["url"].as_str().is_some_and(|u| u.starts_with("https://"));
    let pick = list
        .iter()
        .filter(https)
        .find(|t| t["id"] == "avatar_uncropped")
        .or_else(|| {
            list.iter()
                .filter(https)
                .filter(|t| t["width"].is_u64() && t["width"] == t["height"])
                .max_by_key(|t| t["width"].as_u64())
        })?;
    pick["url"].as_str().map(str::to_owned)
}

fn parse_feed(xml: &str) -> Result<Vec<ProviderEpisode>, ProviderError> {
    atom::parse(xml).map_err(|e| ProviderError::Internal(format!("YouTube feed: {e}")))
}

/// The MIME type of the extension yt-dlp wrote.
fn mime_of(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "m4a" | "mp4" => atom::MIME,
        "webm" => "audio/webm",
        "mp3" => "audio/mpeg",
        "opus" | "ogg" | "oga" => "audio/ogg",
        "aac" => "audio/aac",
        _ => return None,
    })
}

/// `dest` as a yt-dlp output template: `%` doubled.
fn template(dest: &Path) -> String {
    dest.display().to_string().replace('%', "%%")
}

fn media_args(request: &MediaRequest, url: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--no-playlist",
        "--no-part",
        "--no-mtime",
        "--fixup",
        "never",
        "-f",
        AUDIO_FORMAT,
        "--print",
        "after_move:%(ext)s",
        "-o",
    ]
    .iter()
    .map(|a| (*a).to_owned())
    .collect();
    args.push(template(&request.dest));
    if let Some(rate) = request.max_rate {
        args.extend(["--limit-rate".to_owned(), rate.to_string()]);
    }
    if let Some(max) = request.max_bytes {
        args.extend(["--max-filesize".to_owned(), max.to_string()]);
    }
    args.extend(["--".to_owned(), url.to_owned()]);
    args
}

#[async_trait]
impl Provider for YtDlp {
    fn describe(&self) -> Describe {
        Describe {
            id: ID.to_owned(),
            name: "YouTube".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            config_version: 1,
            config: vec![ConfigField {
                key: "cookies".to_owned(),
                label: "Cookies (cookies.txt)".to_owned(),
                kind: FieldKind::Secret,
                multiline: true,
                help: Some(
                    "A cookies.txt in Netscape format, exported from a browser signed in to \
                     YouTube (a separate account is best). YouTube asks most servers to sign \
                     in; without cookies downloads fail."
                        .to_owned(),
                ),
                ..ConfigField::default()
            }],
            media: true,
            sources: SOURCES.iter().map(|s| (*s).to_owned()).collect(),
            ..Describe::default()
        }
    }

    async fn check(&self, config: &Config) -> Result<(), ProviderError> {
        if let Some(why) = cookies_of(config).and_then(cookies::problem) {
            return Err(ProviderError::Auth(why));
        }
        self.probed
            .get_or_try_init(|| self.probe())
            .await
            .map(|_| ())
    }

    async fn podcasts(&self, _config: &Config) -> Result<Vec<ProviderPodcast>, ProviderError> {
        Ok(Vec::new())
    }

    async fn episodes(
        &self,
        _config: &Config,
        podcast: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<ProviderEpisode>, ProviderError> {
        if !urls::is_channel_id(podcast) {
            return Err(ProviderError::BadRequest("not a YouTube channel id".into()));
        }
        // The channel's uploads playlist is UU + the id after "UC"; UULF holds
        // its long-form videos and UULV its live streams, both without Shorts.
        // The channel feed mixes all three, so 15 Shorts can hide every video.
        let uploads = &podcast[2..];
        let mut episodes = match self
            .feed(("playlist_id", &format!("UULF{uploads}")))
            .await?
        {
            Some(xml) => parse_feed(&xml)?,
            None => match self.feed(("channel_id", podcast)).await? {
                Some(xml) => parse_feed(&xml)?,
                None => return Err(ProviderError::BadRequest("channel not found".into())),
            },
        };
        // Past live streams, which many podcasts publish episodes as. A
        // channel without any answers 404; a failure here keeps the videos.
        if let Ok(Some(xml)) = self.feed(("playlist_id", &format!("UULV{uploads}"))).await {
            for live in parse_feed(&xml).unwrap_or_default() {
                if !episodes.iter().any(|e| e.id == live.id) {
                    episodes.push(live);
                }
            }
        }
        if let Some(since) = since {
            episodes.retain(|e| e.released.is_none_or(|r| r >= since));
        }
        // Newest first; undated ones (None) last.
        episodes.sort_by_key(|e| std::cmp::Reverse(e.released));
        Ok(episodes)
    }

    async fn media(&self, config: &Config, request: &MediaRequest) -> Result<Media, ProviderError> {
        let video = request.episode.as_str();
        if !urls::is_video_id(video) {
            return Err(ProviderError::BadRequest("not a YouTube video id".into()));
        }
        let tools = self.tools().await?;
        let work = self.work_dir()?;
        let url = format!("{}/watch?v={video}", self.options.youtube);
        let cookies = cookies_of(config);
        let ran = run::yt_dlp(tools, &work, cookies, &media_args(request, &url)).await?;
        if !ran.ok() {
            return Err(run::failure(&ran, cookies.is_some(), "media", video));
        }
        let size = match tokio::fs::metadata(&request.dest).await {
            Ok(meta) => meta.len(),
            // With --print, yt-dlp skips a format over --max-filesize
            // silently: exit 0 and no file.
            Err(_) if request.max_bytes.is_some() => {
                return Err(ProviderError::BadRequest("too large".into()));
            }
            Err(_) => return Err(ProviderError::Internal("yt-dlp wrote no file".into())),
        };
        if size == 0 {
            return Err(ProviderError::Internal("yt-dlp wrote an empty file".into()));
        }
        if request.max_bytes.is_some_and(|max| size > max) {
            return Err(ProviderError::BadRequest("too large".into()));
        }
        let ext = ran
            .stdout
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("");
        let mime = mime_of(ext).ok_or_else(|| {
            ProviderError::Internal(format!("yt-dlp wrote an unexpected format ({ext})"))
        })?;
        Ok(Media::File {
            mime: mime.to_owned(),
            size,
        })
    }

    async fn resolve(&self, config: &Config, url: &str) -> Result<ProviderPodcast, ProviderError> {
        let target = urls::parse(url).ok_or_else(|| {
            ProviderError::BadRequest("not a YouTube channel or video address".into())
        })?;
        let youtube = &self.options.youtube;
        let (page, item) = match target {
            urls::Target::Channel(id) => (format!("{youtube}/channel/{id}/videos"), id),
            urls::Target::Page(path) => (format!("{youtube}/{path}/videos"), path),
            urls::Target::Video(video) => {
                let id = self.channel_of_video(config, &video).await?;
                (format!("{youtube}/channel/{id}/videos"), id)
            }
        };
        let args = ["--flat-playlist", "--playlist-end", "1"];
        let json = self.dump(config, &args, &page, &item).await?;
        channel_podcast(&json)
            .ok_or_else(|| ProviderError::BadRequest("not a YouTube channel".into()))
    }
}

/// reqwest's own text holds the URL; this never does.
fn feed_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "YouTube feed: timed out".into()
    } else if e.is_connect() {
        "YouTube feed: cannot connect".into()
    } else {
        "YouTube feed: network error".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_channel_from_ytdlp_json() {
        let json = json!({
            "id": "UC_x5XG1OV2P6uZZ5FSM9Ttw",
            "channel_id": "UC_x5XG1OV2P6uZZ5FSM9Ttw",
            "title": "Google for Developers - Videos",
            "channel": "Google for Developers",
            "description": "Subscribe!",
            "thumbnails": [
                {"url": "https://yt3.example/banner", "id": "banner_uncropped", "width": 2560, "height": 424},
                {"url": "https://yt3.example/a900", "width": 900, "height": 900},
                {"url": "https://yt3.example/avatar", "id": "avatar_uncropped"}
            ]
        });
        let podcast = channel_podcast(&json).unwrap();
        assert_eq!(podcast.id, "UC_x5XG1OV2P6uZZ5FSM9Ttw");
        assert_eq!(podcast.title, "Google for Developers");
        assert_eq!(podcast.author.as_deref(), Some("Google for Developers"));
        assert_eq!(podcast.description, "Subscribe!");
        assert_eq!(podcast.image.as_deref(), Some("https://yt3.example/avatar"));
        assert_eq!(
            podcast.link.as_deref(),
            Some("https://www.youtube.com/channel/UC_x5XG1OV2P6uZZ5FSM9Ttw")
        );

        let square = json!({"thumbnails": [
            {"url": "https://yt3.example/88", "width": 88, "height": 88},
            {"url": "https://yt3.example/900", "width": 900, "height": 900},
            {"url": "http://insecure.example/2000", "width": 2000, "height": 2000}
        ]});
        assert_eq!(
            avatar(&square["thumbnails"]).as_deref(),
            Some("https://yt3.example/900")
        );
        assert!(channel_podcast(&json!({"id": "PL123", "title": "a playlist"})).is_none());
    }

    #[test]
    fn media_arguments() {
        let request = MediaRequest {
            podcast: "UC_x5XG1OV2P6uZZ5FSM9Ttw".into(),
            episode: "jNQXAC9IVRw".into(),
            dest: PathBuf::from("/cache/tmp/dl-50%"),
            max_bytes: Some(1000),
            max_rate: Some(2048),
        };
        let args = media_args(&request, "https://www.youtube.com/watch?v=jNQXAC9IVRw");
        let joined = args.join(" ");
        assert!(joined.contains("-o /cache/tmp/dl-50%% "), "{joined}");
        assert!(joined.contains("--limit-rate 2048"), "{joined}");
        assert!(joined.contains("--max-filesize 1000"), "{joined}");
        assert!(
            joined.ends_with("-- https://www.youtube.com/watch?v=jNQXAC9IVRw"),
            "{joined}"
        );
        assert_eq!(mime_of("m4a"), Some("audio/mp4"));
        assert_eq!(mime_of("mkv"), None);
    }
}
