//! YouTube channels and playlists as podcasts for rpodder.
//!
//! - `resolve`: a channel, handle or video address a user pastes becomes the
//!   channel's podcast (yt-dlp reads the channel page); a public playlist
//!   address becomes the playlist's podcast.
//! - `episodes`: the newest uploads, from the Atom feeds, without an audio
//!   URL (`describe.media`), with their length from a flat yt-dlp listing
//!   ([`lengths`](crate::lengths)); videos shorter than the `min_duration`
//!   setting are left out.
//! - `media`: yt-dlp downloads one episode's audio to rpodder's `dest`.
//! - `podcasts` is empty: every podcast comes from `resolve`.
//!
//! yt-dlp and its JavaScript runtime (QuickJS-NG) are pinned in
//! [`tools`](crate::tools) and downloaded into the work dir on first use.

mod atom;
mod cookies;
mod lengths;
mod run;
mod tools;
mod urls;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rpodder_provider_sdk::{
    Config, ConfigField, Describe, FieldKind, Media, MediaRequest, Provider, ProviderEpisode,
    ProviderError, ProviderPodcast,
};
use tokio::sync::OnceCell;

use lengths::{Backoff, LISTING_TIMEOUT, Lengths};

pub use lengths::UNKNOWN_RETRY;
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
/// `min_duration` when it is missing or not a number.
const DEFAULT_MIN_DURATION: u32 = 300;
/// The largest `min_duration` honoured: a day.
const MAX_MIN_DURATION: u32 = 86_400;
/// How long an episode held back for an unknown length passes the `since`
/// filter; after that it waits for a full read.
const HELD_MAX: Duration = Duration::from_secs(48 * 3600);
/// The default of `Options.listing_backoff`.
const LISTING_BACKOFF: Duration = Duration::from_secs(15 * 60);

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
    /// After a failed length listing, no listing before this has passed.
    pub listing_backoff: Duration,
    /// The longest a length listing may take.
    pub listing_timeout: Duration,
    /// How long a video with no length waits before it is asked again.
    pub unknown_retry: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            work_dir: None,
            youtube: SITE.to_owned(),
            github: "https://github.com".to_owned(),
            tools: None,
            listing_backoff: LISTING_BACKOFF,
            listing_timeout: LISTING_TIMEOUT,
            unknown_retry: UNKNOWN_RETRY,
        }
    }
}

pub struct YtDlp {
    options: Options,
    http: reqwest::Client,
    tools: OnceCell<ToolPaths>,
    /// Set once yt-dlp has run here, so `check` starts it once per process.
    probed: OnceCell<()>,
    /// Lengths listed so far.
    lengths: Mutex<Lengths>,
    /// Episodes held back for an unknown length, by video id, with when they
    /// were first held: they pass the `since` filter until their length
    /// comes, so they need not wait for the next full read.
    held: Mutex<HashMap<String, Instant>>,
    /// Set after a failed listing.
    listing_backoff: Mutex<Option<Backoff>>,
}

/// The episodes of the Atom feeds, and the list each one came from.
type Entries = (Vec<ProviderEpisode>, HashMap<String, String>);

/// The state's locks are never held across an await, and a panic while
/// holding one leaves plain data behind.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
            lengths: Mutex::new(Lengths::default()),
            held: Mutex::new(HashMap::new()),
            listing_backoff: Mutex::new(None),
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

    /// A channel's episodes. The channel's uploads playlist is UU + the id
    /// after "UC"; UULF holds its long-form videos and UULV its live streams,
    /// both without Shorts. The channel feed mixes all three, so 15 Shorts
    /// can hide every video.
    async fn channel_entries(&self, channel: &str) -> Result<Entries, ProviderError> {
        let uploads = &channel[2..];
        let long_form = format!("UULF{uploads}");
        let (mut episodes, list) = match self.feed(("playlist_id", &long_form)).await? {
            Some(xml) => (parse_feed(&xml)?, long_form),
            None => match self.feed(("channel_id", channel)).await? {
                Some(xml) => (parse_feed(&xml)?, format!("UU{uploads}")),
                None => return Err(ProviderError::BadRequest("channel not found".into())),
            },
        };
        let mut origin: HashMap<String, String> = episodes
            .iter()
            .map(|e| (e.id.clone(), list.clone()))
            .collect();
        // Past live streams, which many podcasts publish episodes as. A
        // channel without any answers 404; a failure here keeps the videos.
        let lives = format!("UULV{uploads}");
        if let Ok(Some(xml)) = self.feed(("playlist_id", &lives)).await {
            for live in parse_feed(&xml).unwrap_or_default() {
                if !origin.contains_key(&live.id) {
                    origin.insert(live.id.clone(), lives.clone());
                    episodes.push(live);
                }
            }
        }
        Ok((episodes, origin))
    }

    async fn playlist_entries(&self, playlist: &str) -> Result<Entries, ProviderError> {
        let Some(xml) = self.feed(("playlist_id", playlist)).await? else {
            return Err(ProviderError::BadRequest("playlist not found".into()));
        };
        let episodes = parse_feed(&xml)?;
        let origin = episodes
            .iter()
            .map(|e| (e.id.clone(), playlist.to_owned()))
            .collect();
        Ok((episodes, origin))
    }

    /// Lists the lengths of `ask`, unless a recent listing failed. The
    /// failure, when there is one.
    async fn list_lengths(
        &self,
        config: &Config,
        ask: &[(String, String)],
        now: Instant,
    ) -> Option<ProviderError> {
        let waiting = lock(&self.listing_backoff)
            .as_ref()
            .filter(|b| b.active(now))
            .map(Backoff::error);
        if waiting.is_some() {
            return waiting;
        }
        let listed = match self.work_dir() {
            Ok(work) => {
                lengths::listed(
                    self.tools().await,
                    &work,
                    cookies_of(config),
                    &self.options.youtube,
                    self.options.listing_timeout,
                    ask,
                )
                .await
            }
            Err(e) => lengths::Listed {
                error: Some(e),
                ..lengths::Listed::default()
            },
        };
        lock(&self.lengths).store(ask, &listed, now);
        let Some(error) = &listed.error else {
            *lock(&self.listing_backoff) = None;
            return None;
        };
        let backoff = Backoff::new(error, now + self.options.listing_backoff);
        let rebuilt = backoff.error();
        *lock(&self.listing_backoff) = Some(backoff);
        Some(rebuilt)
    }

    /// A public playlist as a podcast. `dump` runs with the admin's cookies,
    /// which can read that account's private and unlisted playlists, and the
    /// podcast rpodder stores is visible to every user of the plugin; so the
    /// playlist must say it is public, and its feed must answer without
    /// cookies.
    async fn resolve_playlist(
        &self,
        config: &Config,
        id: &str,
    ) -> Result<ProviderPodcast, ProviderError> {
        let not_public = || ProviderError::BadRequest("not a public YouTube playlist".into());
        let url = format!("{}/playlist?list={id}", self.options.youtube);
        let args = ["--flat-playlist", "--playlist-end", "1"];
        let json = match self.dump(config, &args, &url, id).await {
            Ok(json) => json,
            Err(ProviderError::BadRequest(_)) => return Err(not_public()),
            Err(e) => return Err(e),
        };
        if json["availability"] != "public" {
            return Err(not_public());
        }
        if self.feed(("playlist_id", id)).await?.is_none() {
            return Err(not_public());
        }
        playlist_podcast(&json)
            .ok_or_else(|| ProviderError::BadRequest("not a YouTube playlist".into()))
    }
}

/// The minimum length in whole seconds: the setting floored and clamped to
/// 0..=86 400; 300 when missing or not a finite number (rpodder replaces
/// invalid values with the default before they reach the plugin).
fn min_duration(config: &Config) -> u32 {
    match config.f64("min_duration") {
        // `as` from a clamped, floored f64 is exact.
        Some(v) if v.is_finite() => v.floor().clamp(0.0, f64::from(MAX_MIN_DURATION)) as u32,
        _ => DEFAULT_MIN_DURATION,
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

/// The podcast of a playlist, from yt-dlp's flat JSON for it.
fn playlist_podcast(json: &serde_json::Value) -> Option<ProviderPodcast> {
    let id = json["id"].as_str().filter(|id| urls::is_playlist_id(id))?;
    let title = json["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())?
        .to_owned();
    let author = ["channel", "uploader"]
        .iter()
        .filter_map(|key| json[*key].as_str())
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(str::to_owned);
    Some(ProviderPodcast {
        id: id.to_owned(),
        title,
        author,
        description: json["description"].as_str().unwrap_or_default().to_owned(),
        image: avatar(&json["thumbnails"]),
        link: Some(format!("{SITE}/playlist?list={id}")),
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
            config_version: 2,
            config: vec![
                ConfigField {
                    key: "cookies".to_owned(),
                    label: "Cookies (cookies.txt)".to_owned(),
                    kind: FieldKind::Secret,
                    multiline: true,
                    help: Some(
                        "A cookies.txt in Netscape format, exported from a private window \
                         signed in to a separate YouTube account. YouTube asks most servers to \
                         sign in; without cookies downloads fail. How to export them: \
                         https://github.com/thekoma/rpodder-provider-ytdlp#getting-the-cookies"
                            .to_owned(),
                    ),
                    ..ConfigField::default()
                },
                ConfigField {
                    key: "min_duration".to_owned(),
                    label: "Minimum length (seconds)".to_owned(),
                    kind: FieldKind::Number,
                    default: Some(serde_json::json!(DEFAULT_MIN_DURATION)),
                    help: Some(
                        "Videos shorter than this are left out of every YouTube podcast, \
                         playlists included: clips, trailers, promos. 0 keeps every video. \
                         Above 0, a video whose length YouTube does not give yet (a stream \
                         still live) waits until it does. Values above 86400 count as 86400."
                            .to_owned(),
                    ),
                    ..ConfigField::default()
                },
            ],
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
        config: &Config,
        podcast: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<ProviderEpisode>, ProviderError> {
        let (mut episodes, origin) = if urls::is_channel_id(podcast) {
            self.channel_entries(podcast).await?
        } else if urls::is_playlist_id(podcast) {
            self.playlist_entries(podcast).await?
        } else {
            return Err(ProviderError::BadRequest(
                "not a YouTube channel or playlist id".into(),
            ));
        };
        let min = min_duration(config);
        let now = Instant::now();
        {
            let mut held = lock(&self.held);
            if min == 0 {
                held.clear();
            } else {
                held.retain(|_, at| now.saturating_duration_since(*at) < HELD_MAX);
            }
            if let Some(since) = since {
                episodes
                    .retain(|e| e.released.is_none_or(|r| r >= since) || held.contains_key(&e.id));
            }
        }
        let pairs: Vec<(String, String)> = episodes
            .iter()
            .filter_map(|e| origin.get(&e.id).map(|list| (e.id.clone(), list.clone())))
            .collect();
        let ask = lock(&self.lengths).missing(&pairs, now, self.options.unknown_retry);
        if !ask.is_empty()
            && let Some(failure) = self.list_lengths(config, &ask, now).await
            && min > 0
        {
            // rpodder stores nothing, keeps `since` and reads the podcast
            // again when due. With 0, episodes go on without a length.
            return Err(failure);
        }
        {
            let known = lock(&self.lengths);
            for episode in &mut episodes {
                episode.duration = known.get(&episode.id).map(i64::from);
            }
        }
        if min > 0 {
            let mut held = lock(&self.held);
            episodes.retain(|e| match e.duration {
                Some(seconds) => {
                    held.remove(&e.id);
                    seconds >= i64::from(min)
                }
                None => {
                    held.entry(e.id.clone()).or_insert(now);
                    false
                }
            });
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
            ProviderError::BadRequest("not a YouTube channel, playlist or video address".into())
        })?;
        let youtube = &self.options.youtube;
        let (page, item) = match target {
            urls::Target::Channel(id) => (format!("{youtube}/channel/{id}/videos"), id),
            urls::Target::Page(path) => (format!("{youtube}/{path}/videos"), path),
            urls::Target::Video(video) => {
                let id = self.channel_of_video(config, &video).await?;
                (format!("{youtube}/channel/{id}/videos"), id)
            }
            urls::Target::Playlist(id) => return self.resolve_playlist(config, &id).await,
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

    fn config_of(value: serde_json::Value) -> Config {
        let mut map = serde_json::Map::new();
        map.insert("min_duration".into(), value);
        Config(map)
    }

    #[test]
    fn minimum_length_setting() {
        assert_eq!(min_duration(&Config(serde_json::Map::new())), 300);
        for (value, want) in [
            (json!(0), 0),
            (json!(-5), 0),
            (json!(12.7), 12),
            (json!(1e9), 86_400),
            (json!("60"), 300),
        ] {
            assert_eq!(min_duration(&config_of(value.clone())), want, "{value}");
        }
    }

    #[test]
    fn a_playlist_from_ytdlp_json() {
        let json = json!({
            "id": "PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4",
            "title": " Lex Fridman Podcast ",
            "description": "Conversations.",
            "availability": "public",
            "channel": "",
            "uploader": "Lex Fridman",
            "thumbnails": [
                {"url": "https://i9.ytimg.com/pl_c/x/studio_square_thumbnail.jpg?sqp=a", "width": 240, "height": 240, "id": "0"},
                {"url": "https://i9.ytimg.com/pl_c/x/studio_square_thumbnail.jpg?sqp=c", "width": 720, "height": 720, "id": "2"},
                {"url": "https://i9.ytimg.com/pl_c/x/studio_square_thumbnail.jpg?sqp=b", "width": 480, "height": 480, "id": "1"}
            ]
        });
        let podcast = playlist_podcast(&json).unwrap();
        assert_eq!(podcast.id, "PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4");
        assert_eq!(podcast.title, "Lex Fridman Podcast");
        assert_eq!(podcast.author.as_deref(), Some("Lex Fridman"));
        assert_eq!(podcast.description, "Conversations.");
        assert!(podcast.image.as_deref().unwrap().ends_with("sqp=c"));
        assert_eq!(
            podcast.link.as_deref(),
            Some("https://www.youtube.com/playlist?list=PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4")
        );
        assert!(playlist_podcast(&json!({"id": "UULFx", "title": "uploads"})).is_none());
        let bare =
            playlist_podcast(&json!({"id": "PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4", "title": "t"}))
                .unwrap();
        assert_eq!(bare.image, None);
        assert_eq!(bare.author, None);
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
