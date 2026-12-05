# ytdlp plugin: episode length, a minimum length, playlists as podcasts

Design doc, rev 5 (2026-12-05; final: at the 3-revision cap the owner chose "Override and proceed anyway", so round-4 findings are folded in without another review round and anything left open goes in the final report). Repo: github.com/thekoma/rpodder-provider-ytdlp (at v0.1.1 when written, SDK `rpodder-provider-sdk` tag v0.2.0). rpodder itself does not change. Citations of rpodder files (`providers/…`, `sync.rs`, `resolve.rs`, `config.rs`, `media.rs`) refer to `crates/rpodder-server/src/providers/` in thekoma/rpodder at tag 2026.12.1-rc.2. The doc is committed as `docs/specs/length-and-playlists.md` in the plugin repo, linked from the README.

## Why

The owner's request (2026-12-05): episodes from YouTube channels show no length beside them; adding a channel brings in clips and promotional videos that are not full episodes; a configurable minimum length should keep them out; and a channel can hold more than one podcast.

Owner decisions (2026-12-05):
- "Clip" means a short excerpt uploaded as a normal video. One setting covers clips and promos: a minimum length in seconds. Shorts are already left out since v0.1.1.
- The minimum is one plugin setting for every podcast of the plugin (Server settings, admin), not per podcast. It applies to playlist podcasts too.
- Default 300 seconds.
- More than one podcast per channel: a playlist link becomes its own podcast. A channel stays addable as today. The channel's Podcasts tab is not read in this round.
- Clips rpodder stored before the upgrade stay; removing them is a follow-up.
- The README explains how to get the cookies in Chrome, Firefox and Safari (owner request 2026-12-05, "README ora, pannello dopo"); the Cookies field's help points there. A panel in rpodder that picks the visitor's browser is a later feature.
- When the length listing fails and the minimum is 0, new episodes still arrive (without length), as in v0.1.1; lengths already stored may drop meanwhile and come back at the next good full read. With a minimum above 0 the podcast waits for the listing.

## Facts this design rests on (probed 2026-12-05 with the pinned yt-dlp 2026.11.23, linux aarch64, and read in the code)

1. YouTube's Atom feeds (`/feeds/videos.xml?playlist_id=…` or `?channel_id=…`) carry the 15 first entries of the list with exact `published` dates (the video's upload date) and descriptions, and no length. They need no cookies; a private playlist answers 404.
2. `yt-dlp --flat-playlist --playlist-end N --print "%(playlist_id)s %(id)s %(duration)s" URL…` lists playlists' entries with the playlist id, the video id and `duration` in whole seconds, needs no JS, in about 1-2 s on a fast CPU, and takes several URLs in one process. A missing length prints `NA`; Shorts print `NA` (seen on a channel's `/shorts` tab).
3. For a channel `UC<x>`, `https://www.youtube.com/playlist?list=UULF<x>` and `…UULV<x>` work with the flat listing, in the same order as the Atom feed of the same playlist id. A playlist that does not exist answers `ERROR: … The playlist does not exist.` on stderr; the other URLs' lines are still printed and the exit code is non-zero.
4. `yt-dlp --flat-playlist --playlist-end 1 -J https://www.youtube.com/playlist?list=PL…` gives `id`, `title`, `description`, `availability` (`"public"` for the probed podcast playlists and for two ordinary public playlists, `PLrAXtmErZgOcl7mvyfkQTHFnOGZxWtN55` and `PLPNW_gerXa4M58QbO_KM4aMLmSINuywh3`; yt-dlp reads YouTube's privacy badge, so an unlisted or private one reports `"unlisted"`/`"private"`, not probed here), `channel`, `channel_id`, `uploader`, and for podcast playlists square `thumbnails` (`…/pl_c/<id>/studio_square_thumbnail.jpg`, 240/480/720 px, no `id: avatar_uncropped`). Flat mode does not open the entries, so an unavailable first video does not fail it.
5. A playlist's Atom feed answers 200 with 15 entries in playlist order (both podcast playlists probed are newest first).
6. rpodder carries `ProviderEpisode.duration` end to end: `crates/rpodder-server/src/providers/sync.rs:549` maps it, `providers/feed.rs:468` writes `itunes:duration`, the podcast page shows `formatDuration(ep.duration)` when set (`web/src/routes/discover/podcast/+page.svelte:504-508`). The episode upsert writes the returned value as is (`crates/rpodder-db/src/sqlite.rs:1195`, same in postgres.rs): returning `None` for an episode stored with a length erases it.
7. rpodder renders a `number` config field (`web/src/lib/components/ProviderConfigForm.svelte:72`; the SDK's Number only has to be a finite number, `validate.rs:59`, no range) and fills a missing stored value with the field's `default` at every registration (`crates/rpodder-server/src/providers/config.rs:41`): a plugin upgrade gives existing installs 300 without admin action, and an empty field means 300.
8. rpodder keeps episodes a provider stops listing (`providers/sync.rs:371`). Podcast ids are opaque strings of 1-128 chars (`valid_plugin_id`, `sync.rs:584`). Incremental reads pass `since` (last sync minus an overlap); the first read of each UTC day and Sync now pass `since = None` (`full_read`, `sync.rs:575`). When `episodes` errs, nothing is stored and `last_synced_at` stays, so the podcast is read again at its next due time with the same `since`; the error text goes into the run's report (`Run::keep`, `sync.rs:265`), stored in `providers.last_sync_report` and shown on the plugin's card in Server settings. Only Auth, Limited, Blocked, Timeout and Crashed end the provider's cycle (`ends_cycle`, `sync.rs:146-157`); Auth also stops the plugin until the admin saves new cookies.
9. `episodes` runs in the plugin's long-lived process under the SDK host's 300 s call timeout (`rpodder-provider-sdk/src/host.rs:25`); `resolve` runs in a fresh process under rpodder's 30 s `RESOLVE_TIMEOUT` (`providers/resolve.rs:33`), after which rpodder calls `episodes(…, None)` once in the long-lived process for the new podcast (`resolve.rs:357`; a failure there is logged and the podcast is read at the next sync cycle). The SDK serves one request at a time per process (`serve.rs` handles each line before reading the next; the host locks the child per exchange), so two `episodes` calls never overlap in the plugin.
10. The plugin's `run::yt_dlp` (`src/run.rs:44-63`) always adds `--ignore-config --no-update --no-progress --cache-dir <work>/yt-dlp-cache --no-js-runtimes --js-runtimes quickjs:<path>`, `--cookies <0600 file>` when cookies are set, and spawns with `kill_on_drop(true)` (which kills the PyInstaller one-file bootloader; its unpacked child can outlive it, and the unpack directory is swept after a day by `tools::sweep`); `run::failure` (`run.rs:77`) maps yt-dlp's output with `classify` (bot check → Auth; "HTTP Error 429" → Limited; "HTTP Error 403" → Blocked; "private video", "does not exist" → BadRequest; else Internal) and logs one stderr line without URLs. `ProviderError`'s Display prefixes the kind ("authentication failed: …", `rpodder-provider-sdk/src/error.rs`).
11. rpodder's own media URL for a plugin episode carries provider, podcast and episode (`providers/media.rs:52`), so the same video in a channel podcast and a playlist podcast is two episodes with two cache entries.

## Scope

In:
- Every ytdlp episode gets `duration` (seconds) when YouTube gives one.
- New plugin setting `min_duration` (Number, default 300). With a minimum above 0, an episode is returned only once its length is known and at least the minimum; with 0, every episode is returned, with its length when known.
- `resolve` accepts `https://{www.,m.,}youtube.com/playlist?list=PL…` for a public playlist (other query parameters ignored, the id trimmed) and returns a podcast whose id is the playlist id; `episodes` serves such a podcast from the playlist.
- README: `### Getting the cookies` (per browser), `### Minimum length`, `### Playlists`, a `min_duration` row in the settings table, an updated "What it sends where"; the Cookies field's new help text; this doc as `docs/specs/length-and-playlists.md`.
- Plugin release v0.2.0 after the owner's OK: the commit is `feat: …`; the repo's auto-release workflow (`.github/workflows/auto-release.yml`) turns a `feat` on main into the minor bump, writes `Cargo.toml`, tags and releases. Nobody edits the version by hand.

Out:
- Any rpodder change. No SDK change (the plugin stays on SDK v0.2.0 and declares no icon).
- Per-podcast thresholds; exempting playlists from the threshold.
- The channel's Podcasts tab, and `watch?v=…&list=…` links (they stay a video, so the video's channel, as today).
- Removing clips stored before the upgrade.
- Unlisted and private playlists, mixes (`RD…`), Watch later (`WL`), Liked (`LL`), album (`OLAK5uy_…`), uploads (`UU…`) and too-short ids such as the existing tests' `list=PL123`: refused.
- One download for a video that two podcasts list (fact 11).

## Surfaces touched (plugin repo only)

- `src/urls.rs`: `Target::Playlist(String)`; in `parse`, the path `["playlist"]` (exactly one segment) with a `list` query value that, trimmed, passes `is_playlist_id` → `Target::Playlist(id)`, on every host in `SOURCES` except `youtu.be`. New `pub fn is_playlist_id(s: &str) -> bool`: starts with `PL`, total length 18 to 64, every byte `[A-Za-z0-9_-]`.
- `src/lengths.rs` (new): `Listing`, `Listed`, `listed`, `parse`, `Lengths`.
- `src/lib.rs`: `describe` (new field, `config_version` 2), `episodes`, `resolve` (playlist branch, BadRequest text), `playlist_podcast(json)`, `min_duration(config)`, the `lengths`, `held` and `listing_backoff` state, module docs. BadRequest texts: resolve's "not a YouTube channel or video address" becomes "not a YouTube channel, playlist or video address"; episodes' "not a YouTube channel id" becomes "not a YouTube channel or playlist id" (no test asserts either: `tests/plugin.rs:278` matches the kind only).
- `src/atom.rs`: unchanged code; `lib.rs` calls `parse_feed` once per feed, so it knows which list each episode came from (see `episodes`).
- `tests/plugin.rs`, `tests/fixtures/playlist.xml`: see Verification.
- `README.md` (see README text) and `docs/specs/length-and-playlists.md` (this doc).

## Interfaces

### Setting

```rust
ConfigField {
    key: "min_duration".into(),
    label: "Minimum length (seconds)".into(),
    kind: FieldKind::Number,
    default: Some(serde_json::json!(300)),
    help: Some("Videos shorter than this are left out of every YouTube podcast, playlists \
                included: clips, trailers, promos. 0 keeps every video. Above 0, a video \
                whose length YouTube does not give yet (a stream still live) waits until it \
                does. Values above 86400 count as 86400.".into()),
    ..ConfigField::default()
}
```
`config_version` goes from 1 to 2: the SDK documents it as "bump when `config` changes shape" (`types.rs:18`), and a new field is one; rpodder only logs it (`providers/mod.rs:385-395`). Field order: `cookies`, then `min_duration`.

```rust
/// The minimum length in whole seconds: the setting floored and clamped to
/// 0..=86_400; 300 when missing or not a finite number (defensive: rpodder
/// replaces invalid values with the default before they reach the plugin).
fn min_duration(config: &Config) -> u32
```
Reads `config.f64("min_duration")`. Unit tests build configs as the existing tests do: `Config(map)` with `map.insert("min_duration".into(), json!(…))`.

### Lengths (`src/lengths.rs`)

```rust
/// Entries read from a playlist whose Atom feed shows 15.
pub const LISTED: usize = 20;
/// Entries read from UU<x> (all uploads, Shorts included) when the channel
/// is read through its channel_id feed.
pub const LISTED_ALL_UPLOADS: usize = 60;
/// The default of `Options.listing_timeout`: the longest a listing may take
/// before it counts as failed.
pub const LISTING_TIMEOUT: Duration = Duration::from_secs(120);

/// What one flat yt-dlp run gave for the asked (video id, list) pairs.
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
    /// nothing.
    /// None when every asked id printed a line, whatever the exit code.
    pub error: Option<ProviderError>,
}

/// One flat yt-dlp run for `asked` (video id, list id) pairs, bounded by
/// `Options.listing_timeout`. `entries(list)` gives each list's count: LISTED_ALL_UPLOADS
/// for a list starting "UU" that is not "UULF"/"UULV", else LISTED.
pub async fn listed(tools: Result<&ToolPaths, ProviderError>, work: &Path,
                    cookies: Option<&str>, youtube: &str, timeout: Duration,
                    asked: &[(String, String)]) -> Listed
```
It never returns an error itself: every failure is `Listed.error`, with `complete: false`. The lists are the distinct list ids of `asked`, in first-seen order. Arguments to `run::yt_dlp` (which adds the fixed ones of fact 10): `--flat-playlist --socket-timeout 20 --extractor-retries 1 --print "%(playlist_id)s %(id)s %(duration)s" --playlist-end <n>` with `n` the largest count among the lists, then `--` and `{youtube}/playlist?list={list}` per list. `--socket-timeout` and `--extractor-retries` make a stalled run end by itself; the call is still wrapped in `tokio::time::timeout(timeout, …)` as a last bound (`Options.listing_timeout`, new field, default LISTING_TIMEOUT; tests set 1 s), which drops the future (fact 10: the bootloader is killed; a surviving child is the known one-file limit, also true of the host's 300 s timeout today). Errors:
- `tools` is `Err(e)` (install failed) or `run::yt_dlp` fails to start → `error: Some(e)`.
- Timeout → `error: Some(ProviderError::Internal("yt-dlp listing timed out".into()))`; nothing printed is kept (the output is dropped).
- Exit 0 and no valid line while `asked` is non-empty → `error: Some(ProviderError::Internal("yt-dlp listing printed nothing".into()))`, `complete: false`. (Every asked id came from that list's Atom feed, so a working listing prints at least one of them.)
- Non-zero exit and some asked id in neither `lengths` nor `without` → `error: Some(run::failure(&ran, cookies.is_some(), "lengths", first))`, `first` being the list of the first such id (the id is the logged item); the lines printed before the failure are kept in `lengths`/`without`.

```rust
/// Parses lines of `<playlist_id> <video id> <duration>`: three fields
/// separated by single spaces, the video id 11 chars (`urls::is_video_id`),
/// the duration a non-negative number floored ("123.0" → 123) or NA. Other
/// lines (warnings) are skipped. Returns (lengths, without). The first field
/// is not used beyond the format check: it shows in a test or a debug dump
/// which list printed a line.
fn parse(stdout: &str) -> (HashMap<String, u32>, HashSet<String>)
```

```rust
/// Video lengths known to this process. A length does not change, so a known
/// one stays until the map is cleared; an id with no length is asked again
/// after UNKNOWN_RETRY (a stream that was live gets one when it ends).
#[derive(Default)]
pub struct Lengths {
    known: HashMap<String, u32>,
    unknown: HashMap<String, Instant>,
}
pub const KNOWN_MAX: usize = 10_000;
pub const UNKNOWN_RETRY: Duration = Duration::from_secs(3600); // default of Options.unknown_retry

impl Lengths {
    /// The (id, list) pairs of `episodes` to ask for: id not known, and not
    /// marked unknown within `retry` of `now` (`Options.unknown_retry`, new
    /// field, default UNKNOWN_RETRY; tests may set 0). Prunes expired unknown
    /// entries.
    pub fn missing(&mut self, episodes: &[(String, String)], now: Instant, retry: Duration) -> Vec<(String, String)>;
    /// Stores a run for the `asked` pairs; printed ids that were not asked are
    /// ignored. A printed length becomes known and removes the id from
    /// `unknown` (`known` is cleared first when adding would pass KNOWN_MAX). An id
    /// printed as NA is marked unknown at `now`. An asked id that printed
    /// nothing is marked unknown only when `listed.complete`; otherwise it is
    /// left unmarked and asked again next read.
    pub fn store(&mut self, asked: &[(String, String)], listed: &Listed, now: Instant);
    pub fn get(&self, id: &str) -> Option<u32>;
}
```
`YtDlp` gains `lengths: std::sync::Mutex<Lengths>`, `held: std::sync::Mutex<HashMap<String, Instant>>` (see Held episodes) and `listing_backoff: std::sync::Mutex<Option<Backoff>>`, all locked with `.lock().unwrap_or_else(PoisonError::into_inner)` and never held across an await (`let ask = { …missing(&pairs, now, retry) };`, the await, then `{ …store(&ask, &listed, now) }`). Calls are serial (fact 9), so there are no duplicate listings.

```rust
/// Listings are not tried before `until`, after one failed. `ProviderError`
/// is not Clone (SDK error.rs:5), so the error is kept as its kind and text
/// and rebuilt for each read that meets the backoff.
struct Backoff { until: Instant, kind: BackoffKind, text: String }
enum BackoffKind { Limited, Blocked, Other }
```
From the failure `e`: `Limited(t)` → `(Limited, t)`, `Blocked(t)` → `(Blocked, t)`, anything else → `(Other, format!("lengths unavailable: {e}"))` (Display, so "lengths unavailable: authentication failed: YouTube asks …"). Rebuilt as `Limited(text)`, `Blocked(text)` or `Internal(text)`. Its length is `Options.listing_backoff: Duration` (new field, default 15 minutes; tests may set 0).

### Held episodes

rpodder's incremental `since` is the last sync minus one hour (`providers/sync.rs:42`, `:403`), so an episode held back for an unknown length would be filtered out by every later incremental read and arrive only at the next daily full read. To avoid that delay, `held` maps a video id to the instant it was first held:
```rust
/// How long an id stays held; after that it waits for a full read, as without this map.
pub const HELD_MAX: Duration = Duration::from_secs(48 * 3600);
```
- Step 2 keeps an Atom entry when `released >= since` or its id is in `held`; it first prunes entries older than HELD_MAX.
- Step 7 (min > 0): an episode dropped because its length is unknown is inserted (keeping an existing instant); an episode returned, or dropped because its known length is under the minimum, is removed.
- With min = 0 nothing is held (and the map is cleared). The map lives in memory: after a restart a held episode waits for the next full read, as before. Its size is bounded by the new videos of 48 hours.

### `episodes(config, podcast, since)`

Dispatch, in this order: `urls::is_channel_id(podcast)` → channel; `urls::is_playlist_id(podcast)` → playlist; else BadRequest "not a YouTube channel or playlist id".

```
Atom (lib.rs keeps, beside the episodes, `origin: HashMap<String, String>` video id → list):
  channel UC<x>: Atom UULF<x> → list "UULF<x>" (LISTED); when 404, Atom channel_id=UC<x> → list
                 "UU<x>" (LISTED_ALL_UPLOADS); both 404 → BadRequest "channel not found" (as today).
                 Then Atom UULV<x> as today (404 or error ignored) → list "UULV<x>" (LISTED); merged
                 by id, a duplicate keeping its first list.
  playlist PL…:  Atom playlist_id=PL… → list "PL…" (LISTED); 404 → BadRequest "playlist not found".
Steps:
  1. Atom entries as today (Shorts and views=0 skipped).
  2. `since` filter (as today, moved before the lookup), keeping held ids (see Held episodes).
  3. ask = lengths.missing(remaining (id, origin[id]) pairs, now, self.options.unknown_retry). If ask is empty, go to 6.
  4. If listing_backoff holds an `until` after now: the failure is the rebuilt backoff error; no
     run; go to 5b.
  5. listed = lengths::listed(self.tools().await, work, cookies, &self.options.youtube,
                             self.options.listing_timeout, &ask);
     lengths.store(&ask, &listed, now). If listed.error is None: clear listing_backoff; go to 6.
     Else set listing_backoff from it (until = now + Options.listing_backoff), and:
  5b. min = min_duration(config):
       - min > 0 → return Err(the failure): Limited/Blocked as they are (rpodder ends the cycle),
         anything else Internal("lengths unavailable: …"), so rpodder stores nothing for this
         podcast, keeps its `since`, records the text in the plugin's sync report, and reads it
         again when due, without stopping the plugin (fact 8). Auth never reaches rpodder from a
         listing.
       - min = 0 → log nothing more (run::failure already did) and go on: episodes lacking a
         length are returned without one (owner decision; fact 6: rpodder may then drop a stored
         length until the next good full read).
  6. duration = lengths.get(id).map(i64::from) for each episode.
  7. min = min_duration(config); if min > 0, keep only episodes with Some(d) and d >= min, updating `held`.
  8. Newest-first sort (as today).
```

Consequences, stated:
- With min > 0, an episode with no known length (printed NA: a stream still live, a members-only video, a Short in a playlist; or not printed by a complete listing) is not returned. It stays held (see Held episodes), so the first read that knows its length returns it, even past `since`; after 48 hours, or after a plugin restart, it waits for the next full read (the first of each UTC day, or Sync now). A members-only video never arrives (it could not be downloaded without membership anyway). With min = 0 it is returned without length.
- While listings fail and min > 0, the podcasts that need one are not updated (with min = 0 they are, without new lengths); the plugin's sync report on its card says "lengths unavailable: …" (for example "authentication failed: YouTube asks this server to sign in: paste a cookies.txt in the plugin's settings"). After one failure, listings are not tried again for 15 minutes, so a blocked or signed-out server costs one yt-dlp run per 15 minutes, not one per podcast. Downloads need the same cookies, so such a server could not play the episodes either. Reads whose episodes all have known lengths are unaffected. A failed install of the pinned yt-dlp (GitHub unreachable) is a listing failure too. A bot check in the listing shows as that text on the plugin's card, not as the Auth state that stops the plugin (media and resolve still report Auth). On an upgraded server without cookies where YouTube also blocks the listing, the default 300 stops YouTube podcasts from updating until the admin pastes cookies or sets 0 (accepted under the override; the README says it, and the real-world test records which way it goes).
- The first read rpodder makes right after a user adds a channel or playlist (fact 9) follows the same rules: when the listing fails, the new podcast stays empty until the next sync cycle reads it; the user sees an empty podcast, only the admin's card has the reason (accepted under the override).
- Episodes already stored get a length only from a read that lists them: in practice the next full read, while they are among the Atom feed's 15. Older stored episodes keep no length.
- `since` compares the video's upload date (fact 1): an older video added to a playlist later is filtered out by incremental reads and arrives at the next full read.

### `resolve(config, url)` for a playlist

`urls::Target::Playlist(id)` → `self.dump(config, &["--flat-playlist", "--playlist-end", "1"], &format!("{youtube}/playlist?list={id}"), &id)`.
- `Err(BadRequest(_))` from `dump` (private, deleted or unknown: classify's "private video", "does not exist", …) → `BadRequest("not a public YouTube playlist")`; other kinds pass through.
- `Ok(json)` with `json["availability"]` not exactly `"public"` (missing, `"unlisted"`, `"private"`, …) → `BadRequest("not a public YouTube playlist")`. Reason: `dump` runs with the admin's cookies, which can read that account's private and unlisted playlists, and the podcast rpodder stores is visible to every user of the plugin.
- Then `self.feed(("playlist_id", &id))` (the Atom feed, no cookies): `Ok(None)` (404, as for a private playlist, fact 1) → `BadRequest("not a public YouTube playlist")`; `Err(e)` → `e`. A second guard that does not depend on yt-dlp's badge reading.
- Otherwise `playlist_podcast(&json).ok_or(BadRequest("not a YouTube playlist"))`.

```rust
/// The podcast of a playlist, from yt-dlp's flat JSON for it.
fn playlist_podcast(json: &serde_json::Value) -> Option<ProviderPodcast>
```
- `id`: `json["id"]` passing `is_playlist_id`, else None.
- `title`: `json["title"]` trimmed and non-empty, else None.
- `author`: first non-empty trimmed of `json["channel"]`, `json["uploader"]`; None when neither.
- `description`: `json["description"]` or "".
- `image`: `avatar(&json["thumbnails"])` (the existing helper: `avatar_uncropped`, else the largest square https one; for fact 4 the 720 px square); None otherwise, and rpodder shows its fallback cover.
- `link`: `https://www.youtube.com/playlist?list=<id>` (always `SITE`, as `channel_podcast` does).
- `language`: None.

## UX flow

1. The admin upgrades the plugin to v0.2.0 in Server settings → Providers. rpodder logs `config 1 → 2` and stores `min_duration: 300`. The plugin's settings show "Minimum length (seconds)" = 300.
2. Next read of a channel: new episodes come with their length, which the podcast page shows (rpodder unchanged); videos under 5 minutes stop arriving. Stored episodes get a length at the next full read while they are among the feed's 15.
3. A user pastes `https://www.youtube.com/playlist?list=PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4&si=x` in Add feed → rpodder asks the plugins whose `sources` match → a podcast "Lex Fridman Podcast" by "Lex Fridman", square cover; its episodes with lengths come with rpodder's first read (or the next cycle, see Consequences). A playlist whose items are all shorter than the minimum gives an empty podcast; the README and the setting's help say the minimum applies to playlists too. An unlisted or private playlist is refused with "not a public YouTube playlist".
4. The admin sets 0 → the next reads return short videos too; short ones older than `since` arrive at the next full read.

## Auth & ownership / gpodder compatibility / privacy

No rpodder route, API or auth change. Privacy: a playlist is accepted only when yt-dlp reports it `public` and its Atom feed answers without cookies, so the admin's cookies cannot turn a private playlist into a podcast every user of the plugin sees. An unlisted playlist's Atom feed probably answers like a public one, so for unlisted playlists the badge is the only guard; the real-world test resolves an unlisted playlist (with cookies) and the release waits if it is accepted. A playlist made unlisted after it was added keeps being read (with the admin's cookies when set); stated in the README limits. Cookies stay a 0600 file passed by path (fact 10), also for the listing call. No URL, title or cookie value reaches logs: the new log line is `run::failure`'s, which names a playlist id and the reason; the Internal error text carries the same reason.

## Data & migrations

None. Plugin state is in memory: `Lengths` and the listing backoff.

## Build variants & footprint

- yt-dlp runs only when a read still has, after `since`, an episode with no known length and no fresh unknown mark: in practice once per new video (a daily full read lists only ids not yet known), once per podcast's first read after a plugin restart (N podcasts → N serial runs of seconds each on a Pi, spread over the cycle as rpodder reads them), at most hourly per podcast while a video has no length, and at most once per 15 minutes while listings fail. Reads are serial (fact 9). yt-dlp_linux unpacks about 87 MB into TMPDIR per run (known, `src/tools.rs:25`; TMPDIR is the work dir (set by the host); each run unpacks into its own `.run-*.tmp` there, removed when the run ends, a timeout included (`src/run.rs` `RunTmp`)); on a Pi a flat run takes seconds; `listing_timeout` (120 s) bounds a hung one well inside the host's 300 s.
- `held`: ids of 48 hours of new videos at most.
- `Lengths`: at most 10 000 known ids (well under 1 MB).
- Resolving a playlist: one yt-dlp run, as a channel resolve today, inside 30 s.

## Failure modes

| Case | Result |
|---|---|
| Listing fails (network, install, unknown yt-dlp error, bot check, timeout) | min > 0: Err Internal "lengths unavailable: …" (Limited/Blocked kept), read again when due. min = 0: episodes returned, those without a known length without one. Either way: lengths printed before the failure are kept (none after a timeout), and no listing for 15 min. |
| Non-zero exit but every asked id printed a line | Not a failure: the printed lines are used. |
| Non-zero exit after some lines (a 429 on a later page) while asked ids are unprinted | A failure (row above); the unprinted ids stay unmarked and are asked again next read. |
| Exit 0 and no valid line | A failure (first row). |
| A video printed NA (live now, members-only, a Short in a playlist), or not printed by a complete listing | Unknown for an hour. min > 0: held back (Held episodes), returned by the first read that knows its length. min = 0: returned without length. |
| `min_duration` negative / above 86 400 | 0 / 86 400. |
| Playlist unlisted, private, deleted or unknown | Resolve: BadRequest "not a public YouTube playlist" (badge not `public`, yt-dlp error, or Atom 404). Episodes: Atom 404 → BadRequest "playlist not found". |
| First read after resolve fails | rpodder logs it; the podcast is read at the next cycle (fact 9). |
| Oldest-first playlist | The feed and the listing both show its first entries, so new episodes never appear. README limit; follow-up. |

## Verification criteria

Unit tests (`cargo test`):
- `lengths::parse`: `PLx abcdefghijk 3600` → length; `NA` → in `without`; `123.0` → 123; warning lines, a 10-char id, a negative number skipped.
- `min_duration`: missing → 300, 0 → 0, -5 → 0, 12.7 → 12, 1e9 → 86 400, `json!("60")` → 300 (a string is not a number, so the default applies).
- `urls::parse`: `/playlist?list=PL…` with an 18-char and a 34-char id on www., m. and bare youtube.com → Playlist; `&si=x&index=2` ignored; `list=%20PL…%20` trimmed; `list=RD…`, `WL`, `LL`, `OLAK5uy_…`, `UU…`, `PL123`, a 17-char PL id, `/playlist/extra?list=PL…` → None; `watch?v=<id>&list=PL…` → Video. The existing `everything_else_is_refused` (with `list=PL123`) stays as it is.
- `playlist_podcast`: the fact 4 JSON shape → title "Lex Fridman Podcast", author "Lex Fridman", the 720 px image, the link; a non-PL id → None; no square thumbnail → image None.
- `Lengths`: a known id is not missing; an NA id is missing again only after UNKNOWN_RETRY (pass `now`); an asked id not printed by a `complete` listing is marked unknown; after a listing with `complete: false` it is missing again at once; ids printed before a failure are kept; a printed id that was not asked is ignored; a length printed for an id marked unknown removes the mark; `known` is cleared when it would pass KNOWN_MAX.

Integration tests (`tests/plugin.rs`). The fake yt-dlp script's dispatch, in this order, after the existing `mode` handling (`bot` prints the bot-check line and exits 1 for every call; `big` exits 0):
1. arguments contain both `--flat-playlist` and `--print` (a listing; media's `--print after_move:%(ext)s` has no `--flat-playlist`): if the file `lengths-sleep` exists, `sleep "$(cat lengths-sleep)"` first; then `cat lengths.txt` (nothing when absent); then if the file `lengths-exit` exists, `exit "$(cat lengths-exit)"` (with optional stderr from `lengths-stderr`, `cat`ed to stderr first), else exit 0.
2. arguments contain `-J` and a `playlist?list=` URL: if `playlist-stderr` exists, `cat` it to stderr and exit 1; else `cat playlist.json`.
3. the existing branches (`--flat-playlist` → `cat channel.json`, `-J` → the video JSON, `-o` → the media file).
A listing run is counted by the lines of `args.txt` equal to `%(playlist_id)s %(id)s %(duration)s` (that argument only appears in listing runs); the URLs a run asked for are the `args.txt` lines starting with `<server>/playlist?list=` after it. Lines of `lengths.txt` are built in the test with the real ids, for example `format!("UULF{} WN5O4vWCa54 3600", &CHANNEL[2..])`. Fixture: the body of `Fixture::new(youtube)` (tests/plugin.rs:51) moves into a new `Fixture::with_options(youtube, edit: impl FnOnce(&mut Options))`, which builds the `Options` as today plus `listing_backoff: Duration::ZERO` and `unknown_retry: Duration::ZERO`, then calls `edit` on it before `YtDlp::with_options`; `new(youtube)` is `with_options(youtube, |_| {})`. Config: `config(cookies)` (tests/plugin.rs:101) becomes `config_with(cookies, None)`, and the new `fn config_with(cookies: Option<&str>, min_duration: Option<f64>) -> Config` inserts `"min_duration": json!(m)` when given (no key means the 300 default). Fixture facts: the merged channel result is `["WN5O4vWCa54", "LIVEpast001", "fpQcDQJQLhg"]`; list `UULF<uploads>` holds WN5O4vWCa54 and fpQcDQJQLhg, list `UULV<uploads>` holds LIVEpast001 (fpQcDQJQLhg is in both feeds and keeps UULF).
- `episodes_have_lengths_and_short_ones_are_left_out`: `UULF… WN5O4vWCa54 3600`, `UULV… LIVEpast001 120`, `UULF… fpQcDQJQLhg NA`; default config → only WN5O4vWCa54, with `duration: Some(3600)`.
- `the_minimum_is_inclusive`: WN5O4vWCa54 300, fpQcDQJQLhg 299, LIVEpast001 3600, `min_duration: 300` → `["WN5O4vWCa54", "LIVEpast001"]`.
- `min_duration_zero_keeps_every_video`: the first test's lines with `min_duration: 0` → all three; 3600, 120, None.
- `lengths_are_listed_once_per_video`: all three with lengths ≥ 300; two reads; one listing run. Its arguments have the pairs `--playlist-end 20`, `--socket-timeout 20`, `--extractor-retries 1`, the flag `--flat-playlist`, and `--` followed only by the two `…/playlist?list=UULF…` and `…/playlist?list=UULV…` URLs; with cookies in the config (`config_with(Some(COOKIES), None)`) the run has `--cookies` and `--ignore-config`.
- `no_listing_when_since_leaves_nothing`: `since` = 2026-12-01 (after every fixture date) → empty, no listing run.
- `an_id_outside_the_listing_is_unknown_not_asked_again`: `lengths.txt` has only `UULF… WN5O4vWCa54 3600` and `UULV… LIVEpast001 3600` → fpQcDQJQLhg left out with 300; a second read runs no listing.
- `a_failed_listing_waits_only_with_a_minimum`: `Fixture::with_options(…, |o| o.listing_backoff = 15 min)`, `lengths-exit` = 1, no `lengths.txt`. With 300: Err(Internal(t)), t starting "lengths unavailable: "; a second read at once → the same error and no new listing run (backoff). Then, same plugin, with `min_duration: 0`: Ok with all three ids, every `duration` None, and still no new listing run.
- `a_listing_that_times_out_keeps_nothing`: `with_options(…, |o| o.listing_timeout = 1 s)`, `lengths.txt` with all three lines, `lengths-sleep` = 5 → with 300: Err(Internal) containing "timed out"; then remove `lengths-sleep` → the next read lists all three again (nothing was kept).
- `an_exit_zero_with_no_line_is_a_failure`: `lengths.txt` absent, exit 0 → with 300: Err(Internal) containing "printed nothing"; with 0: Ok, all three without length.
- `a_held_episode_arrives_past_since`: read 1 (`since` None): WN5O4vWCa54 3600, LIVEpast001 3600, fpQcDQJQLhg NA → fpQcDQJQLhg left out. Then `lengths.txt` gets `UULF… fpQcDQJQLhg 1800` and read 2 runs with `since` = 2026-12-01 (after every fixture date) → `["fpQcDQJQLhg"]` with 1800. A third read with the same `since` → empty (no longer held).
- `a_bot_check_in_the_listing_does_not_stop_the_plugin`: `lengths-exit` = 1, `lengths-stderr` = "ERROR: [youtube:tab] UULF…: Sign in to confirm you’re not a bot." (the `mode` file absent, so other calls are unaffected) → Err(Internal(t)), t contains "sign in", not Auth.
- `limited_passes_through`: `lengths-exit` = 1, `lengths-stderr` = "ERROR: … HTTP Error 429: Too Many Requests" → Err(Limited).
- `a_partial_listing_keeps_what_answered`: `lengths.txt` with only the two UULF lines, `lengths-exit` = 1 → Err(Internal); then (backoff 0 from `Fixture::new`) remove `lengths-exit`, write all three lines → WN5O4vWCa54 and fpQcDQJQLhg returned with LIVEpast001, and the second run asked only for the `UULV…` URL.
- `the_channel_feed_fallback_lists_all_uploads`: the existing fallback setup (`tests/plugin.rs:326`, channel `UCfallbackchannel0000000`, no UULF or UULV mock, so both 404) with `UUfallbackchannel0000000 WN5O4vWCa54 3600` and `UUfallbackchannel0000000 fpQcDQJQLhg 3600` → both returned; the run asked for `…/playlist?list=UUfallbackchannel0000000` with `--playlist-end` `60`.
- `resolve_a_playlist`: the Atom feed `/feeds/videos.xml?playlist_id=PLtest0000000000000000000000000000` is mocked with `playlist.xml` (200). `playlist.json` is:
  ```json
  {"_type": "playlist", "id": "PLtest0000000000000000000000000000", "title": "Lex Fridman Podcast",
   "description": "Conversations about AI, science and history.", "availability": "public",
   "channel": "Lex Fridman", "channel_id": "UCSHZKyawb77ixDdsGog4iWA", "uploader": "Lex Fridman",
   "thumbnails": [
     {"url": "https://i9.ytimg.com/pl_c/PLtest0000000000000000000000000000/studio_square_thumbnail.jpg?sqp=a", "height": 240, "width": 240, "id": "0", "resolution": "240x240"},
     {"url": "https://i9.ytimg.com/pl_c/PLtest0000000000000000000000000000/studio_square_thumbnail.jpg?sqp=b", "height": 480, "width": 480, "id": "1", "resolution": "480x480"},
     {"url": "https://i9.ytimg.com/pl_c/PLtest0000000000000000000000000000/studio_square_thumbnail.jpg?sqp=c", "height": 720, "width": 720, "id": "2", "resolution": "720x720"}],
   "entries": []}
  ```
  (shape from a real run; the `sqp=c` URL is the 720 px image the `playlist_podcast` unit test expects too) → the podcast; with `availability: "unlisted"` → BadRequest "not a public YouTube playlist"; `playlist-stderr` = "ERROR: [youtube:tab] PLtest…: YouTube said: The playlist does not exist." → BadRequest "not a public YouTube playlist"; `mode` = `bot` → Auth; `availability` key removed → BadRequest "not a public YouTube playlist"; `public` badge but the unmocked id `PLnofeed00000000000000000000000000` in both the URL and the JSON (Atom 404) → BadRequest "not a public YouTube playlist"; with cookies (`config_with(Some(COOKIES), None)`) the success case still resolves, the `-J` run has `--cookies`, and the request wiremock received for the Atom feed has no `cookie` header.
- `episodes_of_a_playlist`: new fixture `tests/fixtures/playlist.xml`: an Atom feed for `PLtest0000000000000000000000000000` with three entries `PLvideo0001`, `PLvideo0002`, `PLvideo0003`, published 2026-11-28, 2026-11-27 and 2026-11-26 at 20:00:00Z, views 100 each, `link` hrefs `https://www.youtube.com/watch?v=<id>`; lengths 1800, 60, 2400 (list `PLtest…`) → `["PLvideo0001", "PLvideo0003"]` with lengths; an unmocked playlist id `PLmissing000000000000000000000000` → BadRequest "playlist not found".
- Existing tests that start running the fake through the listing: `episodes_from_the_long_form_and_live_playlists` (`:284`) and `episodes_fall_back_to_the_channel_feed` (`:326`) write a `lengths.txt` with 3600 for each of their ids (`:284`: `UULF{CHANNEL[2..]} WN5O4vWCa54 3600`, `UULF{CHANNEL[2..]} fpQcDQJQLhg 3600`, `UULV{CHANNEL[2..]} LIVEpast001 3600`; `:326`: `UUfallbackchannel0000000 <id> 3600` for each id), so their assertions stay as they are; `media_refuses_an_id_that_is_not_a_video_id` and `resolve_refuses_other_addresses_without_running_yt_dlp` keep asserting an empty `args.txt`.
- `describe_is_valid_and_media_with_sources` extended: the cookies field's `help` ends with `https://github.com/thekoma/rpodder-provider-ytdlp#getting-the-cookies`; `config_version == 2`, fields `["cookies", "min_duration"]` in order, the new field `kind == FieldKind::Number` with default 300, `validate_describe` passes.

Real-world, before the release (plugin built for linux in Docker with the repo's release build):
1. `docker run -d --name rpodder-ytdlp-v020 -p 3011:3005 -v rpodder-ytdlp-v020-data:/data ghcr.io/thekoma/rpodder:2026.12.1-rc.2` (a throwaway container and volume of its own; never the demo on :3009, never another session's container). Create an admin with `docker exec rpodder-ytdlp-v020 rpodder user create <name> <generated password> --admin`.
2. Put the built binary where the image looks for installed plugins (the plugins directory under the persistence path, read from the image's config before copying) with `docker cp`, as for the tessere walk plugin, and enable it in Server settings → Providers; or install v0.1.1 from its release first and replace the binary, to see the `config 1 → 2` step.
3. With cookies (the owner's, pasted by the owner in the browser; never typed by a tool): add Lex Fridman's channel and the playlist `PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4`. Pass: the podcast pages show lengths; no episode under 5 minutes; the playlist appears with its square cover; setting 0 brings short videos back at the next Sync now.
4. An unlisted playlist (the owner's, if they have one) pasted in Add feed. Pass: refused with "not a public YouTube playlist". If it is accepted, the release waits and the owner decides.
5. Without cookies: Sync now. Record which outcome happens: lengths arrive, or the card shows "lengths unavailable: …" with the plugin still enabled. Both keep the release going; the README's Minimum length text is checked against what happened.
6. Remove the container and its volume at the end (they are this test's own).

CI: the plugin's ci.yml (fmt, clippy `--all-targets -D warnings`, test).

## README text

In `## Settings`, the table gets the row `| \`min_duration\` | number | no (default 300) | Minimum length (seconds) |` after the `cookies` row. The order of the subsections becomes `### Cookies`, `### Getting the cookies`, `### Minimum length`.

`## What it sends where`, first bullet, becomes: "To `www.youtube.com`: the Atom feeds of each channel or playlist at every sync (two per channel, three when the long-form playlist is missing, one per playlist), one quick yt-dlp listing of the same playlists when a new video's length is not known yet, and the pages yt-dlp reads for `resolve` and `media`. yt-dlp then downloads the audio from YouTube's media servers."

After `### Getting the cookies`, a new `### Minimum length`:

> Lengths come from a quick yt-dlp listing of the same playlists the Atom feeds read, once per new video. *Minimum length (seconds)*, 300 by default, leaves out shorter videos (clips, trailers, promos) in every YouTube podcast, playlists included; 0 keeps every video. Above 0, a video whose length is not known yet (a stream still live) waits until it is. If the listing fails (or the pinned yt-dlp cannot be installed) and the minimum is above 0, the podcast is not updated and the plugin's card says why; with 0, new videos arrive without a length, and a length already shown may disappear until the next good daily read. Listings are tried again after 15 minutes. A Short inside a playlist has no length in the listing, so above 0 it is left out. A server without cookies where YouTube also blocks the listing keeps its YouTube podcasts still until cookies are pasted or the minimum is 0.

The Cookies field's help becomes: "A cookies.txt in Netscape format, exported from a private window signed in to a separate YouTube account. YouTube asks most servers to sign in; without cookies downloads fail. How to export them: https://github.com/thekoma/rpodder-provider-ytdlp#getting-the-cookies" (rpodder shows help as plain text, so the address is written out).

In `### Cookies`, step 2 becomes "Export its cookies as described in [Getting the cookies](#getting-the-cookies)." and, right after `### Cookies`, a new `### Getting the cookies`:

> The same steps in every browser, from yt-dlp's wiki: open a private window, sign in to YouTube with the separate account, open `https://www.youtube.com/robots.txt` in the same tab (so no YouTube page keeps refreshing the cookies), export the youtube.com cookies, then close the window without signing out.
>
> <details><summary>Chrome (and Edge, Brave)</summary>
>
> 1. Install *Get cookies.txt LOCALLY* from the Chrome Web Store.
> 2. In `chrome://extensions`, open its Details and turn on **Allow in Incognito**.
> 3. Open an incognito window (⌘⇧N / Ctrl+Shift+N), sign in to YouTube, go to `https://www.youtube.com/robots.txt`.
> 4. Click the extension, keep the Netscape format, and **Export** (or **Copy**). Close the window.
> </details>
>
> <details><summary>Firefox</summary>
>
> 1. Install *Get cookies.txt LOCALLY* from addons.mozilla.org (the same open-source extension as for Chrome).
> 2. In `about:addons`, open the extension and set **Run in Private Windows** to Allow.
> 3. Open a private window (⌘⇧P / Ctrl+Shift+P), sign in to YouTube, go to `https://www.youtube.com/robots.txt`.
> 4. Click the extension, keep the Netscape format, and export or copy the cookies. Close the window.
> </details>
>
> <details><summary>Safari</summary>
>
> Safari has no extension that exports a cookies.txt from a private window. Do this one step in Chrome or Firefox (above); the cookies work whichever browser you use day to day.
> </details>

Before writing it, the implementer checks the extension names and the button labels against the current Chrome Web Store and addons.mozilla.org pages; a label that differs is written as the store shows it.

Under `## How it works`, a new `### Playlists`:

> Paste a public playlist link (`https://www.youtube.com/playlist?list=PL…`) in Add feed to follow one show of a channel that has several. Unlisted and private playlists are refused (an unlisted one by the visibility yt-dlp reads, a private one also by its feed); a playlist made unlisted after it was added keeps being read. The playlist must list its newest videos first, as podcast playlists do; for an oldest-first playlist new episodes do not appear. A video added to a playlist long after its upload shows up at the next daily full read.

And at the end of `## How it works`: "Design: [docs/specs/length-and-playlists.md](docs/specs/length-and-playlists.md)."

## Out-of-scope follow-ups

- Clips stored before the upgrade stay (rpodder keeps unlisted episodes).
- Per-podcast minimum length, or exempting playlists (per-podcast options in SDK + rpodder).
- The channel's Podcasts tab offered when a channel is added.
- Oldest-first playlists; unlisted playlists.
- One download for a video two podcasts list.
- A cookie guide in rpodder's plugin form that picks the visitor's browser (Chrome, Firefox, Safari): needs a richer help field in the SDK (v0.4.0), mocks and UI in rpodder (owner decision 2026-12-05: after this release).
