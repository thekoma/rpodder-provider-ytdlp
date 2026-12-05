//! The provider as rpodder sees it, with a fake yt-dlp (a shell script that
//! records its arguments) and a mock YouTube for the Atom feed.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use rpodder_provider_sdk::{
    Config, FieldKind, Media, MediaRequest, Provider, ProviderError, validate_describe,
};
use rpodder_provider_ytdlp::{Options, ToolPaths, UNKNOWN_RETRY, YtDlp};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CHANNEL: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
const VIDEO: &str = "jNQXAC9IVRw";
const COOKIES: &str = ".youtube.com\tTRUE\t/\tTRUE\t1800000000\tSID\tsecret-value";
const PLAYLIST: &str = "PLtest0000000000000000000000000000";
/// The argument only a length listing carries.
const FORMAT: &str = "%(playlist_id)s %(id)s %(duration)s";

/// Records "$@" to args.txt (one per line) and the cookies file's mode and
/// text, then acts on the `mode` file in its working directory. A length
/// listing prints `lengths.txt` (after `lengths-sleep` seconds) and exits
/// with `lengths-exit` (printing `lengths-stderr`); a playlist's `-J` prints
/// `playlist.json`, or `playlist-stderr` and exit 1.
const FAKE: &str = r#"#!/bin/sh
printf '%s\n' "$@" >> args.txt
prev=""; out=""; cookies=""
for a in "$@"; do
  case "$prev" in -o) out="$a";; --cookies) cookies="$a";; esac
  prev="$a"
done
mkdir -p "$TMPDIR/_MEI1" && touch "$TMPDIR/_MEI1/x" && echo "$TMPDIR" > tmpdir.txt
if [ -n "$cookies" ]; then
  stat -c %a "$cookies" > cookies-mode.txt
  cat "$cookies" > cookies-seen.txt
  echo "$cookies" > cookies-path.txt
fi
case "$(cat mode 2>/dev/null)" in
  bot) echo "ERROR: [youtube] jNQXAC9IVRw: Sign in to confirm you’re not a bot. See https://github.com/yt-dlp/yt-dlp/wiki/FAQ" >&2; exit 1 ;;
  big) exit 0 ;;
esac
case " $* " in
  *" --flat-playlist "*" --print "*)
    if [ -f lengths-sleep ]; then sleep "$(cat lengths-sleep)"; fi
    cat lengths.txt 2>/dev/null
    if [ -f lengths-exit ]; then
      if [ -f lengths-stderr ]; then cat lengths-stderr >&2; fi
      exit "$(cat lengths-exit)"
    fi
    exit 0 ;;
  *" -J "*"/playlist?list="*)
    if [ -f playlist-stderr ]; then cat playlist-stderr >&2; exit 1; fi
    cat playlist.json; exit 0 ;;
esac
case " $* " in
  *" --flat-playlist "*) cat channel.json ;;
  *" -J "*) echo '{"id":"jNQXAC9IVRw","channel_id":"UC_x5XG1OV2P6uZZ5FSM9Ttw"}' ;;
  *" -o "*) printf 'RIFF fake m4a' > "$out"; echo m4a ;;
esac
"#;

struct Fixture {
    dir: tempfile::TempDir,
    plugin: YtDlp,
}

impl Fixture {
    fn new(youtube: &str) -> Self {
        Self::with_options(youtube, |_| {})
    }

    /// Lengths are asked again at once and a failed listing does not wait,
    /// unless `edit` says otherwise.
    fn with_options(youtube: &str, edit: impl FnOnce(&mut Options)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("yt-dlp");
        std::fs::write(&fake, FAKE).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            dir.path().join("channel.json"),
            json!({
                "id": CHANNEL, "channel_id": CHANNEL, "channel": "Google for Developers",
                "description": "Subscribe!",
                "thumbnails": [{"url": "https://yt3.example/avatar", "id": "avatar_uncropped"}]
            })
            .to_string(),
        )
        .unwrap();
        let mut options = Options {
            work_dir: Some(dir.path().to_path_buf()),
            youtube: youtube.to_owned(),
            tools: Some(ToolPaths {
                yt_dlp: fake,
                qjs: PathBuf::from("/opt/qjs"),
            }),
            listing_backoff: Duration::ZERO,
            unknown_retry: Duration::ZERO,
            ..Options::default()
        };
        edit(&mut options);
        let plugin = YtDlp::with_options(options);
        Self { dir, plugin }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Work-dir entries a yt-dlp run must not leave behind.
    fn leftovers(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.path())
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with(".run-") || n.starts_with("_MEI"))
            .collect()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn mode(&self, mode: &str) {
        self.write("mode", mode);
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.path(name)).unwrap();
    }

    /// `lengths.txt` from (list, video id, duration) lines.
    fn lengths(&self, lines: &[(&str, &str, &str)]) {
        let text: String = lines
            .iter()
            .map(|(list, id, duration)| format!("{list} {id} {duration}\n"))
            .collect();
        self.write("lengths.txt", &text);
    }

    fn request(&self, max_bytes: Option<u64>) -> MediaRequest {
        MediaRequest {
            podcast: CHANNEL.into(),
            episode: VIDEO.into(),
            dest: self.path("dl-1"),
            max_bytes,
            max_rate: Some(2048),
        }
    }
}

fn config(cookies: Option<&str>) -> Config {
    config_with(cookies, None)
}

/// No `min_duration` key means the 300 default.
fn config_with(cookies: Option<&str>, min_duration: Option<f64>) -> Config {
    let mut map = serde_json::Map::new();
    if let Some(text) = cookies {
        map.insert("cookies".into(), json!(text));
    }
    if let Some(m) = min_duration {
        map.insert("min_duration".into(), json!(m));
    }
    Config(map)
}

fn uulf() -> String {
    format!("UULF{}", &CHANNEL[2..])
}

fn uulv() -> String {
    format!("UULV{}", &CHANNEL[2..])
}

/// How many length listings yt-dlp ran.
fn listing_runs(fx: &Fixture) -> usize {
    args(fx).iter().filter(|a| *a == FORMAT).count()
}

/// The playlist URLs the last listing asked for.
fn last_listing_urls(fx: &Fixture, server: &str) -> Vec<String> {
    let args = args(fx);
    let start = args
        .iter()
        .rposition(|a| a == FORMAT)
        .expect("a listing ran");
    let prefix = format!("{server}/playlist?list=");
    args[start..]
        .iter()
        .filter(|a| a.starts_with(&prefix))
        .cloned()
        .collect()
}

fn ids(episodes: &[rpodder_provider_sdk::ProviderEpisode]) -> Vec<&str> {
    episodes.iter().map(|e| e.id.as_str()).collect()
}

/// The channel's long-form and live playlists on a mock YouTube.
async fn channel_server() -> MockServer {
    let server = MockServer::start().await;
    for (playlist, fixture) in [
        (uulf(), include_str!("fixtures/channel.xml")),
        (uulv(), include_str!("fixtures/lives.xml")),
    ] {
        Mock::given(method("GET"))
            .and(path("/feeds/videos.xml"))
            .and(query_param("playlist_id", playlist.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string(fixture))
            .mount(&server)
            .await;
    }
    server
}

/// A mock YouTube with the test playlist's feed.
async fn playlist_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feeds/videos.xml"))
        .and(query_param("playlist_id", PLAYLIST))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(include_str!("fixtures/playlist.xml")),
        )
        .mount(&server)
        .await;
    server
}

/// The fact 4 shape of the design doc, from a real run.
fn playlist_json(id: &str) -> serde_json::Value {
    let thumb = |q: &str, size: u64, n: &str| {
        json!({
            "url": format!("https://i9.ytimg.com/pl_c/{id}/studio_square_thumbnail.jpg?sqp={q}"),
            "height": size, "width": size, "id": n, "resolution": format!("{size}x{size}")
        })
    };
    json!({
        "_type": "playlist", "id": id, "title": "Lex Fridman Podcast",
        "description": "Conversations about AI, science and history.", "availability": "public",
        "channel": "Lex Fridman", "channel_id": "UCSHZKyawb77ixDdsGog4iWA", "uploader": "Lex Fridman",
        "thumbnails": [thumb("a", 240, "0"), thumb("b", 480, "1"), thumb("c", 720, "2")],
        "entries": []
    })
}

fn args(fx: &Fixture) -> Vec<String> {
    fx.read("args.txt").lines().map(str::to_owned).collect()
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|w| w[0] == flag && w[1] == value)
}

#[test]
fn describe_is_valid_and_media_with_sources() {
    let d = YtDlp::new().describe();
    assert_eq!(validate_describe(&d), Ok(()));
    assert_eq!(d.id, "ytdlp");
    assert_eq!(d.name, "YouTube");
    assert!(d.media);
    assert_eq!(
        d.sources,
        [
            "youtube.com",
            "www.youtube.com",
            "m.youtube.com",
            "youtu.be"
        ]
    );
    assert_eq!(d.config_version, 2);
    let keys: Vec<&str> = d.config.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["cookies", "min_duration"]);
    let cookies = &d.config[0];
    assert_eq!(
        (cookies.key.as_str(), cookies.kind),
        ("cookies", FieldKind::Secret)
    );
    assert!(cookies.multiline && !cookies.required);
    assert!(
        cookies
            .help
            .as_deref()
            .unwrap()
            .ends_with("https://github.com/thekoma/rpodder-provider-ytdlp#getting-the-cookies")
    );
    let min = &d.config[1];
    assert_eq!(min.kind, FieldKind::Number);
    assert_eq!(min.default, Some(json!(300)));
    assert!(!min.required);
}

#[tokio::test]
async fn media_writes_the_file_with_cookies_in_a_private_file() {
    let fx = Fixture::new("https://www.youtube.com");
    let request = fx.request(Some(1_000_000));
    let media = fx
        .plugin
        .media(&config(Some(COOKIES)), &request)
        .await
        .unwrap();
    assert_eq!(
        media,
        Media::File {
            mime: "audio/mp4".into(),
            size: 13
        }
    );
    assert_eq!(std::fs::read(&request.dest).unwrap(), b"RIFF fake m4a");

    let args = args(&fx);
    assert!(has_pair(&args, "--limit-rate", "2048"), "{args:?}");
    assert!(has_pair(&args, "--max-filesize", "1000000"), "{args:?}");
    assert!(
        has_pair(&args, "--js-runtimes", "quickjs:/opt/qjs"),
        "{args:?}"
    );
    assert!(has_pair(
        &args,
        "--",
        &format!("https://www.youtube.com/watch?v={VIDEO}")
    ));
    assert!(
        args.iter().all(|a| !a.contains("secret-value")),
        "cookies never in argv"
    );
    // The file was 0600 while yt-dlp ran, held the cookies, and is gone now.
    assert_eq!(fx.read("cookies-mode.txt").trim(), "600");
    assert!(fx.read("cookies-seen.txt").contains("secret-value"));
    assert!(!Path::new(fx.read("cookies-path.txt").trim()).exists());
}

#[tokio::test]
async fn media_without_cookies_passes_no_cookies_flag() {
    let fx = Fixture::new("https://www.youtube.com");
    fx.plugin
        .media(&config(None), &fx.request(None))
        .await
        .unwrap();
    let args = args(&fx);
    assert!(
        !args
            .iter()
            .any(|a| a == "--cookies" || a == "--max-filesize"),
        "{args:?}"
    );
}

#[tokio::test]
async fn a_bot_check_is_auth_and_too_large_is_a_bad_request() {
    let fx = Fixture::new("https://www.youtube.com");
    fx.mode("bot");
    let err = fx
        .plugin
        .media(&config(Some(COOKIES)), &fx.request(None))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Auth(ref t) if t.contains("fresh cookies.txt")),
        "{err:?}"
    );

    fx.mode("big");
    let err = fx
        .plugin
        .media(&config(None), &fx.request(Some(10)))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::BadRequest(ref t) if t == "too large"),
        "{err:?}"
    );
}

#[tokio::test]
async fn media_refuses_an_id_that_is_not_a_video_id() {
    let fx = Fixture::new("https://www.youtube.com");
    let mut request = fx.request(None);
    request.episode = "--exec=rm".into();
    let err = fx.plugin.media(&config(None), &request).await.unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)));
    assert_eq!(fx.read("args.txt"), "", "yt-dlp never ran");
}

#[tokio::test]
async fn resolve_a_handle_and_a_video() {
    let fx = Fixture::new("https://www.youtube.com");
    let podcast = fx
        .plugin
        .resolve(&config(None), "https://www.youtube.com/@GoogleDevelopers")
        .await
        .unwrap();
    assert_eq!(podcast.id, CHANNEL);
    assert_eq!(podcast.title, "Google for Developers");
    assert_eq!(podcast.image.as_deref(), Some("https://yt3.example/avatar"));
    assert!(has_pair(
        &args(&fx),
        "--",
        "https://www.youtube.com/@GoogleDevelopers/videos"
    ));

    std::fs::remove_file(fx.path("args.txt")).unwrap();
    let podcast = fx
        .plugin
        .resolve(&config(None), &format!("https://youtu.be/{VIDEO}"))
        .await
        .unwrap();
    assert_eq!(podcast.id, CHANNEL);
    let args = args(&fx);
    assert!(has_pair(
        &args,
        "--",
        &format!("https://www.youtube.com/watch?v={VIDEO}")
    ));
    assert!(has_pair(
        &args,
        "--",
        &format!("https://www.youtube.com/channel/{CHANNEL}/videos")
    ));
}

#[tokio::test]
async fn resolve_refuses_other_addresses_without_running_yt_dlp() {
    let fx = Fixture::new("https://www.youtube.com");
    for url in [
        "https://example.com/@x",
        "https://www.youtube.com/playlist?list=PL1",
    ] {
        let err = fx.plugin.resolve(&config(None), url).await.unwrap_err();
        assert!(matches!(err, ProviderError::BadRequest(_)), "{url}");
    }
    assert_eq!(fx.read("args.txt"), "");
}

#[tokio::test]
async fn episodes_from_the_long_form_and_live_playlists() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulf(), "fpQcDQJQLhg", "3600"),
        (&uulv(), "LIVEpast001", "3600"),
    ]);

    let all = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        ["WN5O4vWCa54", "LIVEpast001", "fpQcDQJQLhg"],
        "videos and past lives, newest first, once each; no Shorts, no scheduled stream"
    );
    assert!(all.iter().all(|e| e.media.is_none()));

    let since = Utc.with_ymd_and_hms(2026, 11, 24, 0, 0, 0).unwrap();
    let recent = fx
        .plugin
        .episodes(&config(None), CHANNEL, Some(since))
        .await
        .unwrap();
    assert_eq!(recent.len(), 2);
}

#[tokio::test]
async fn episodes_fall_back_to_the_channel_feed() {
    let fallback = "UCfallbackchannel0000000";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feeds/videos.xml"))
        .and(query_param("channel_id", fallback))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(include_str!("fixtures/channel.xml")),
        )
        .mount(&server)
        .await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        ("UUfallbackchannel0000000", "WN5O4vWCa54", "3600"),
        ("UUfallbackchannel0000000", "fpQcDQJQLhg", "3600"),
    ]);

    // No long-form playlist (404): the channel feed, Shorts left out.
    let all = fx
        .plugin
        .episodes(&config(None), fallback, None)
        .await
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["WN5O4vWCa54", "fpQcDQJQLhg"]);

    let err = fx
        .plugin
        .episodes(&config(None), "UC_unknown_channel_00000", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::BadRequest(ref t) if t == "channel not found"),
        "{err:?}"
    );
    assert!(fx.plugin.podcasts(&config(None)).await.unwrap().is_empty());
}

#[tokio::test]
async fn check_refuses_cookies_that_are_not_a_cookies_txt() {
    let fx = Fixture::new("https://www.youtube.com");
    let err = fx
        .plugin
        .check(&config(Some("SID=secret-value; HSID=x")))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Auth(ref t) if !t.contains("secret")),
        "{err:?}"
    );
    fx.plugin.check(&config(Some(COOKIES))).await.unwrap();
    fx.plugin.check(&config(None)).await.unwrap();
}

#[tokio::test]
async fn episodes_have_lengths_and_short_ones_are_left_out() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulv(), "LIVEpast001", "120"),
        (&uulf(), "fpQcDQJQLhg", "NA"),
    ]);
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54"]);
    assert_eq!(got[0].duration, Some(3600));
    assert_eq!(fx.leftovers(), Vec::<String>::new(), "a run cleans up");
}

#[tokio::test]
async fn the_minimum_is_inclusive() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "300"),
        (&uulf(), "fpQcDQJQLhg", "299"),
        (&uulv(), "LIVEpast001", "3600"),
    ]);
    let got = fx
        .plugin
        .episodes(&config_with(None, Some(300.0)), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001"]);
}

#[tokio::test]
async fn min_duration_zero_keeps_every_video() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulv(), "LIVEpast001", "120"),
        (&uulf(), "fpQcDQJQLhg", "NA"),
    ]);
    let got = fx
        .plugin
        .episodes(&config_with(None, Some(0.0)), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001", "fpQcDQJQLhg"]);
    let durations: Vec<Option<i64>> = got.iter().map(|e| e.duration).collect();
    assert_eq!(durations, [Some(3600), Some(120), None]);
}

#[tokio::test]
async fn lengths_are_listed_once_per_video() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulf(), "fpQcDQJQLhg", "1800"),
        (&uulv(), "LIVEpast001", "600"),
    ]);
    let cfg = config_with(Some(COOKIES), None);
    for _ in 0..2 {
        let got = fx.plugin.episodes(&cfg, CHANNEL, None).await.unwrap();
        assert_eq!(got.len(), 3);
    }
    assert_eq!(listing_runs(&fx), 1);
    let args = args(&fx);
    assert!(has_pair(&args, "--playlist-end", "20"), "{args:?}");
    assert!(has_pair(&args, "--socket-timeout", "20"), "{args:?}");
    assert!(has_pair(&args, "--extractor-retries", "1"), "{args:?}");
    assert!(args.iter().any(|a| a == "--flat-playlist"), "{args:?}");
    assert!(args.iter().any(|a| a == "--cookies"), "{args:?}");
    assert!(args.iter().any(|a| a == "--ignore-config"), "{args:?}");
    assert!(
        args.iter().all(|a| !a.contains("secret-value")),
        "cookies never in argv"
    );
    assert!(!Path::new(fx.read("cookies-path.txt").trim()).exists());
    let dashes = args.iter().position(|a| a == "--").unwrap();
    let uri = server.uri();
    assert_eq!(
        args[dashes + 1..],
        [
            format!("{uri}/playlist?list={}", uulf()),
            format!("{uri}/playlist?list={}", uulv())
        ]
    );
}

#[tokio::test]
async fn no_listing_when_since_leaves_nothing() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    let since = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, Some(since))
        .await
        .unwrap();
    assert!(got.is_empty());
    assert_eq!(listing_runs(&fx), 0);
}

#[tokio::test]
async fn an_id_outside_the_listing_is_unknown_not_asked_again() {
    let server = channel_server().await;
    let fx = Fixture::with_options(&server.uri(), |o| o.unknown_retry = UNKNOWN_RETRY);
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulv(), "LIVEpast001", "3600"),
    ]);
    for _ in 0..2 {
        let got = fx
            .plugin
            .episodes(&config(None), CHANNEL, None)
            .await
            .unwrap();
        assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001"]);
    }
    assert_eq!(listing_runs(&fx), 1);
}

#[tokio::test]
async fn a_failed_listing_waits_only_with_a_minimum() {
    let server = channel_server().await;
    let fx = Fixture::with_options(&server.uri(), |o| {
        o.listing_backoff = Duration::from_secs(15 * 60)
    });
    fx.write("lengths-exit", "1");
    for _ in 0..2 {
        let err = fx
            .plugin
            .episodes(&config_with(None, Some(300.0)), CHANNEL, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ProviderError::Internal(ref t) if t.starts_with("lengths unavailable: ")),
            "{err:?}"
        );
    }
    assert_eq!(listing_runs(&fx), 1, "the second read meets the backoff");
    let got = fx
        .plugin
        .episodes(&config_with(None, Some(0.0)), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001", "fpQcDQJQLhg"]);
    assert!(got.iter().all(|e| e.duration.is_none()));
    assert_eq!(listing_runs(&fx), 1);
}

#[tokio::test]
async fn a_listing_that_times_out_keeps_nothing() {
    let server = channel_server().await;
    let fx = Fixture::with_options(&server.uri(), |o| {
        o.listing_timeout = Duration::from_secs(1)
    });
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulf(), "fpQcDQJQLhg", "3600"),
        (&uulv(), "LIVEpast001", "3600"),
    ]);
    fx.write("lengths-sleep", "5");
    let err = fx
        .plugin
        .episodes(&config_with(Some(COOKIES), None), CHANNEL, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Internal(ref t) if t.contains("timed out")),
        "{err:?}"
    );
    let cookie_file = fx.read("cookies-path.txt");
    assert!(!cookie_file.trim().is_empty(), "the listing had cookies");
    assert!(
        !Path::new(cookie_file.trim()).exists(),
        "the cookies file is gone after a timeout too"
    );
    let tmpdir = fx.read("tmpdir.txt");
    assert!(
        tmpdir
            .trim()
            .starts_with(&fx.path(".run-").display().to_string()),
        "the run had its own TMPDIR in the work dir: {tmpdir}"
    );
    assert_eq!(
        fx.leftovers(),
        Vec::<String>::new(),
        "nothing unpacked is left"
    );
    fx.remove("lengths-sleep");
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(
        last_listing_urls(&fx, &server.uri()).len(),
        2,
        "all asked again"
    );
}

#[tokio::test]
async fn an_exit_zero_with_no_line_is_a_failure() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    let err = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Internal(ref t) if t.contains("printed nothing")),
        "{err:?}"
    );
    let got = fx
        .plugin
        .episodes(&config_with(None, Some(0.0)), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(got.len(), 3);
    assert!(got.iter().all(|e| e.duration.is_none()));
}

#[tokio::test]
async fn a_held_episode_arrives_past_since() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulv(), "LIVEpast001", "3600"),
        (&uulf(), "fpQcDQJQLhg", "NA"),
    ]);
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001"]);

    fx.lengths(&[(&uulf(), "fpQcDQJQLhg", "1800")]);
    let since = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, Some(since))
        .await
        .unwrap();
    assert_eq!(ids(&got), ["fpQcDQJQLhg"]);
    assert_eq!(got[0].duration, Some(1800));

    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, Some(since))
        .await
        .unwrap();
    assert!(got.is_empty(), "no longer held");
}

#[tokio::test]
async fn a_bot_check_in_the_listing_does_not_stop_the_plugin() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.write("lengths-exit", "1");
    fx.write(
        "lengths-stderr",
        &format!(
            "ERROR: [youtube:tab] {}: Sign in to confirm you\u{2019}re not a bot.\n",
            uulf()
        ),
    );
    let err = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Internal(ref t) if t.contains("sign in")),
        "{err:?}"
    );
}

#[tokio::test]
async fn limited_passes_through() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.write("lengths-exit", "1");
    fx.write(
        "lengths-stderr",
        "ERROR: [youtube:tab] x: HTTP Error 429: Too Many Requests\n",
    );
    let err = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Limited(_)), "{err:?}");
}

#[tokio::test]
async fn a_partial_listing_keeps_what_answered() {
    let server = channel_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulf(), "fpQcDQJQLhg", "3600"),
    ]);
    fx.write("lengths-exit", "1");
    let err = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Internal(_)), "{err:?}");

    fx.remove("lengths-exit");
    fx.lengths(&[
        (&uulf(), "WN5O4vWCa54", "3600"),
        (&uulf(), "fpQcDQJQLhg", "3600"),
        (&uulv(), "LIVEpast001", "3600"),
    ]);
    let got = fx
        .plugin
        .episodes(&config(None), CHANNEL, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "LIVEpast001", "fpQcDQJQLhg"]);
    assert_eq!(
        last_listing_urls(&fx, &server.uri()),
        [format!("{}/playlist?list={}", server.uri(), uulv())]
    );
}

#[tokio::test]
async fn the_channel_feed_fallback_lists_all_uploads() {
    let fallback = "UCfallbackchannel0000000";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feeds/videos.xml"))
        .and(query_param("channel_id", fallback))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(include_str!("fixtures/channel.xml")),
        )
        .mount(&server)
        .await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        ("UUfallbackchannel0000000", "WN5O4vWCa54", "3600"),
        ("UUfallbackchannel0000000", "fpQcDQJQLhg", "3600"),
    ]);
    let got = fx
        .plugin
        .episodes(&config(None), fallback, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["WN5O4vWCa54", "fpQcDQJQLhg"]);
    assert!(has_pair(&args(&fx), "--playlist-end", "60"));
    assert_eq!(
        last_listing_urls(&fx, &server.uri()),
        [format!(
            "{}/playlist?list=UUfallbackchannel0000000",
            server.uri()
        )]
    );
}

#[tokio::test]
async fn resolve_a_playlist() {
    let server = playlist_server().await;
    let fx = Fixture::new(&server.uri());
    let url = format!("https://www.youtube.com/playlist?list={PLAYLIST}&si=x");
    let not_public = |err: ProviderError| matches!(err, ProviderError::BadRequest(ref t) if t == "not a public YouTube playlist");

    fx.write("playlist.json", &playlist_json(PLAYLIST).to_string());
    let podcast = fx.plugin.resolve(&config(None), &url).await.unwrap();
    assert_eq!(podcast.id, PLAYLIST);
    assert_eq!(podcast.title, "Lex Fridman Podcast");
    assert_eq!(podcast.author.as_deref(), Some("Lex Fridman"));
    assert!(podcast.image.as_deref().unwrap().ends_with("sqp=c"));
    assert!(has_pair(
        &args(&fx),
        "--",
        &format!("{}/playlist?list={PLAYLIST}", server.uri())
    ));

    let mut unlisted = playlist_json(PLAYLIST);
    unlisted["availability"] = json!("unlisted");
    fx.write("playlist.json", &unlisted.to_string());
    assert!(not_public(
        fx.plugin.resolve(&config(None), &url).await.unwrap_err()
    ));

    let mut unmarked = playlist_json(PLAYLIST);
    unmarked.as_object_mut().unwrap().remove("availability");
    fx.write("playlist.json", &unmarked.to_string());
    assert!(not_public(
        fx.plugin.resolve(&config(None), &url).await.unwrap_err()
    ));

    fx.write(
        "playlist-stderr",
        &format!("ERROR: [youtube:tab] {PLAYLIST}: YouTube said: The playlist does not exist.\n"),
    );
    assert!(not_public(
        fx.plugin.resolve(&config(None), &url).await.unwrap_err()
    ));
    fx.remove("playlist-stderr");

    fx.mode("bot");
    let err = fx.plugin.resolve(&config(None), &url).await.unwrap_err();
    assert!(matches!(err, ProviderError::Auth(_)), "{err:?}");
    fx.remove("mode");

    // Public by its badge, but its feed answers 404.
    let no_feed = "PLnofeed00000000000000000000000000";
    fx.write("playlist.json", &playlist_json(no_feed).to_string());
    let err = fx
        .plugin
        .resolve(
            &config(None),
            &format!("https://www.youtube.com/playlist?list={no_feed}"),
        )
        .await
        .unwrap_err();
    assert!(not_public(err));

    // With cookies: yt-dlp gets them, the feed request does not.
    fx.write("playlist.json", &playlist_json(PLAYLIST).to_string());
    std::fs::remove_file(fx.path("args.txt")).unwrap();
    let podcast = fx
        .plugin
        .resolve(&config_with(Some(COOKIES), None), &url)
        .await
        .unwrap();
    assert_eq!(podcast.id, PLAYLIST);
    assert!(args(&fx).iter().any(|a| a == "--cookies"));
    let feeds = server.received_requests().await.unwrap();
    assert!(!feeds.is_empty());
    assert!(
        feeds.iter().all(|r| r.headers.get("cookie").is_none()),
        "feed requests carry no cookies"
    );
}

#[tokio::test]
async fn episodes_of_a_playlist() {
    let server = playlist_server().await;
    let fx = Fixture::new(&server.uri());
    fx.lengths(&[
        (PLAYLIST, "PLvideo0001", "1800"),
        (PLAYLIST, "PLvideo0002", "60"),
        (PLAYLIST, "PLvideo0003", "2400"),
    ]);
    let got = fx
        .plugin
        .episodes(&config(None), PLAYLIST, None)
        .await
        .unwrap();
    assert_eq!(ids(&got), ["PLvideo0001", "PLvideo0003"]);
    let durations: Vec<Option<i64>> = got.iter().map(|e| e.duration).collect();
    assert_eq!(durations, [Some(1800), Some(2400)]);
    assert_eq!(
        last_listing_urls(&fx, &server.uri()),
        [format!("{}/playlist?list={PLAYLIST}", server.uri())]
    );

    let err = fx
        .plugin
        .episodes(&config(None), "PLmissing000000000000000000000000", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::BadRequest(ref t) if t == "playlist not found"),
        "{err:?}"
    );
}
