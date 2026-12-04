//! Episodes from YouTube's Atom feeds (`/feeds/videos.xml?…`), each the
//! newest 15 of a playlist or a channel, with no audio URL, since rpodder
//! downloads the audio through `media()`.

use chrono::{DateTime, Utc};
use rpodder_provider_sdk::ProviderEpisode;

use crate::urls::is_video_id;

const YT: &str = "http://www.youtube.com/xml/schemas/2015";
const MEDIA: &str = "http://search.yahoo.com/mrss/";

/// The type `media()` answers for YouTube's m4a audio, which rpodder puts in
/// the feed's enclosure.
pub const MIME: &str = "audio/mp4";

/// The feed's videos in feed order, without Shorts and without entries
/// nobody has watched yet: scheduled streams and premieres, which yt-dlp
/// cannot download until they air.
pub fn parse(xml: &str) -> Result<Vec<ProviderEpisode>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not XML: {e}"))?;
    let feed = doc.root_element();
    if feed.tag_name().name() != "feed" {
        return Err("not an Atom feed".into());
    }
    Ok(feed
        .children()
        .filter(|n| n.tag_name().name() == "entry")
        .filter_map(episode)
        .collect())
}

fn episode(entry: roxmltree::Node) -> Option<ProviderEpisode> {
    let id = text(entry, Some(YT), "videoId").filter(|id| is_video_id(id))?;
    let shown_as = entry
        .children()
        .find(|n| n.tag_name().name() == "link")
        .and_then(|n| n.attribute("href"))
        .unwrap_or("");
    if shown_as.contains("/shorts/") || views(entry) == Some(0) {
        return None;
    }
    let description = entry
        .children()
        .find(|n| n.has_tag_name((MEDIA, "group")))
        .and_then(|group| text(group, Some(MEDIA), "description"))
        .unwrap_or_default();
    let released = text(entry, None, "published")
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|d| d.with_timezone(&Utc));
    Some(ProviderEpisode {
        title: text(entry, None, "title").unwrap_or_else(|| id.clone()),
        description,
        link: Some(format!("https://www.youtube.com/watch?v={id}")),
        released,
        mimetype: Some(MIME.to_owned()),
        id,
        ..ProviderEpisode::default()
    })
}

/// `media:group/media:community/media:statistics/@views`.
fn views(entry: roxmltree::Node) -> Option<u64> {
    entry
        .descendants()
        .find(|n| n.has_tag_name((MEDIA, "statistics")))
        .and_then(|n| n.attribute("views"))
        .and_then(|v| v.parse().ok())
}

/// The trimmed text of the first child named `name` (in `ns` when given).
fn text(node: roxmltree::Node, ns: Option<&str>, name: &str) -> Option<String> {
    node.children()
        .find(|n| match ns {
            Some(ns) => n.has_tag_name((ns, name)),
            None => n.tag_name().name() == name,
        })
        .and_then(|n| n.text())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = include_str!("../tests/fixtures/channel.xml");

    #[test]
    fn videos_without_shorts() {
        let episodes = parse(FEED).unwrap();
        let ids: Vec<&str> = episodes.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["WN5O4vWCa54", "fpQcDQJQLhg"]);
        let first = &episodes[0];
        assert_eq!(first.title, "5 developer tips for working with Gemini 4");
        assert!(first.description.starts_with("Google DeepMind"));
        assert_eq!(
            first.link.as_deref(),
            Some("https://www.youtube.com/watch?v=WN5O4vWCa54")
        );
        assert_eq!(
            first.released.unwrap().to_rfc3339(),
            "2026-11-25T20:00:15+00:00"
        );
        assert_eq!(first.mimetype.as_deref(), Some("audio/mp4"));
        assert_eq!(first.media, None);
    }

    #[test]
    fn unwatched_entries_are_left_out() {
        let lives = parse(include_str!("../tests/fixtures/lives.xml")).unwrap();
        let ids: Vec<&str> = lives.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["LIVEpast001", "fpQcDQJQLhg"], "no scheduled stream");
    }

    #[test]
    fn not_a_feed() {
        assert!(parse("<html/>").is_err());
        assert!(parse("garbage").is_err());
    }
}
