//! What is kept on this TV only: favourite videos and the channels
//! subscribed to. There is no YouTube account behind them: both lists are
//! files in the data folder (`favorites.conf`, `subscriptions.conf`) and
//! never leave the TV.
//!
//! The Subscriptions tab shows the channels' newest videos from their
//! public feeds (`/feeds/videos.xml?channel_id=UC…`), asked for without
//! any account, as opening a channel's page is. What they said is kept in
//! the cache folder ([`FeedCache`], `subscriptions.txt`), so a channel is
//! asked again only after [`FEED_TTL_SECS`] and a channel that does not
//! answer keeps its last videos.

use crate::watched;
use crate::youtube::{self, Kind, Page, Shelf, Tile};
use std::collections::HashMap;
use std::path::Path;

pub const FAVORITES_FILE: &str = "favorites.conf";
pub const SUBSCRIPTIONS_FILE: &str = "subscriptions.conf";
/// The channels' latest videos between visits (in the cache folder).
pub const FEED_CACHE_FILE: &str = "subscriptions.txt";
/// A channel's feed is asked for again after this long.
pub const FEED_TTL_SECS: i64 = 15 * 60;
/// The newest videos the Subscriptions tab shows.
pub const FEED_VIDEOS: usize = 120;
/// Videos to a row on Favorites and Subscriptions.
pub const COLS: usize = 4;
/// A bound on what is read back from `favorites.conf` (a damaged file
/// must not fill the memory).
const MAX_FAVORITES: usize = 5000;

/// A channel subscribed to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Channel {
    /// `UC…`
    pub id: String,
    pub name: String,
    /// Its round picture, when known.
    pub avatar: String,
}

impl Channel {
    /// The channel as a tile (it opens the channel's page).
    pub fn tile(&self) -> Tile {
        Tile {
            kind: Kind::Channel,
            id: self.id.clone(),
            title: self.name.clone(),
            thumb: self.avatar.clone(),
            ..Tile::default()
        }
    }
}

/// A channel's id: `UC` and 22 letters, digits, `-` or `_`.
pub fn is_channel_id(s: &str) -> bool {
    s.len() == 24
        && s.starts_with("UC")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn clean(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Favourites and subscriptions, newest first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Library {
    pub favorites: Vec<Tile>,
    pub channels: Vec<Channel>,
}

impl Library {
    /// Both lists from the data folder (missing files: empty lists).
    pub fn load(data: &Path) -> Self {
        let read = |name: &str| std::fs::read_to_string(data.join(name)).unwrap_or_default();
        Library {
            favorites: parse_favorites(&read(FAVORITES_FILE)),
            channels: parse_channels(&read(SUBSCRIPTIONS_FILE)),
        }
    }

    pub fn is_favorite(&self, video_id: &str) -> bool {
        self.favorites.iter().any(|t| t.id == video_id)
    }

    pub fn is_subscribed(&self, channel_id: &str) -> bool {
        self.channels.iter().any(|c| c.id == channel_id)
    }

    /// Add a video to the favourites (at the top) or take it out. True
    /// when it is a favourite now.
    pub fn toggle_favorite(&mut self, t: &Tile) -> bool {
        if self.is_favorite(&t.id) {
            self.favorites.retain(|x| x.id != t.id);
            return false;
        }
        if !t.playable() || !youtube::is_video_id(&t.id) {
            return false;
        }
        let mut t = t.clone();
        // What a card shows only for the moment (where it stopped, the
        // views) is not kept; a live stream's badge would go stale.
        t.progress = None;
        t.meta.clear();
        if t.kind == Kind::Live {
            t.badge.clear();
        }
        if t.thumb.is_empty() {
            t.thumb = youtube::video_thumb(&t.id);
        }
        self.favorites.insert(0, t);
        true
    }

    /// Subscribe to a channel (at the top) or unsubscribe. True when
    /// subscribed now.
    pub fn toggle_subscription(&mut self, c: &Channel) -> bool {
        if self.is_subscribed(&c.id) {
            self.channels.retain(|x| x.id != c.id);
            return false;
        }
        if !is_channel_id(&c.id) {
            return false;
        }
        self.channels.insert(
            0,
            Channel {
                id: c.id.clone(),
                name: clean(&c.name),
                avatar: clean(&c.avatar),
            },
        );
        true
    }

    /// What a channel's page or a video's details tell about a channel
    /// subscribed to: its name, and its picture when none is known yet.
    /// True when something changed (save the list).
    pub fn learn_channel(&mut self, id: &str, name: &str, avatar: &str) -> bool {
        let Some(c) = self.channels.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        let (name, avatar) = (clean(name), clean(avatar));
        let mut changed = false;
        if !name.is_empty() && c.name != name {
            c.name = name;
            changed = true;
        }
        if c.avatar.is_empty() && !avatar.is_empty() {
            c.avatar = avatar;
            changed = true;
        }
        changed
    }

    /// `favorites.conf`: the same lines as History's `watched.conf`.
    pub fn favorites_text(&self) -> String {
        watched::to_text(&self.favorites)
    }

    /// `subscriptions.conf`: id, name and picture, tab-separated.
    pub fn channels_text(&self) -> String {
        self.channels
            .iter()
            .map(|c| format!("{}\t{}\t{}\n", c.id, clean(&c.name), clean(&c.avatar)))
            .collect()
    }
}

pub fn parse_favorites(text: &str) -> Vec<Tile> {
    watched::parse_tiles(text, MAX_FAVORITES)
}

pub fn parse_channels(text: &str) -> Vec<Channel> {
    let mut out: Vec<Channel> = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\t');
        let id = f.next().unwrap_or("").trim();
        if !is_channel_id(id) || out.iter().any(|c| c.id == id) {
            continue;
        }
        out.push(Channel {
            id: id.to_string(),
            name: f.next().unwrap_or("").trim().to_string(),
            avatar: f.next().unwrap_or("").trim().to_string(),
        });
    }
    out
}

/// The Favorites tab: the videos in rows of [`COLS`], newest first.
pub fn favorites_page(list: &[Tile]) -> Page {
    let mut list = list.to_vec();
    for t in &mut list {
        t.thumb = youtube::normalize_video_thumb(&t.id, &t.thumb);
    }
    grid("Favorites", "Saved videos", None, list)
}

/// Rows of [`COLS`] tiles under an optional first row (the channels).
fn grid(title: &str, first: &str, top: Option<Shelf>, tiles: Vec<Tile>) -> Page {
    let mut shelves: Vec<Shelf> = top.into_iter().collect();
    shelves.extend(tiles.chunks(COLS).enumerate().map(|(i, c)| Shelf {
        title: if i == 0 {
            first.to_string()
        } else {
            String::new()
        },
        tiles: c.to_vec(),
        ..Shelf::default()
    }));
    Page {
        title: title.to_string(),
        shelves,
        ..Page::default()
    }
}

// ------------------------------------------------------------------ feeds

/// A channel's feed: `https://www.youtube.com/feeds/videos.xml?…`.
pub fn feed_url(channel_id: &str) -> Option<String> {
    is_channel_id(channel_id)
        .then(|| format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"))
}

/// One video of a channel's feed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedVideo {
    pub id: String,
    pub title: String,
    /// When it was published (Unix seconds).
    pub published: i64,
    /// `None` when the feed does not say (or says 0: a stream to come).
    pub views: Option<u64>,
    /// A Short (left out of the tab, as Search leaves them out).
    pub short: bool,
}

/// A channel's feed: its name and its newest videos (YouTube gives 15).
/// `None` when it is not a feed (an error page).
pub fn parse_feed(xml: &str) -> Option<(String, Vec<FeedVideo>)> {
    let start = xml.find("<feed")?;
    let xml = &xml[start..];
    let head = xml.split("<entry>").next().unwrap_or("");
    let name = between(head, "<title>", "</title>")
        .map(unescape)
        .unwrap_or_default();
    let mut videos = Vec::new();
    for entry in xml.split("<entry>").skip(1) {
        let entry = entry.split("</entry>").next().unwrap_or("");
        let Some(id) = between(entry, "<yt:videoId>", "</yt:videoId>").map(str::trim) else {
            continue;
        };
        if !youtube::is_video_id(id) {
            continue;
        }
        let published = between(entry, "<published>", "</published>")
            .and_then(parse_time)
            .unwrap_or(0);
        let views = between(entry, "<media:statistics views=\"", "\"")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v > 0);
        videos.push(FeedVideo {
            id: id.to_string(),
            title: clean(
                &between(entry, "<title>", "</title>")
                    .map(unescape)
                    .unwrap_or_default(),
            ),
            published,
            views,
            short: entry.contains("youtube.com/shorts/"),
        });
    }
    Some((clean(&name), videos))
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let from = s.find(open)? + open.len();
    let len = s[from..].find(close)?;
    Some(&s[from..from + len])
}

/// XML's escapes (`&amp;`, `&#39;`, `&#x27;`…).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let c = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .map(|h| u32::from_str_radix(h, 16))
                .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `2026-11-24T17:49:58+00:00` (or `…Z`, or another offset) in Unix
/// seconds.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, se) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if s.get(4..5) != Some("-") || s.get(10..11) != Some("T") || !(1..=12).contains(&mo) {
        return None;
    }
    // Fractions of a second, then the offset.
    let tail = s
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match tail.as_bytes().first() {
        None | Some(b'Z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let oh = tail.get(1..3)?.parse::<i64>().ok()?;
            let om = tail
                .get(4..6)
                .and_then(|m| m.parse::<i64>().ok())
                .unwrap_or(0);
            let o = oh * 3600 + om * 60;
            if *sign == b'+' { o } else { -o }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - offset)
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// What a channel's feed said last.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CachedFeed {
    /// When it was asked for (Unix seconds).
    pub fetched: i64,
    /// The channel's name in its feed.
    pub name: String,
    pub videos: Vec<FeedVideo>,
}

/// Every channel's last feed, by channel id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedCache {
    pub channels: HashMap<String, CachedFeed>,
}

impl FeedCache {
    /// Not asked for yet, or longer ago than [`FEED_TTL_SECS`] (or in
    /// the future: the clock moved).
    pub fn stale(&self, channel_id: &str, now: i64) -> bool {
        self.channels
            .get(channel_id)
            .is_none_or(|f| now - f.fetched >= FEED_TTL_SECS || f.fetched > now + 60)
    }

    /// Only the channels still subscribed to.
    pub fn keep_only(&mut self, channels: &[Channel]) {
        self.channels
            .retain(|id, _| channels.iter().any(|c| &c.id == id));
    }

    /// Lines: `C id fetched name` for a channel, then `V id published
    /// views short title` for each of its videos (tab-separated).
    pub fn to_text(&self) -> String {
        let mut ids: Vec<&String> = self.channels.keys().collect();
        ids.sort();
        let mut out = String::new();
        for id in ids {
            let f = &self.channels[id];
            out.push_str(&format!("C\t{id}\t{}\t{}\n", f.fetched, clean(&f.name)));
            for v in &f.videos {
                out.push_str(&format!(
                    "V\t{}\t{}\t{}\t{}\t{}\n",
                    v.id,
                    v.published,
                    v.views.unwrap_or(0),
                    u8::from(v.short),
                    clean(&v.title)
                ));
            }
        }
        out
    }

    pub fn parse(text: &str) -> Self {
        let mut cache = FeedCache::default();
        let mut current: Option<String> = None;
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["C", id, fetched, rest @ ..] if is_channel_id(id) => {
                    cache.channels.insert(
                        id.to_string(),
                        CachedFeed {
                            fetched: fetched.parse().unwrap_or(0),
                            name: rest.first().copied().unwrap_or("").to_string(),
                            videos: Vec::new(),
                        },
                    );
                    current = Some(id.to_string());
                }
                ["V", id, published, views, short, rest @ ..] if youtube::is_video_id(id) => {
                    let Some(feed) = current.as_ref().and_then(|c| cache.channels.get_mut(c))
                    else {
                        continue;
                    };
                    feed.videos.push(FeedVideo {
                        id: id.to_string(),
                        title: rest.join(" "),
                        published: published.parse().unwrap_or(0),
                        views: views.parse().ok().filter(|v| *v > 0),
                        short: *short == "1",
                    });
                }
                _ => current = None,
            }
        }
        cache
    }
}

/// How the Subscriptions tab words the numbers (in the interface's
/// language): "1.2M views", "3 days ago".
pub struct FeedWords<'a> {
    pub views: &'a dyn Fn(u64) -> String,
    pub ago: &'a dyn Fn(i64) -> String,
    /// "Latest video" (before the time of a channel's newest video).
    pub latest: &'a str,
}

/// The Subscriptions tab: the channels in a row (by name), then their
/// newest videos (Shorts left out), [`COLS`] to a row, newest first.
pub fn subscriptions_page(
    channels: &[Channel],
    cache: &FeedCache,
    now: i64,
    w: &FeedWords,
) -> Page {
    if channels.is_empty() {
        return grid("Subscriptions", "", None, Vec::new());
    }
    let name_of = |c: &Channel| {
        if c.name.is_empty() {
            cache
                .channels
                .get(&c.id)
                .map(|f| f.name.clone())
                .unwrap_or_default()
        } else {
            c.name.clone()
        }
    };
    let mut row: Vec<(String, Tile)> = channels
        .iter()
        .map(|c| {
            let mut t = c.tile();
            t.title = name_of(c);
            if let Some(newest) = cache
                .channels
                .get(&c.id)
                .and_then(|f| f.videos.iter().map(|v| v.published).max())
                .filter(|p| *p > 0)
            {
                t.meta = format!("{} {}", w.latest, (w.ago)(now - newest));
            }
            (t.title.to_lowercase(), t)
        })
        .collect();
    row.sort_by(|a, b| a.0.cmp(&b.0));
    let top = Shelf {
        title: crate::tube::CHANNELS_ROW.into(),
        tiles: row.into_iter().map(|(_, t)| t).collect(),
        ..Shelf::default()
    };
    let mut videos: Vec<(i64, Tile)> = Vec::new();
    for c in channels {
        let Some(feed) = cache.channels.get(&c.id) else {
            continue;
        };
        let name = name_of(c);
        for v in feed.videos.iter().filter(|v| !v.short) {
            if videos.iter().any(|(_, t)| t.id == v.id) {
                continue;
            }
            let mut meta: Vec<String> = Vec::new();
            if let Some(n) = v.views {
                meta.push((w.views)(n));
            }
            if v.published > 0 {
                meta.push((w.ago)(now - v.published));
            }
            videos.push((
                v.published,
                Tile {
                    kind: Kind::Video,
                    id: v.id.clone(),
                    title: v.title.clone(),
                    byline: name.clone(),
                    channel_id: c.id.clone(),
                    meta: meta.join(" • "),
                    thumb: youtube::video_thumb(&v.id),
                    ..Tile::default()
                },
            ));
        }
    }
    videos.sort_by_key(|v| std::cmp::Reverse(v.0));
    videos.truncate(FEED_VIDEOS);
    grid(
        "Subscriptions",
        "Latest videos",
        Some(top),
        videos.into_iter().map(|(_, t)| t).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str) -> Tile {
        Tile {
            kind: Kind::Video,
            id: id.into(),
            title: format!("Title {id}"),
            byline: "Chan".into(),
            channel_id: "UCabcdefghijklmnopqrstuv".into(),
            badge: "7:45".into(),
            meta: "10K views".into(),
            progress: Some(0.5),
            thumb: youtube::video_thumb(id),
        }
    }

    fn chan(id: &str, name: &str) -> Channel {
        Channel {
            id: id.into(),
            name: name.into(),
            avatar: String::new(),
        }
    }

    const A: &str = "UCaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "UCbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn channel_ids() {
        assert!(is_channel_id("UCSMOQeBJ2RAnuFungnQOxLg"));
        assert!(!is_channel_id("UCSMOQeBJ2RAnuFungnQOxL"));
        assert!(!is_channel_id("PLSMOQeBJ2RAnuFungnQOxLg"));
        assert!(!is_channel_id("UCSMOQeBJ2RAnuFungnQOx/g"));
        assert_eq!(feed_url("x"), None);
    }

    #[test]
    fn favorites_toggle_and_round_trip() {
        let mut l = Library::default();
        assert!(l.toggle_favorite(&video("aaaaaaaaaaa")));
        assert!(l.toggle_favorite(&video("bbbbbbbbbbb")));
        assert_eq!(l.favorites[0].id, "bbbbbbbbbbb", "newest first");
        assert!(l.is_favorite("aaaaaaaaaaa"));
        // Passing state is not kept.
        assert_eq!(l.favorites[0].progress, None);
        assert!(l.favorites[0].meta.is_empty());
        let back = parse_favorites(&l.favorites_text());
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].badge, "7:45");
        // Again: out.
        assert!(!l.toggle_favorite(&video("aaaaaaaaaaa")));
        assert!(!l.is_favorite("aaaaaaaaaaa"));
        // Channels and playlists are not favourites.
        let mut c = video("UCxxxxxxxxx");
        c.kind = Kind::Channel;
        assert!(!l.toggle_favorite(&c));
        assert_eq!(l.favorites.len(), 1);
        // A live stream loses its passing badge.
        let mut live = video("ccccccccccc");
        live.kind = Kind::Live;
        live.badge = "LIVE".into();
        l.toggle_favorite(&live);
        assert!(l.favorites[0].badge.is_empty());
        let p = favorites_page(&l.favorites);
        assert_eq!(p.shelves.len(), 1);
        assert_eq!(p.shelves[0].title, "Saved videos");
        assert!(favorites_page(&[]).shelves.is_empty());
    }

    #[test]
    fn subscriptions_toggle_learn_and_round_trip() {
        let mut l = Library::default();
        assert!(l.toggle_subscription(&chan(A, " Alpha\t")));
        assert!(
            !l.toggle_subscription(&chan("UCnope", "Bad")),
            "not a channel id"
        );
        assert!(l.toggle_subscription(&chan(B, "Beta")));
        assert_eq!(l.channels[0].id, B);
        assert_eq!(l.channels[1].name, "Alpha");
        // A page tells the picture, once; a new name replaces the old one.
        assert!(l.learn_channel(A, "Alpha", "https://yt3/a.jpg"));
        assert!(!l.learn_channel(A, "Alpha", "https://yt3/other.jpg"));
        assert!(l.learn_channel(A, "Alpha TV", ""));
        assert!(!l.learn_channel("UCcccccccccccccccccccccc", "C", "x"));
        let text = l.channels_text();
        let back = parse_channels(&(text.clone() + &text + "junk\n\n"));
        assert_eq!(back, l.channels, "no doubles, no junk");
        assert!(!l.toggle_subscription(&chan(A, "")));
        assert!(!l.is_subscribed(A));
    }

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <id>yt:channel:aaaaaaaaaaaaaaaaaaaaaa</id>
 <title>Alpha &amp; Co</title>
 <author><name>Alpha &amp; Co</name></author>
 <published>2008-05-29T10:18:59+00:00</published>
 <entry>
  <id>yt:video:x-IFZHHKrW8</id>
  <yt:videoId>x-IFZHHKrW8</yt:videoId>
  <title>Rock &amp; roll &#39;26 &#x2014; live</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=x-IFZHHKrW8"/>
  <published>2026-11-24T17:49:58+00:00</published>
  <media:group>
   <media:title>ignored</media:title>
   <media:community><media:statistics views="5016871"/></media:community>
  </media:group>
 </entry>
 <entry>
  <yt:videoId>0PFOp-3L1mE</yt:videoId>
  <title>A short one</title>
  <link rel="alternate" href="https://www.youtube.com/shorts/0PFOp-3L1mE"/>
  <published>2026-12-01T15:13:28+00:00</published>
  <media:statistics views="0"/>
 </entry>
 <entry><yt:videoId>bad</yt:videoId></entry>
</feed>"#;

    #[test]
    fn feeds_parse() {
        let (name, v) = parse_feed(FEED).unwrap();
        assert_eq!(name, "Alpha & Co");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "x-IFZHHKrW8");
        assert_eq!(v[0].title, "Rock & roll '26 \u{2014} live");
        assert_eq!(v[0].views, Some(5016871));
        assert_eq!(v[0].published, 1_795_542_598);
        assert!(!v[0].short);
        assert!(v[1].short);
        assert_eq!(v[1].views, None, "0 views: not said");
        assert!(parse_feed("<html>error</html>").is_none());
        assert_eq!(
            unescape("a &unknown; & b &#9999999;"),
            "a &unknown; & b &#9999999;"
        );
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00.123Z"), Some(951_868_800));
        assert_eq!(parse_time("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_time("1969-12-31T21:00:00-03:00"), Some(0));
        assert_eq!(parse_time("2024-02-29T12:00:00+00:00"), Some(1_709_208_000));
        assert_eq!(parse_time("garbage"), None);
        assert_eq!(parse_time("2024-13-01T00:00:00Z"), None);
    }

    fn words() -> (Box<dyn Fn(u64) -> String>, Box<dyn Fn(i64) -> String>) {
        (
            Box::new(|n| format!("{n} views")),
            Box::new(|s| format!("{}h ago", s / 3600)),
        )
    }

    #[test]
    fn cache_round_trip_and_staleness() {
        let (_, v) = parse_feed(FEED).unwrap();
        let mut c = FeedCache::default();
        c.channels.insert(
            A.into(),
            CachedFeed {
                fetched: 1000,
                name: "Alpha".into(),
                videos: v,
            },
        );
        c.channels.insert(B.into(), CachedFeed::default());
        let back = FeedCache::parse(&c.to_text());
        assert_eq!(back, c);
        assert!(!c.stale(A, 1000 + FEED_TTL_SECS - 1));
        assert!(c.stale(A, 1000 + FEED_TTL_SECS));
        assert!(c.stale(A, 0), "the clock went back");
        assert!(c.stale("UCcccccccccccccccccccccc", 1000));
        c.keep_only(&[chan(A, "")]);
        assert_eq!(c.channels.len(), 1);
        assert!(
            FeedCache::parse("V\tx-IFZHHKrW8\t1\t2\t0\tlost\nnonsense")
                .channels
                .is_empty()
        );
    }

    #[test]
    fn the_subscriptions_tab() {
        let (views, ago) = words();
        let w = FeedWords {
            views: &*views,
            ago: &*ago,
            latest: "Latest video",
        };
        assert!(
            subscriptions_page(&[], &FeedCache::default(), 0, &w)
                .shelves
                .is_empty()
        );
        let mut cache = FeedCache::default();
        let vid = |id: &str, published: i64| FeedVideo {
            id: id.into(),
            title: id.into(),
            published,
            views: Some(7),
            short: false,
        };
        cache.channels.insert(
            A.into(),
            CachedFeed {
                fetched: 0,
                name: "Alpha".into(),
                videos: (0..5)
                    .map(|i| vid(&format!("a{i:010}"), i * 3600))
                    .collect(),
            },
        );
        let mut b = (0..3)
            .map(|i| vid(&format!("b{i:010}"), i * 7200 + 1))
            .collect::<Vec<_>>();
        b[0].short = true;
        cache.channels.insert(
            B.into(),
            CachedFeed {
                fetched: 0,
                name: "Beta".into(),
                videos: b,
            },
        );
        // A channel not subscribed to any more is not shown.
        cache.channels.insert(
            "UCcccccccccccccccccccccc".into(),
            CachedFeed {
                videos: vec![vid("c0000000000", 99_999)],
                ..CachedFeed::default()
            },
        );
        let subs = [chan(B, "beta"), chan(A, "")];
        let p = subscriptions_page(&subs, &cache, 5 * 3600, &w);
        let row = &p.shelves[0];
        assert_eq!(row.title, crate::tube::CHANNELS_ROW);
        let names: Vec<&str> = row.tiles.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(
            names,
            ["Alpha", "beta"],
            "by name; the feed names the nameless"
        );
        assert_eq!(row.tiles[0].meta, "Latest video 1h ago");
        assert_eq!(row.tiles[0].kind, Kind::Channel);
        let ids: Vec<String> = p.shelves[1..]
            .iter()
            .flat_map(|s| s.tiles.iter().map(|t| t.id.clone()))
            .collect();
        assert_eq!(
            ids,
            [
                "b0000000002",
                "a0000000004",
                "a0000000003",
                "b0000000001",
                "a0000000002",
                "a0000000001",
                "a0000000000"
            ],
            "newest first, no Shorts"
        );
        assert_eq!(p.shelves[1].title, "Latest videos");
        assert_eq!(p.shelves[1].tiles.len(), COLS);
        let first = &p.shelves[1].tiles[0];
        assert_eq!(first.meta, "7 views • 0h ago");
        assert_eq!(first.byline, "beta");
        assert_eq!(first.channel_id, B);
    }
}
