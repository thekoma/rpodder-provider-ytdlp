//! Video lengths. YouTube's Atom feeds give none, so the plugin asks yt-dlp
//! for a flat listing of the same playlists the feeds read: one quick run,
//! no JavaScript, once per new video.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use rpodder_provider_sdk::ProviderError;

use crate::run;
use crate::tools::ToolPaths;
use crate::urls::is_video_id;

/// Entries read from a playlist whose Atom feed shows 15.
pub const LISTED: usize = 20;
/// Entries read from UU<x> (all uploads, Shorts included) when the channel
/// is read through its channel_id feed.
pub const LISTED_ALL_UPLOADS: usize = 60;
/// The default of `Options.listing_timeout`: the longest a listing may take
/// before it counts as failed.
pub const LISTING_TIMEOUT: Duration = Duration::from_secs(120);
/// Known lengths kept; the map is cleared when it would grow past this.
pub const KNOWN_MAX: usize = 10_000;
/// The default of `Options.unknown_retry`: how long an id with no length
/// waits before it is asked again (a stream that was live gets one when it
/// ends).
pub const UNKNOWN_RETRY: Duration = Duration::from_secs(3600);

/// What yt-dlp prints for each entry. Only listing runs carry it.
const FORMAT: &str = "%(playlist_id)s %(id)s %(duration)s";

/// What one flat yt-dlp run gave for the asked (video id, list) pairs.
#[derive(Debug, Default)]
pub struct Listed {
    /// Lengths by video id, for entries that printed one.
    pub lengths: HashMap<String, u32>,
    /// Video ids that printed NA.
    pub without: HashSet<String>,
    /// True when yt-dlp exited 0 within the timeout and printed at least one
    /// valid line: every list was read to the asked number of entries, so an
    /// asked id it did not print is not in those entries.
    pub complete: bool,
    /// Set when the run failed: yt-dlp could not start or be installed, it
    /// timed out, it exited 0 without one valid line (a consent or error page
    /// served as success), or it exited non-zero while some asked id printed
    /// nothing. None when every asked id printed a line, whatever the exit
    /// code.
    pub error: Option<ProviderError>,
}

impl Listed {
    fn failed(error: ProviderError) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    fn printed(&self, id: &str) -> bool {
        self.lengths.contains_key(id) || self.without.contains(id)
    }
}

/// How many entries to read from `list`.
fn entries(list: &str) -> usize {
    let all_uploads =
        list.starts_with("UU") && !list.starts_with("UULF") && !list.starts_with("UULV");
    if all_uploads {
        LISTED_ALL_UPLOADS
    } else {
        LISTED
    }
}

/// The distinct lists of `asked`, in first-seen order.
fn lists(asked: &[(String, String)]) -> Vec<&str> {
    let mut seen: Vec<&str> = Vec::new();
    for (_, list) in asked {
        if !seen.contains(&list.as_str()) {
            seen.push(list);
        }
    }
    seen
}

/// The listing's arguments, after `run::yt_dlp`'s fixed ones.
fn args(youtube: &str, lists: &[&str]) -> Vec<String> {
    let end = lists.iter().map(|l| entries(l)).max().unwrap_or(LISTED);
    let mut args: Vec<String> = [
        "--flat-playlist",
        "--socket-timeout",
        "20",
        "--extractor-retries",
        "1",
        "--print",
        FORMAT,
        "--playlist-end",
    ]
    .iter()
    .map(|a| (*a).to_owned())
    .collect();
    args.push(end.to_string());
    args.push("--".to_owned());
    args.extend(lists.iter().map(|l| format!("{youtube}/playlist?list={l}")));
    args
}

/// One flat yt-dlp run for `asked` (video id, list id) pairs, bounded by
/// `timeout`. Every failure is in `Listed.error`.
pub async fn listed(
    tools: Result<&ToolPaths, ProviderError>,
    work: &Path,
    cookies: Option<&str>,
    youtube: &str,
    timeout: Duration,
    asked: &[(String, String)],
) -> Listed {
    let tools = match tools {
        Ok(tools) => tools,
        Err(e) => return Listed::failed(e),
    };
    let lists = lists(asked);
    let first_list = lists.first().copied().unwrap_or("");
    let args = args(youtube, &lists);
    let run = run::yt_dlp(tools, work, cookies, &args);
    let ran = match tokio::time::timeout(timeout, run).await {
        Ok(Ok(ran)) => ran,
        Ok(Err(e)) => return Listed::failed(e),
        Err(_) => {
            eprintln!("ytdlp: lengths {first_list}: yt-dlp listing timed out");
            return Listed::failed(ProviderError::Internal("yt-dlp listing timed out".into()));
        }
    };
    let (lengths, without) = parse(&ran.stdout);
    let mut listed = Listed {
        lengths,
        without,
        complete: false,
        error: None,
    };
    let nothing = listed.lengths.is_empty() && listed.without.is_empty();
    if ran.ok() {
        if nothing && !asked.is_empty() {
            eprintln!("ytdlp: lengths {first_list}: yt-dlp exit 0 and printed nothing");
            listed.error = Some(ProviderError::Internal(
                "yt-dlp listing printed nothing".into(),
            ));
        } else {
            listed.complete = true;
        }
        return listed;
    }
    if let Some((_, list)) = asked.iter().find(|(id, _)| !listed.printed(id)) {
        listed.error = Some(run::failure(&ran, cookies.is_some(), "lengths", list));
    }
    listed
}

/// Parses lines of `<playlist_id> <video id> <duration>`: three fields
/// separated by single spaces, the video id 11 chars, the duration a
/// non-negative number floored ("123.0" → 123) or NA. Other lines (warnings)
/// are skipped. Returns (lengths, without). The first field is not used
/// beyond the format check: it shows in a test or a debug dump which list
/// printed a line.
fn parse(stdout: &str) -> (HashMap<String, u32>, HashSet<String>) {
    let mut lengths = HashMap::new();
    let mut without = HashSet::new();
    for line in stdout.lines() {
        let fields: Vec<&str> = line.trim_end_matches('\r').split(' ').collect();
        let [list, id, duration] = fields.as_slice() else {
            continue;
        };
        if list.is_empty() || !is_video_id(id) {
            continue;
        }
        if *duration == "NA" {
            without.insert((*id).to_owned());
        } else if let Ok(seconds) = duration.parse::<f64>()
            && seconds.is_finite()
            && seconds >= 0.0
        {
            // `as` saturates at u32::MAX.
            lengths.insert((*id).to_owned(), seconds.floor() as u32);
        }
    }
    (lengths, without)
}

/// Video lengths known to this process. A length does not change, so a known
/// one stays until the map is cleared; an id with no length is asked again
/// after the retry time.
#[derive(Debug, Default)]
pub struct Lengths {
    known: HashMap<String, u32>,
    unknown: HashMap<String, Instant>,
}

impl Lengths {
    /// The (id, list) pairs of `episodes` to ask for: id not known, and not
    /// marked unknown within `retry` of `now`. Prunes expired unknown
    /// entries.
    pub fn missing(
        &mut self,
        episodes: &[(String, String)],
        now: Instant,
        retry: Duration,
    ) -> Vec<(String, String)> {
        self.unknown
            .retain(|_, at| now.saturating_duration_since(*at) < retry);
        episodes
            .iter()
            .filter(|(id, _)| !self.known.contains_key(id) && !self.unknown.contains_key(id))
            .cloned()
            .collect()
    }

    /// Stores a run for the `asked` pairs; printed ids that were not asked
    /// are ignored. A printed length becomes known and removes the id from
    /// `unknown` (`known` is cleared first when adding would pass
    /// KNOWN_MAX). An id printed as NA is marked unknown at `now`. An asked
    /// id that printed nothing is marked unknown only when `listed.complete`;
    /// otherwise it is left unmarked and asked again next read.
    pub fn store(&mut self, asked: &[(String, String)], listed: &Listed, now: Instant) {
        for (id, _) in asked {
            if let Some(&length) = listed.lengths.get(id) {
                if self.known.len() >= KNOWN_MAX && !self.known.contains_key(id) {
                    self.known.clear();
                }
                self.known.insert(id.clone(), length);
                self.unknown.remove(id);
            } else if listed.without.contains(id) || listed.complete {
                self.unknown.insert(id.clone(), now);
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<u32> {
        self.known.get(id).copied()
    }
}

/// After a failed listing, listings are not tried before `until`.
/// `ProviderError` is not Clone, so the error is kept as its kind and text
/// and rebuilt for each read that meets the backoff.
#[derive(Debug)]
pub struct Backoff {
    until: Instant,
    kind: BackoffKind,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffKind {
    Limited,
    Blocked,
    Other,
}

impl Backoff {
    /// Rate limits and refusals keep their kind, so rpodder ends the cycle;
    /// anything else, a bot check included, is reported as unavailable
    /// lengths, which neither ends the cycle nor stops the plugin.
    pub fn new(error: &ProviderError, until: Instant) -> Self {
        let (kind, text) = match error {
            ProviderError::Limited(t) => (BackoffKind::Limited, t.clone()),
            ProviderError::Blocked(t) => (BackoffKind::Blocked, t.clone()),
            other => (BackoffKind::Other, format!("lengths unavailable: {other}")),
        };
        Self { until, kind, text }
    }

    pub fn active(&self, now: Instant) -> bool {
        now < self.until
    }

    pub fn error(&self) -> ProviderError {
        match self.kind {
            BackoffKind::Limited => ProviderError::Limited(self.text.clone()),
            BackoffKind::Blocked => ProviderError::Blocked(self.text.clone()),
            BackoffKind::Other => ProviderError::Internal(self.text.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(id: &str, list: &str) -> (String, String) {
        (id.to_owned(), list.to_owned())
    }

    #[test]
    fn lines_are_parsed() {
        let out = "PLx abcdefghijk 3600\n\
                   PLx bcdefghijkl NA\n\
                   PLx cdefghijklm 123.0\n\
                   WARNING: [youtube:tab] something\n\
                   PLx shortid 60\n\
                   PLx defghijklmn -5\n\
                   PLx efghijklmno 60 extra\n \
                   fghijklmnop 60\n";
        let (lengths, without) = parse(out);
        assert_eq!(lengths.get("abcdefghijk"), Some(&3600));
        assert_eq!(lengths.get("cdefghijklm"), Some(&123));
        assert_eq!(lengths.len(), 2, "{lengths:?}");
        assert!(without.contains("bcdefghijkl"));
        assert_eq!(without.len(), 1);
    }

    #[test]
    fn arguments_and_entry_counts() {
        let asked = [
            pair("abcdefghijk", "UULFx"),
            pair("bcdefghijkl", "UULVx"),
            pair("cdefghijklm", "UULFx"),
        ];
        let lists = lists(&asked);
        assert_eq!(lists, ["UULFx", "UULVx"]);
        let joined = args("https://yt", &lists).join(" ");
        assert!(joined.contains("--playlist-end 20 --"), "{joined}");
        assert!(joined.contains("--socket-timeout 20"), "{joined}");
        assert!(joined.contains("--extractor-retries 1"), "{joined}");
        assert!(
            joined.ends_with("-- https://yt/playlist?list=UULFx https://yt/playlist?list=UULVx"),
            "{joined}"
        );
        assert_eq!(entries("UUx"), LISTED_ALL_UPLOADS);
        assert_eq!(entries("UULFx"), LISTED);
        assert_eq!(entries("PLx"), LISTED);
    }

    #[test]
    fn what_is_stored() {
        let now = Instant::now();
        let hour = UNKNOWN_RETRY;
        let asked = [
            pair("known000001", "L"),
            pair("noLength001", "L"),
            pair("notPrinted1", "L"),
        ];
        let mut listed = Listed {
            lengths: HashMap::from([
                ("known000001".to_owned(), 600),
                ("notAsked001".to_owned(), 60),
            ]),
            without: HashSet::from(["noLength001".to_owned()]),
            complete: true,
            error: None,
        };
        let mut lengths = Lengths::default();
        lengths.store(&asked, &listed, now);
        assert_eq!(lengths.get("known000001"), Some(600));
        assert_eq!(lengths.get("notAsked001"), None, "not asked, ignored");
        assert!(lengths.missing(&asked, now, hour).is_empty());
        let later = now + hour;
        assert_eq!(
            lengths.missing(&asked, later, hour),
            [pair("noLength001", "L"), pair("notPrinted1", "L")]
        );

        // A listing that did not complete marks nothing it did not print.
        let mut fresh = Lengths::default();
        listed.complete = false;
        fresh.store(&asked, &listed, now);
        assert_eq!(fresh.missing(&asked, now, hour), [pair("notPrinted1", "L")]);

        // A length printed later removes the unknown mark.
        listed.lengths.insert("noLength001".to_owned(), 1800);
        listed.without.clear();
        fresh.store(&asked, &listed, later);
        assert_eq!(fresh.get("noLength001"), Some(1800));
        assert!(!fresh.unknown.contains_key("noLength001"));
    }

    #[test]
    fn known_is_bounded() {
        let mut lengths = Lengths::default();
        let now = Instant::now();
        let asked: Vec<(String, String)> = (0..KNOWN_MAX)
            .map(|i| (format!("{i:011}"), "L".to_owned()))
            .collect();
        let listed = Listed {
            lengths: asked.iter().map(|(id, _)| (id.clone(), 1)).collect(),
            complete: true,
            ..Listed::default()
        };
        lengths.store(&asked, &listed, now);
        assert_eq!(lengths.known.len(), KNOWN_MAX);
        let one = [pair("zzzzzzzzzzz", "L")];
        let more = Listed {
            lengths: HashMap::from([("zzzzzzzzzzz".to_owned(), 2)]),
            complete: true,
            ..Listed::default()
        };
        lengths.store(&one, &more, now);
        assert_eq!(lengths.known.len(), 1);
        assert_eq!(lengths.get("zzzzzzzzzzz"), Some(2));
    }

    #[test]
    fn backoff_rebuilds_the_error() {
        let now = Instant::now();
        let limited = Backoff::new(&ProviderError::Limited("429".into()), now);
        assert!(matches!(limited.error(), ProviderError::Limited(t) if t == "429"));
        let auth = Backoff::new(&ProviderError::Auth("sign in".into()), now + UNKNOWN_RETRY);
        assert!(auth.active(now));
        assert!(!auth.active(now + UNKNOWN_RETRY));
        assert!(matches!(
            auth.error(),
            ProviderError::Internal(t) if t == "lengths unavailable: authentication failed: sign in"
        ));
    }
}
