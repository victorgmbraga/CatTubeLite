//! Interface language and text layout.

use eframe::egui;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

static LANGUAGE: AtomicU8 = AtomicU8::new(Language::English as u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    English,
    Portuguese,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::Portuguese];
    pub fn key(self) -> &'static str {
        match self {
            Self::English => "en",
            // YouTube's language code for Brazilian Portuguese.
            Self::Portuguese => "pt",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Portuguese => "Português (Brasil)",
        }
    }
    pub fn from_key(key: &str) -> Self {
        match key {
            "pt" => Self::Portuguese,
            _ => Self::English,
        }
    }
}

pub fn set_language(language: Language) {
    LANGUAGE.store(language as u8, Ordering::Relaxed);
}

pub fn tr(text: &str) -> &str {
    const PORTUGUESE: u8 = Language::Portuguese as u8;
    match LANGUAGE.load(Ordering::Relaxed) {
        PORTUGUESE => crate::i18n_pt::translate(text),
        _ => text,
    }
}

/// [`tr`] for messages that may carry a detail in parentheses
/// ("Could not update yt-dlp (exit 1)"): the text before the detail is
/// translated and the detail kept as it is.
pub fn tr_msg(text: &str) -> std::borrow::Cow<'_, str> {
    msg_with(text, tr)
}

fn msg_with(text: &str, tr: fn(&str) -> &str) -> std::borrow::Cow<'_, str> {
    let whole = tr(text);
    if whole != text {
        return whole.into();
    }
    match text.strip_suffix(')').and_then(|t| t.split_once(" (")) {
        Some((head, detail)) if tr(head) != head => format!("{} ({detail})", tr(head)).into(),
        _ => text.into(),
    }
}

/// A count of views as YouTube words it: "1.2M views", "1,2 mi de
/// visualizações".
pub fn views(n: u64) -> String {
    views_in(
        LANGUAGE.load(Ordering::Relaxed) == Language::Portuguese as u8,
        n,
    )
}

fn views_in(pt: bool, n: u64) -> String {
    // One decimal under 10 (cut, not rounded: 1,299 is 1.2K), none above.
    let short = |n: u64, unit: u64| {
        let tenths = n / (unit / 10);
        if tenths < 100 && !tenths.is_multiple_of(10) {
            let s = format!("{}.{}", tenths / 10, tenths % 10);
            if pt { s.replace('.', ",") } else { s }
        } else {
            (n / unit).to_string()
        }
    };
    match (pt, n) {
        (false, 1) => "1 view".into(),
        (false, 0..1_000) => format!("{n} views"),
        (false, 1_000..1_000_000) => format!("{}K views", short(n, 1_000)),
        (false, 1_000_000..1_000_000_000) => format!("{}M views", short(n, 1_000_000)),
        (false, _) => format!("{}B views", short(n, 1_000_000_000)),
        (true, 1) => "1 visualização".into(),
        (true, 0..1_000) => format!("{n} visualizações"),
        (true, 1_000..1_000_000) => format!("{} mil visualizações", short(n, 1_000)),
        (true, 1_000_000..1_000_000_000) => {
            format!("{} mi de visualizações", short(n, 1_000_000))
        }
        (true, _) => format!("{} bi de visualizações", short(n, 1_000_000_000)),
    }
}

/// How long ago, as YouTube words it: "3 days ago", "há 3 dias".
pub fn ago(secs: i64) -> String {
    ago_in(
        LANGUAGE.load(Ordering::Relaxed) == Language::Portuguese as u8,
        secs,
    )
}

fn ago_in(pt: bool, secs: i64) -> String {
    const UNITS: [(i64, &str, &str, &str, &str); 7] = [
        (365 * 86400, "year", "years", "ano", "anos"),
        (30 * 86400, "month", "months", "mês", "meses"),
        (7 * 86400, "week", "weeks", "semana", "semanas"),
        (86400, "day", "days", "dia", "dias"),
        (3600, "hour", "hours", "hora", "horas"),
        (60, "minute", "minutes", "minuto", "minutos"),
        (1, "second", "seconds", "segundo", "segundos"),
    ];
    let secs = secs.max(1);
    let (size, one, many, um, muitos) = UNITS
        .iter()
        .copied()
        .find(|(size, ..)| secs >= *size)
        .unwrap_or(UNITS[6]);
    let n = secs / size;
    match (pt, n) {
        (false, 1) => format!("1 {one} ago"),
        (false, _) => format!("{n} {many} ago"),
        (true, 1) => format!("há 1 {um}"),
        (true, _) => format!("há {n} {muitos}"),
    }
}

/// Lay out one line of text for drawing.
pub fn layout(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
) -> Arc<egui::Galley> {
    painter.layout_no_wrap(text.to_owned(), font, color)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text the interface passes through [`tr`].
    const INTERFACE_TEXTS: &[&str] = &[
        "Home",
        "History",
        "Channels",
        "Search",
        "Settings",
        "Video",
        "Videos",
        "Playback",
        "About",
        "Highest quality",
        "Lower plays smoother on slow connections",
        "Preferred codec",
        "VP9 suits most TVs; AV1 needs newer graphics",
        "When the video and the TV have it",
        "Subtitles",
        "Subtitle language",
        "Interface language",
        "When a video ends",
        "Play the next video",
        "Play it again",
        "Stop",
        "Buffer",
        "Bigger rides out a shaky connection, smaller uses less memory",
        "Minimum",
        "Small",
        "Medium",
        "Large",
        "Best",
        "Watched",
        "Resume at",
        "No internet connection",
        "YouTube took too long to answer",
        "YouTube said no",
        "YouTube didn't answer properly",
        "That can't be opened",
        "Something went wrong, try again",
        "Could not save the settings",
        "Could not go back to the video",
        "Getting the player ready, try again in a moment",
        "Could not download yt-dlp",
        "mpv is not installed",
        "Country",
        "For recommendations, trending and news",
        "Skip sponsors and more",
        "Segments marked by SponsorBlock viewers",
        "Player statistics",
        "Decoder, dropped frames and memory over the video",
        "Update the player",
        "Updating…",
        "Now playing",
        "Return to video",
        "Playing",
        "Play",
        "Start over",
        "Go to channel",
        "No channel for this one",
        "For you",
        "People also watched",
        "Shorts",
        "Recent searches",
        "Search YouTube",
        "Search to get started",
        "Nothing found",
        "Nothing here yet",
        "Down for results",
        "Press OK to try again",
        "Getting the player ready (first start)…",
        "space",
        "delete",
        "LIVE",
        "Short",
        "Sponsor",
        "Unpaid or self promotion",
        "Reminder to subscribe",
        "Intro",
        "Credits and end cards",
        "Preview or recap",
        "Non-music part in a music video",
        "Off-topic filler",
        "Hook or greeting",
        "Could not play this video",
        "The video took too long to start",
        "This video is not available",
        "YouTube blocked playback; try updating the player in Settings",
        "Could not reach YouTube",
        "This quality or codec is not available for this video",
        "Could not start video playback; check quality or codec in Settings",
        "Skipped",
        "Quality",
        "Next video",
        "No related videos",
        "Segment",
        "English",
        "Portuguese",
        "Could not update yt-dlp",
        "Could not download Deno (needed for full quality)",
        "Could not unpack Deno",
        "Deno did not start in time",
        "Deno does not run on this device",
        "Could not save playback positions",
        "Could not start the player",
        "Could not resolve video streams",
        "Subscriptions",
        "Favorites",
        "Open",
        "Add to favorites",
        "Remove from favorites",
        "Subscribe",
        "Unsubscribe",
        "Subscribed",
        "Added to favorites",
        "Removed from favorites",
        "Subscribed to the channel",
        "Unsubscribed from the channel",
        "No subscriptions yet",
        "Hold OK on a video, or press Up on a channel's page, to subscribe",
        "No favorites yet",
        "Hold OK on a video to add it here",
        "Latest videos",
        "Saved videos",
        "Latest video",
        "Could not save the favorites",
        "Could not save the subscriptions",
    ];

    #[test]
    fn portuguese_covers_every_interface_text() {
        let keys = INTERFACE_TEXTS;
        let same_in_both = ["Buffer", "Shorts", "Short"];
        for &key in keys {
            assert!(
                crate::i18n_pt::translate(key) != key || same_in_both.contains(&key),
                "no Portuguese for {key:?}"
            );
        }
    }

    #[test]
    fn messages_keep_their_detail() {
        let pt = crate::i18n_pt::translate;
        assert_eq!(
            msg_with("Could not update yt-dlp (exit 1)", pt),
            "Não foi possível atualizar o yt-dlp (exit 1)"
        );
        assert_eq!(
            msg_with("Could not reach YouTube", pt),
            "Não foi possível conectar ao YouTube"
        );
        assert_eq!(msg_with("Unknown (x)", pt), "Unknown (x)");
    }

    #[test]
    fn views_and_times_as_youtube_words_them() {
        assert_eq!(views_in(false, 1), "1 view");
        assert_eq!(views_in(false, 999), "999 views");
        assert_eq!(views_in(false, 1_299), "1.2K views");
        assert_eq!(views_in(false, 2_000), "2K views");
        assert_eq!(views_in(false, 12_345), "12K views");
        assert_eq!(views_in(false, 5_016_871), "5M views");
        assert_eq!(views_in(false, 1_590_000), "1.5M views");
        assert_eq!(views_in(false, 2_300_000_000), "2.3B views");
        assert_eq!(views_in(true, 1), "1 visualização");
        assert_eq!(views_in(true, 1_299), "1,2 mil visualizações");
        assert_eq!(views_in(true, 597_138), "597 mil visualizações");
        assert_eq!(views_in(true, 1_590_000), "1,5 mi de visualizações");
        assert_eq!(ago_in(false, 0), "1 second ago");
        assert_eq!(ago_in(false, 59), "59 seconds ago");
        assert_eq!(ago_in(false, 3600), "1 hour ago");
        assert_eq!(ago_in(false, 3 * 86400 + 5), "3 days ago");
        assert_eq!(ago_in(false, 15 * 86400), "2 weeks ago");
        assert_eq!(ago_in(false, 400 * 86400), "1 year ago");
        assert_eq!(ago_in(true, 120), "há 2 minutos");
        assert_eq!(ago_in(true, 40 * 86400), "há 1 mês");
        assert_eq!(ago_in(true, 70 * 86400), "há 2 meses");
    }

    #[test]
    fn language_keys_round_trip() {
        for language in Language::ALL {
            assert_eq!(Language::from_key(language.key()), language);
        }
        assert_eq!(Language::from_key("xx"), Language::English);
    }
}
