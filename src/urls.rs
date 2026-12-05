//! The YouTube addresses a user can paste in rpodder's Add feed field.

/// The hosts rpodder sends to `resolve` (`describe.sources`).
pub const SOURCES: [&str; 4] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "youtu.be",
];

/// What a pasted address points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `/channel/UC…`: the channel id itself.
    Channel(String),
    /// A channel page known by name: `@handle`, `c/name` or `user/name`,
    /// percent-encoded as it came.
    Page(String),
    /// A video (`watch?v=`, `youtu.be/`, `shorts/`, `live/`): its channel.
    Video(String),
    /// `/playlist?list=PL…`: one show of a channel, as its own podcast.
    Playlist(String),
}

/// The target of a pasted address, or None when it is not a channel, a
/// playlist or a video on a host in [`SOURCES`]. A missing scheme means https.
pub fn parse(input: &str) -> Option<Target> {
    let input = input.trim();
    let with_scheme = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    if !SOURCES.contains(&host) {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if host == "youtu.be" {
        return segments
            .first()
            .copied()
            .filter(|id| is_video_id(id))
            .map(video);
    }
    match segments.as_slice() {
        ["watch", ..] => url
            .query_pairs()
            .find(|(k, _)| k == "v")
            .map(|(_, v)| v.into_owned())
            .filter(|id| is_video_id(id))
            .map(Target::Video),
        ["playlist"] => url
            .query_pairs()
            .find(|(k, _)| k == "list")
            .map(|(_, v)| v.trim().to_owned())
            .filter(|id| is_playlist_id(id))
            .map(Target::Playlist),
        ["shorts" | "live" | "embed", id, ..] if is_video_id(id) => Some(video(id)),
        ["channel", id, ..] if is_channel_id(id) => Some(Target::Channel((*id).to_owned())),
        [handle, ..] if handle.len() > 1 && handle.starts_with('@') => {
            Some(Target::Page((*handle).to_owned()))
        }
        [kind @ ("c" | "user"), name, ..] => Some(Target::Page(format!("{kind}/{name}"))),
        _ => None,
    }
}

fn video(id: &str) -> Target {
    Target::Video(id.to_owned())
}

/// `UC` and 22 characters of `[A-Za-z0-9_-]`.
pub fn is_channel_id(s: &str) -> bool {
    s.len() == 24 && s.starts_with("UC") && s.bytes().all(id_byte)
}

/// A user playlist: `PL` and 16 to 62 more characters of `[A-Za-z0-9_-]`.
/// Mixes (`RD…`), uploads (`UU…`), albums (`OLAK5uy_…`), `WL` and `LL` are
/// not one.
pub fn is_playlist_id(s: &str) -> bool {
    (18..=64).contains(&s.len()) && s.starts_with("PL") && s.bytes().all(id_byte)
}

/// 11 characters of `[A-Za-z0-9_-]`.
pub fn is_video_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(id_byte)
}

fn id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";

    #[test]
    fn channels_handles_and_videos() {
        let cases = [
            (
                format!("https://www.youtube.com/channel/{CHANNEL}"),
                Target::Channel(CHANNEL.into()),
            ),
            (
                format!("youtube.com/channel/{CHANNEL}/videos"),
                Target::Channel(CHANNEL.into()),
            ),
            (
                "https://www.youtube.com/@GoogleDevelopers".into(),
                Target::Page("@GoogleDevelopers".into()),
            ),
            (
                "https://m.youtube.com/@il.post/videos?view=0".into(),
                Target::Page("@il.post".into()),
            ),
            (
                "https://www.youtube.com/@caf%C3%A9".into(),
                Target::Page("@caf%C3%A9".into()),
            ),
            (
                "https://www.youtube.com/c/Name".into(),
                Target::Page("c/Name".into()),
            ),
            (
                "https://www.youtube.com/user/name/".into(),
                Target::Page("user/name".into()),
            ),
            (
                "https://www.youtube.com/watch?v=jNQXAC9IVRw&t=3".into(),
                Target::Video("jNQXAC9IVRw".into()),
            ),
            (
                "https://youtu.be/jNQXAC9IVRw?si=x".into(),
                Target::Video("jNQXAC9IVRw".into()),
            ),
            (
                "https://www.youtube.com/shorts/jNQXAC9IVRw".into(),
                Target::Video("jNQXAC9IVRw".into()),
            ),
            (
                "  http://www.youtube.com/live/jNQXAC9IVRw  ".into(),
                Target::Video("jNQXAC9IVRw".into()),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(parse(&input), Some(want), "{input}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for input in [
            "https://example.com/@name",
            "https://music.youtube.com/channel/UC_x5XG1OV2P6uZZ5FSM9Ttw",
            "https://www.youtube.com/",
            "https://www.youtube.com/@",
            "https://www.youtube.com/channel/UCshort",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/playlist?list=PL123",
            "https://youtu.be/",
            "ftp://www.youtube.com/@name",
            "not a url at all",
        ] {
            assert_eq!(parse(input), None, "{input}");
        }
    }

    const PL18: &str = "PL0123456789abcdef";
    const PL34: &str = "PLrAXtmErZgOdP_8GztsuKi9nrraNbKKp4";

    #[test]
    fn playlists() {
        for host in ["www.youtube.com", "m.youtube.com", "youtube.com"] {
            for id in [PL18, PL34] {
                let input = format!("https://{host}/playlist?list={id}");
                assert_eq!(parse(&input), Some(Target::Playlist(id.into())), "{input}");
            }
        }
        assert_eq!(
            parse(&format!("youtube.com/playlist?si=x&list={PL34}&index=2")),
            Some(Target::Playlist(PL34.into()))
        );
        assert_eq!(
            parse(&format!(
                "https://www.youtube.com/playlist?list=%20{PL34}%20"
            )),
            Some(Target::Playlist(PL34.into()))
        );
        assert_eq!(
            parse(&format!(
                "https://www.youtube.com/watch?v=jNQXAC9IVRw&list={PL34}"
            )),
            Some(Target::Video("jNQXAC9IVRw".into()))
        );
        for list in [
            "RDjNQXAC9IVRw",
            "WL",
            "LL",
            "OLAK5uy_kZbJ5bZx6zqV8wL8b9kZ0nY1xX2wQ3e",
            "UULF_x5XG1OV2P6uZZ5FSM9Ttw",
            "PL123",
            "PL0123456789abcde",
        ] {
            let input = format!("https://www.youtube.com/playlist?list={list}");
            assert_eq!(parse(&input), None, "{input}");
        }
        assert_eq!(
            parse(&format!(
                "https://www.youtube.com/playlist/extra?list={PL34}"
            )),
            None
        );
        assert_eq!(
            parse(&format!("https://youtu.be/playlist?list={PL34}")),
            None
        );
        assert!(is_playlist_id(PL34));
        assert!(!is_playlist_id(&format!("PL{}", "a".repeat(63))));
        assert!(!is_playlist_id("PL0123456789abcde/"));
    }

    #[test]
    fn ids() {
        assert!(is_channel_id(CHANNEL));
        assert!(!is_channel_id("UC_x5XG1OV2P6uZZ5FSM9Tt/"));
        assert!(!is_channel_id("XC_x5XG1OV2P6uZZ5FSM9Ttw"));
        assert!(is_video_id("jNQXAC9IVRw"));
        assert!(!is_video_id("-v ../etc/x"));
    }
}
