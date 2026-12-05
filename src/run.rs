//! Running yt-dlp: the common arguments, the cookies file, and how its
//! failures map onto the SDK's error kinds.
//!
//! yt-dlp's output never leaves the plugin as it is, since it can hold
//! signed media URLs. Errors carry fixed texts; for an unexpected failure the
//! plugin logs yt-dlp's first ERROR line on stderr, with every URL replaced.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rpodder_provider_sdk::ProviderError;

use crate::cookies::CookieFile;
use crate::tools::ToolPaths;

/// What a yt-dlp run printed, and how it ended.
#[derive(Debug)]
pub struct Ran {
    /// None when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// A run's own TMPDIR, where the one-file build unpacks its 87 MB; removed
/// when the run ends or its future is dropped (a timeout's SIGKILL leaves the
/// unpacked copy behind otherwise). The `.tmp` suffix lets `tools::sweep`
/// remove one left by a crash of the plugin itself, or one a removal could
/// not finish (a killed child still writing). The removal is synchronous:
/// one tree per yt-dlp run, well under a second on an SD card.
struct RunTmp(PathBuf);

/// Numbers the runs of this process, so overlapping runs (a media download
/// during a sync) never share a directory.
static RUNS: AtomicU64 = AtomicU64::new(0);

/// When this process made its first run. With the pid it tells processes
/// apart, also two containers on one volume that both run as pid 1, or a
/// restart that gets its old pid back.
static START: OnceLock<u128> = OnceLock::new();

fn run_name(pid: u32, start: u128, run: u64) -> String {
    format!(".run-{pid}-{start}-{run}.tmp")
}

impl RunTmp {
    fn make(work: &Path) -> Result<Self, ProviderError> {
        let start = *START.get_or_init(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        });
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        Self::create(work.join(run_name(std::process::id(), start, run)))
    }

    /// Never shares: a directory already there is an error, left alone.
    fn create(dir: PathBuf) -> Result<Self, ProviderError> {
        std::fs::create_dir(&dir).map_err(|e| {
            ProviderError::Internal(format!("cannot make a temporary directory: {}", e.kind()))
        })?;
        Ok(Self(dir))
    }
}

impl Drop for RunTmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs yt-dlp with `args` after the common ones, in `work`.
pub async fn yt_dlp(
    tools: &ToolPaths,
    work: &Path,
    cookies: Option<&str>,
    args: &[String],
) -> Result<Ran, ProviderError> {
    let cookie_file = match cookies {
        Some(text) => Some(CookieFile::write(work, text).map_err(|e| {
            ProviderError::Internal(format!("cannot write the cookies file: {}", e.kind()))
        })?),
        None => None,
    };
    let tmp = RunTmp::make(work)?;
    let mut cmd = tokio::process::Command::new(&tools.yt_dlp);
    cmd.env("TMPDIR", &tmp.0)
        .args([
            "--ignore-config",
            "--no-update",
            "--no-progress",
            "--cache-dir",
        ])
        .arg(work.join("yt-dlp-cache"))
        .args(["--no-js-runtimes", "--js-runtimes"])
        .arg(format!("quickjs:{}", tools.qjs.display()));
    if let Some(file) = &cookie_file {
        cmd.arg("--cookies").arg(file.path());
    }
    let output = cmd
        .args(args)
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| ProviderError::Internal(format!("cannot run yt-dlp: {}", e.kind())))?;
    drop(cookie_file);
    drop(tmp);
    Ok(Ran {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The error for a failed run, logged with `what` (`media`, `resolve`) and
/// `item` (a video or channel id, or a page name).
pub fn failure(ran: &Ran, has_cookies: bool, what: &str, item: &str) -> ProviderError {
    let all = format!("{}\n{}", ran.stderr, ran.stdout);
    let err = classify(&all, has_cookies);
    let code = ran.code.map_or("signal".to_owned(), |c| c.to_string());
    match (&err, first_error(&all)) {
        (ProviderError::Internal(_), Some(line)) => {
            eprintln!("ytdlp: {what} {item}: yt-dlp exit {code}: {line}");
        }
        _ => eprintln!("ytdlp: {what} {item}: yt-dlp exit {code}: {err}"),
    }
    err
}

/// Maps yt-dlp's messages onto the SDK's kinds. Only YouTube asking the
/// server to sign in, or a cookies file it cannot load, is `Auth`, because
/// rpodder stops the whole plugin on `Auth` until the admin saves new
/// cookies; a single video that cannot be had is `BadRequest`.
pub fn classify(output: &str, has_cookies: bool) -> ProviderError {
    let text = output.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    let bad = |why: &str| ProviderError::BadRequest(why.to_owned());
    if has(&["not a bot"]) {
        return ProviderError::Auth(if has_cookies {
            "YouTube asks to sign in: the cookies are expired or refused, paste a fresh cookies.txt"
        } else {
            "YouTube asks this server to sign in: paste a cookies.txt in the plugin's settings"
        }
        .to_owned());
    }
    if has(&["netscape format cookies", "invalid cookie", "cookiejar"]) {
        return ProviderError::Auth("yt-dlp cannot load the cookies: paste a cookies.txt".into());
    }
    if has(&["max-filesize"]) {
        return bad("too large");
    }
    if has(&[
        "confirm your age",
        "age-restricted",
        "inappropriate for some users",
    ]) {
        return bad("age-restricted video");
    }
    if has(&[
        "members-only",
        "members only",
        "join this channel",
        "channel's members",
    ]) {
        return bad("members-only video");
    }
    if has(&["private video"]) {
        return bad("private video");
    }
    if has(&[
        "premieres in",
        "will begin in",
        "this live event",
        "is upcoming",
    ]) {
        return bad("not released yet");
    }
    if has(&["http error 429", "too many requests"]) {
        return ProviderError::Limited("YouTube is rate limiting this server (HTTP 429)".into());
    }
    if has(&["http error 403"]) {
        return ProviderError::Blocked("YouTube refused the download (HTTP 403)".into());
    }
    if has(&["requested format is not available"]) {
        return bad("no audio format available");
    }
    if has(&[
        "unsupported url",
        "not a valid url",
        "incomplete youtube id",
    ]) {
        return bad("not a YouTube channel or video");
    }
    if has(&[
        "video unavailable",
        "has been removed",
        "no longer available",
        "has been terminated",
        "does not exist",
        "http error 404",
    ]) {
        return bad("video or channel unavailable");
    }
    ProviderError::Internal("yt-dlp failed".into())
}

/// The first `ERROR:` line, every URL replaced by `<url>`, at most 300 chars.
fn first_error(output: &str) -> Option<String> {
    let line = output.lines().find(|l| l.contains("ERROR:"))?;
    let redacted: Vec<&str> = line
        .split_whitespace()
        .map(|word| if word.contains("://") { "<url>" } else { word })
        .collect();
    Some(redacted.join(" ").chars().take(300).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_run_has_its_own_directory_and_cleans_it() {
        let work = tempfile::tempdir().unwrap();
        let first = RunTmp::make(work.path()).unwrap();
        let second = RunTmp::make(work.path()).unwrap();
        assert_ne!(first.0, second.0);
        std::fs::create_dir(first.0.join("_MEI1")).unwrap();
        std::fs::write(first.0.join("_MEI1/x"), "x").unwrap();
        let gone = first.0.clone();
        drop(first);
        assert!(!gone.exists(), "the tree goes with the guard");
        assert!(second.0.exists(), "another run keeps its own");
    }

    #[test]
    fn processes_never_pick_the_same_name() {
        assert_ne!(
            run_name(1, 10, 0),
            run_name(1, 11, 0),
            "same pid, other start"
        );
        assert_ne!(run_name(1, 10, 0), run_name(2, 10, 0));
        assert_ne!(run_name(1, 10, 0), run_name(1, 10, 1));
        assert!(run_name(1, 10, 0).ends_with(".tmp"), "sweep matches it");
    }

    #[test]
    fn a_taken_directory_is_an_error_and_left_alone() {
        let work = tempfile::tempdir().unwrap();
        let taken = work.path().join(run_name(1, 10, 0));
        std::fs::create_dir_all(taken.join("_MEI1")).unwrap();
        let err = RunTmp::create(taken.clone()).err().unwrap();
        assert!(
            matches!(err, ProviderError::Internal(ref t) if t.contains("already exists")),
            "{err:?}"
        );
        assert!(taken.join("_MEI1").exists(), "another run keeps its files");
    }

    fn kind(output: &str) -> String {
        format!("{:?}", classify(output, true))
    }

    #[test]
    fn sign_in_is_auth_and_single_videos_are_bad_requests() {
        let bot = "ERROR: [youtube] jNQXAC9IVRw: Sign in to confirm you\u{2019}re not a bot. \
                   Use --cookies-from-browser or --cookies for the authentication.";
        assert!(matches!(classify(bot, true), ProviderError::Auth(t) if t.contains("fresh")));
        assert!(
            matches!(classify(bot, false), ProviderError::Auth(t) if t.contains("paste a cookies.txt"))
        );
        for (output, want) in [
            (
                "ERROR: [youtube] x: Sign in to confirm your age.",
                "age-restricted video",
            ),
            (
                "ERROR: [youtube] x: Join this channel to get access to members-only content",
                "members-only video",
            ),
            (
                "ERROR: [youtube] x: Private video. Sign in if you've been granted access",
                "private video",
            ),
            (
                "ERROR: [youtube] x: Premieres in 3 hours",
                "not released yet",
            ),
            (
                "ERROR: [youtube] x: Video unavailable",
                "video or channel unavailable",
            ),
            (
                "File is larger than max-filesize (9 bytes > 5 bytes). Aborting.",
                "too large",
            ),
            (
                "ERROR: Unsupported URL: https://www.youtube.com/feed",
                "not a YouTube channel or video",
            ),
        ] {
            assert_eq!(kind(output), format!("BadRequest({want:?})"), "{output}");
        }
    }

    #[test]
    fn throttling_and_refusals() {
        assert!(
            kind("ERROR: unable to download: HTTP Error 429: Too Many Requests")
                .starts_with("Limited")
        );
        assert!(
            kind("ERROR: unable to download video data: HTTP Error 403: Forbidden")
                .starts_with("Blocked")
        );
        assert!(
            kind("ERROR: 'c.txt' does not look like a Netscape format cookies file")
                .starts_with("Auth")
        );
        assert_eq!(kind("ERROR: something new"), "Internal(\"yt-dlp failed\")");
    }

    #[test]
    fn the_logged_line_has_no_url() {
        let output = "WARNING: x\nERROR: unable to download https://rr1.googlevideo.com/videoplayback?sig=abc: oops\n";
        assert_eq!(
            first_error(output).unwrap(),
            "ERROR: unable to download <url> oops"
        );
        assert_eq!(first_error("all good"), None);
    }
}
