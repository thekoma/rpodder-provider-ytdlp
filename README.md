# rpodder-provider-ytdlp

YouTube channels and playlists as podcasts for [rpodder](https://github.com/thekoma/rpodder), as a provider plugin. A user pastes a channel's or a playlist's address in rpodder's **Add feed**. The plugin then lists the newest videos as episodes, with their length, leaving out videos shorter than a minimum (clips, promos). When someone plays one, it downloads the audio with [yt-dlp](https://github.com/yt-dlp/yt-dlp) into rpodder's episode cache. The podcast is shared like an RSS one: everyone the admin allows can subscribe to it.

The binary `rpodder-provider-ytdlp` serves the contract of [`rpodder-provider-sdk`](https://github.com/thekoma/rpodder-provider-sdk) (contract 1) over stdin and stdout.

## What it needs

- **An rpodder with provider media support**: `media` answered with a file, `resolve` for Add feed, and multi-line secret fields. rpodder 2026.12.0 doesn't have it yet; this section will name the first release that does.
  - An older rpodder that loads plugins can install this one, but users can't add channels and nothing plays.
  - It also shows the cookies field as a one-line password input, which can't hold a cookies.txt.
- **The episode cache on**: `RPODDER_CACHE_BACKEND=disk` or `s3`, and the cache switch on in **Server settings**. rpodder keeps the downloaded audio there and serves it from there.
- **Linux on x86_64 or aarch64**, where rpodder runs: those are the only builds of yt-dlp and QuickJS-NG the plugin pins.
- **Free space in the plugin's work dir**: about 38 MB for yt-dlp and QuickJS-NG, kept there, plus about 87 MB for each yt-dlp run in progress. yt-dlp's one-file build unpacks itself there for each run and removes the copy when the run ends.

## Install

1. In rpodder, open **Server settings**, then **Install from GitHub**, and enter `thekoma/rpodder-provider-ytdlp`. rpodder downloads the release binary for its platform.
2. Enable the plugin and choose who may use it.
3. Paste a cookies.txt in **Cookies** (see below). Most servers need it.
4. Users paste a channel's address in **Add feed**:
   - a handle (`https://www.youtube.com/@name`);
   - `/channel/UC…`, `/c/name` or `/user/name`;
   - any video link (`watch?v=`, `youtu.be/`, `shorts/`, `live/`), which adds the video's channel.

On its first `check`, the plugin downloads yt-dlp and QuickJS-NG (about 38 MB) from their GitHub releases.

## Settings

| Key | Kind | Required | Label |
|---|---|---|---|
| `cookies` | secret, multi-line | no | Cookies (cookies.txt) |
| `min_duration` | number | no (default 300) | Minimum length (seconds) |

### Cookies

YouTube asks most servers, and nearly every datacenter address, to sign in ("confirm you're not a bot"). yt-dlp then needs a browser's YouTube cookies.

1. Use a separate Google account, not your own: YouTube may flag an account that downloads.
2. Sign in to YouTube in a private window, then export its cookies in Netscape format (the `cookies.txt` format), as described in [Getting the cookies](#getting-the-cookies).
3. Close the private window without signing out. Signing out invalidates the cookies.
4. Paste the whole file in **Cookies** and save.

How the plugin handles them:

- `check` refuses text that isn't a cookies.txt and names the first bad line by number only.
- For each yt-dlp run, the plugin writes the cookies to a file only the plugin's user can read (mode 0600), named for that run, and removes it when the run ends. Copies left by a killed run are removed after a day.
- The cookies never appear on a command line, in an error or in a log line.
- When YouTube still asks to sign in, the plugin answers `auth`, and rpodder stops the plugin until the admin saves new cookies.
- yt-dlp refreshes the cookies during a run, and the refreshed copy is lost when the run ends. So the pasted cookies age at YouTube's pace, and you export them again when YouTube refuses them.

### Getting the cookies

The same steps in every browser, from yt-dlp's wiki: open a private window, sign in to YouTube there with the separate account, open `https://www.youtube.com/robots.txt` in the same tab, export the youtube.com cookies, then close the window without signing out.

Why a private window: the cookies you export are signed in all the same, since you sign in inside it. But a normal window with YouTube open keeps replacing its cookies, and the exported copy stops working soon after. A private window closed right after the export leaves them valid much longer, and the robots.txt page keeps YouTube from replacing them while you export.

The extension below is *Get cookies.txt LOCALLY*: open source, and "locally" means it saves the file on your computer and sends it nowhere. Avoid the older *Get cookies.txt*, which was reported as malware.

Export only youtube.com: on the robots.txt tab, use **Export** (it saves `www.youtube.com_cookies.txt`) or **Copy**. **Export All Cookies** takes every site you are signed in to: more than YouTube needs, and too large for the field (at most 65,536 characters).

<details><summary>Chrome</summary>

1. Install *Get cookies.txt LOCALLY* from the Chrome Web Store.
2. In `chrome://extensions`, open its **Details** and turn on **Allow in Incognito**.
3. Open an incognito window (⌘⇧N / Ctrl+Shift+N), sign in to YouTube, go to `https://www.youtube.com/robots.txt`.
4. Click the extension, keep the Netscape format, and press **Export** or **Copy**, not **Export All Cookies**. Close the window.

Edge and Brave install Chrome Web Store extensions too. In Edge the page is `edge://extensions` and the switch **Allow in InPrivate**, for an InPrivate window; in Brave the page is `brave://extensions` and the switch **Allow in Private**, for a private window.
</details>

<details><summary>Firefox</summary>

1. Install *Get cookies.txt LOCALLY* from addons.mozilla.org.
2. In `about:addons`, open the extension and set **Run in Private Windows** to **Allow**.
3. Open a private window (⌘⇧P / Ctrl+Shift+P), sign in to YouTube, go to `https://www.youtube.com/robots.txt`.
4. Click the extension, keep the Netscape format, and press **Export** or **Copy**, not **Export All Cookies**. Close the window.
</details>

<details><summary>Safari</summary>

Safari has no extension that exports a cookies.txt from a private window. Do this one step in Chrome or Firefox (above): the cookies work whichever browser you use day to day.
</details>

### Minimum length

Lengths come from a quick yt-dlp listing of the same playlists the Atom feeds read, once per new video. *Minimum length (seconds)*, 300 by default, leaves out shorter videos (clips, trailers, promos) in every YouTube podcast, playlists included; 0 keeps every video.

- Above 0, a video whose length is not known yet (a stream still live) waits until it is, and arrives with the first read that knows it.
- If the listing fails (or the pinned yt-dlp cannot be installed) and the minimum is above 0, the podcast is not updated and the plugin's card says why. With 0, new videos arrive without a length, and a length already shown may disappear until the next good daily read. Listings are tried again after 15 minutes.
- A Short inside a playlist has no length in the listing, so above 0 it is left out.
- A server without cookies where YouTube also blocks the listing keeps its YouTube podcasts still until cookies are pasted or the minimum is 0.
- Videos rpodder stored before the upgrade stay, clips included.
- Raising the minimum later does not remove videos already stored; it applies to the videos that arrive after it.

## How it works

- **`episodes`**: reads two of the channel's Atom feeds (one for a playlist). Each has the newest 15 entries. A quick yt-dlp listing of the same playlists (`--flat-playlist`, no JavaScript) adds each new video's length, once per video.
  - **Long-form videos**: the playlist `UULF` + the channel id after `UC`. If YouTube has no such playlist, the plugin reads the channel feed instead (`channel_id=UC…`) and skips its Shorts. The channel feed mixes videos, Shorts and lives, so on a channel that posts many Shorts it can hold one video or none.
  - **Past live streams**: the playlist `UULV` + the same part, merged in when it exists, since many podcasts publish episodes as streams.
  - The plugin skips entries nobody has watched yet, which are scheduled streams and premieres. They appear once they've aired, at rpodder's next full read (at least once a day), while they're still among the newest 15 of their feed.
  - Each episode links to its `watch?v=` page, is typed `audio/mp4`, and has no audio URL, so rpodder asks for `media` when someone plays it.
- **`resolve`**: turns a pasted address into its channel, or a playlist address into the playlist. It runs `yt-dlp -J --flat-playlist --playlist-end 1` on the channel's videos page, preceded by one `-J` on the video for a video link. The podcast gets the channel's name, description and avatar.
- **`media`**: runs yt-dlp for one video and writes the audio straight to the file rpodder names.
  - It picks the best m4a audio (`bestaudio[ext=m4a]`, then any AAC, then any audio).
  - It passes rpodder's limits as `--limit-rate` and `--max-filesize`.
  - It checks the file's size and type afterwards.
  - YouTube serves this audio as DASH m4a, which browsers and podcast apps play.
- **`podcasts`**: empty. Every podcast comes from Add feed.

The plugin calls yt-dlp with these options:

- `--ignore-config --no-update`;
- its cache in the work dir;
- `--no-js-runtimes --js-runtimes quickjs:<path>`, the JavaScript runtime YouTube's pages need;
- `--` before every address, so a pasted value can never become an option.

### Playlists

Paste a public playlist link (`https://www.youtube.com/playlist?list=PL…`) in Add feed to follow one show of a channel that has several. The podcast gets the playlist's title, the channel's name and the playlist's square cover.

- Unlisted and private playlists are refused: an unlisted one by the visibility yt-dlp reads, a private one also by its feed. A playlist made unlisted after it was added keeps being read.
- The playlist must list its newest videos first, as podcast playlists do. For an oldest-first playlist new episodes do not appear.
- A video added to a playlist long after its upload shows up at the next daily full read.

Design: [docs/specs/length-and-playlists.md](docs/specs/length-and-playlists.md).

### The pinned tools

| Tool | Version | Asset (x86_64 / aarch64) |
|---|---|---|
| yt-dlp | 2026.11.23 | `yt-dlp_linux` / `yt-dlp_linux_aarch64` |
| QuickJS-NG | v0.18.0 | `qjs-linux-x86_64` / `qjs-linux-aarch64` |

`src/tools.rs` pins each asset's version and sha256. The plugin installs each tool on first use:

1. It downloads the asset into `bin/` in its work dir.
2. It checks the sha256 and the size (at most 256 MB).
3. It renames the file into place under a versioned name, so a crashed download never leaves a usable file.
4. It removes older versions.

Only `check`, in rpodder's long-lived plugin process, runs `yt-dlp --version`, once, and logs `ytdlp: yt-dlp <version> runs`.

### Errors

| What happens | The plugin returns |
|---|---|
| YouTube asks to sign in ("not a bot"), or yt-dlp can't load the cookies | `auth`, which stops the plugin until new cookies are saved; in a length listing, `internal` "lengths unavailable: …" instead, which does not stop it |
| The pasted cookies aren't a cookies.txt (`check`) | `auth`, naming the line number |
| Age-restricted, members-only, private, upcoming or removed video; no audio format | `bad_request` |
| The file would exceed rpodder's limit | `bad_request`: "too large" |
| An address that isn't a YouTube channel, playlist or video | `bad_request` |
| A playlist that isn't public | `bad_request`: "not a public YouTube playlist" |
| A playlist's feed is gone (404) | `bad_request`: "playlist not found" |
| The length listing fails and the minimum is above 0 | `internal`: "lengths unavailable: …" (`limited` / `blocked` for HTTP 429 / 403) |
| Neither the long-form playlist nor the channel feed exists (404) | `bad_request`: "channel not found" |
| HTTP 429 | `limited` |
| HTTP 403 | `blocked` |
| Anything else | `internal`: "yt-dlp failed" |

For an `internal` failure, the plugin logs yt-dlp's first `ERROR` line to stderr, with every URL replaced, so signed media addresses never reach the log. yt-dlp's raw output never leaves the plugin.

## What it sends where

- To `www.youtube.com`: the Atom feeds of each channel or playlist at every sync (two per channel, three when the long-form playlist is missing, one per playlist), one quick yt-dlp listing of the same playlists when a new video's length is not known yet, and the pages yt-dlp reads for `resolve` and `media`. yt-dlp then downloads the audio from YouTube's media servers.
- To `github.com`: the yt-dlp and QuickJS-NG downloads, on first use and after an update.
- The feed requests carry the User-Agent `rpodder-provider-ytdlp/<version> (+https://github.com/thekoma/rpodder-provider-ytdlp)`. yt-dlp sends its own.

## YouTube's terms

YouTube's Terms of Service don't allow downloading videos without YouTube's permission. Whether running this plugin is acceptable for a given instance and its channels is between the admin and YouTube. The plugin is meant for channels its users may listen to.

## Versions and releases

Plain semver, from the commit messages (Conventional Commits). After each push to `main`, the `auto-release` workflow tags the next version: a `feat` makes a minor release, a `fix` a patch release.

Renovate watches the pinned tools:

- A yt-dlp release opens a `fix(deps)` pull request at once. YouTube breaks old yt-dlp versions quickly, so there's no waiting period. The pull request merges itself when CI passes, and the merge makes a patch release.
- A QuickJS-NG release opens a `fix(deps)` pull request that waits for review.

Each release's notes name the yt-dlp and QuickJS-NG versions it runs.

## Build and test

With a stable Rust toolchain:

```sh
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

Without one, Docker's official image runs them, for example `docker run --rm -v "$PWD":/src -w /src rust:bookworm cargo test --locked`. On each release tag, the release workflow builds static (musl) binaries for amd64 and arm64 and attaches them to the GitHub release.

The tests reach neither YouTube nor GitHub:

- a shell script stands in for yt-dlp and records the arguments it gets and the cookies file's mode;
- a local [wiremock](https://crates.io/crates/wiremock) server serves the feed and the tool downloads.

## License

AGPL-3.0-or-later, like rpodder. See `LICENSE`. yt-dlp (Unlicense) and QuickJS-NG (MIT) aren't part of this repository: the plugin downloads them from their own releases.
