//! The provider as rpodder sees it, with a fake yt-dlp (a shell script that
//! records its arguments) and a mock YouTube for the Atom feed.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use rpodder_provider_sdk::{
    Config, FieldKind, Media, MediaRequest, Provider, ProviderError, validate_describe,
};
use rpodder_provider_ytdlp::{Options, ToolPaths, YtDlp};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CHANNEL: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
const VIDEO: &str = "jNQXAC9IVRw";
const COOKIES: &str = ".youtube.com\tTRUE\t/\tTRUE\t1800000000\tSID\tsecret-value";

/// Records "$@" to args.txt (one per line) and the cookies file's mode and
/// text, then acts on the `mode` file in its working directory.
const FAKE: &str = r#"#!/bin/sh
printf '%s\n' "$@" >> args.txt
prev=""; out=""; cookies=""
for a in "$@"; do
  case "$prev" in -o) out="$a";; --cookies) cookies="$a";; esac
  prev="$a"
done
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
        let plugin = YtDlp::with_options(Options {
            work_dir: Some(dir.path().to_path_buf()),
            youtube: youtube.to_owned(),
            tools: Some(ToolPaths {
                yt_dlp: fake,
                qjs: PathBuf::from("/opt/qjs"),
            }),
            ..Options::default()
        });
        Self { dir, plugin }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.path("mode"), mode).unwrap();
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
    let mut map = serde_json::Map::new();
    if let Some(text) = cookies {
        map.insert("cookies".into(), json!(text));
    }
    Config(map)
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
    let cookies = &d.config[0];
    assert_eq!(
        (cookies.key.as_str(), cookies.kind),
        ("cookies", FieldKind::Secret)
    );
    assert!(cookies.multiline && !cookies.required);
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
    let server = MockServer::start().await;
    let uploads = &CHANNEL[2..];
    for (playlist, fixture) in [
        (
            format!("UULF{uploads}"),
            include_str!("fixtures/channel.xml"),
        ),
        (format!("UULV{uploads}"), include_str!("fixtures/lives.xml")),
    ] {
        Mock::given(method("GET"))
            .and(path("/feeds/videos.xml"))
            .and(query_param("playlist_id", playlist.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string(fixture))
            .mount(&server)
            .await;
    }
    let fx = Fixture::new(&server.uri());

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
