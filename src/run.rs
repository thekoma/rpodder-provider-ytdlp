//! Running yt-dlp: the common arguments, the cookies file, and how its
//! failures map onto the SDK's error kinds.
//!
//! yt-dlp's output never leaves the plugin as it is, since it can hold
//! signed media URLs. Errors carry fixed texts; for an unexpected failure the
//! plugin logs yt-dlp's first ERROR line on stderr, with every URL replaced.

use std::path::Path;
use std::process::Stdio;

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
    let mut cmd = tokio::process::Command::new(&tools.yt_dlp);
    cmd.args([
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
