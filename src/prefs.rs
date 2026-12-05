//! CatTube's settings (`settings.conf` in the config folder): the video
//! preset (highest resolution, codec, HDR), subtitles, what plays
//! after a video, SponsorBlock, and the accent colour (one of the names in
//! `theme::ACCENTS`).

use cattube_core::community;
use cattube_core::player::{Codec, LIMITS};
use std::path::{Path, PathBuf};

/// What happens when a video ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Autoplay {
    /// The next one YouTube suggests (or the next in a playlist).
    #[default]
    Next,
    /// Play it again.
    Loop,
    /// Stop.
    Off,
}

impl Autoplay {
    pub const ALL: [Autoplay; 3] = [Autoplay::Next, Autoplay::Loop, Autoplay::Off];

    pub fn key(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Loop => "loop",
            Self::Off => "off",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Next => "Play the next video",
            Self::Loop => "Play it again",
            Self::Off => "Stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    pub accent: String,
    pub language: crate::i18n::Language,
    /// Highest resolution (0 = best there is).
    pub max_height: u32,
    pub codec: Codec,
    pub hdr: bool,
    pub subs_on: bool,
    pub sub_lang: String,
    pub autoplay: Autoplay,
    pub sponsorblock: bool,
    pub sb_categories: Vec<String>,
    /// Load-ahead in MiB (`player::BUFFERS`).
    pub buffer: u32,
    /// Region for YouTube's lists ("IN", "US").
    pub region: String,
    /// Show decoder, dropped frames and memory over the video.
    pub player_stats: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            accent: "red".into(),
            language: crate::i18n::Language::English,
            max_height: 2160,
            codec: Codec::Vp9,
            hdr: true,
            subs_on: false,
            sub_lang: "en".into(),
            autoplay: Autoplay::Next,
            sponsorblock: true,
            sb_categories: community::default_categories(),
            buffer: 256,
            region: "US".into(),
            player_stats: false,
        }
    }
}

impl Prefs {
    fn defaults_for(low_power: bool, tight_memory: bool) -> Self {
        let p = if low_power {
            Self {
                max_height: 720,
                codec: Codec::Avc,
                hdr: false,
                buffer: if tight_memory { 32 } else { 64 },
                ..Self::default()
            }
        } else {
            Self::default()
        };
        // Within what this build may play (CATTUBE_MAX_HEIGHT / CATTUBE_CODECS).
        Self {
            max_height: LIMITS.clamp_height(p.max_height),
            codec: LIMITS.allowed_codec(p.codec),
            ..p
        }
    }

    pub fn parse(text: &str, low_power: bool, tight_memory: bool) -> Self {
        let mut p = Prefs::defaults_for(low_power, tight_memory);
        let mut cats: Option<Vec<String>> = None;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "language" => p.language = crate::i18n::Language::from_key(v),
                "accent" if crate::theme::ACCENTS.iter().any(|(n, _)| *n == v) => {
                    p.accent = v.into()
                }
                "max_height" => {
                    if let Ok(n) = v.parse::<u32>()
                        && LIMITS.resolutions().contains(&n)
                    {
                        p.max_height = n;
                    }
                }
                "codec" => {
                    if let Some(&codec) = LIMITS.codecs.iter().find(|codec| codec.key() == v) {
                        p.codec = codec;
                    }
                }
                "hdr" => p.hdr = v != "false",
                "subtitles" => p.subs_on = v == "true",
                "subtitle_language"
                    if !v.is_empty()
                        && v.len() <= 8
                        && v.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') =>
                {
                    p.sub_lang = v.to_string()
                }
                "autoplay" => {
                    if let Some(a) = Autoplay::ALL.into_iter().find(|a| a.key() == v) {
                        p.autoplay = a;
                    }
                }
                "sponsorblock" => p.sponsorblock = v != "false",
                "player_stats" => p.player_stats = v == "true",
                "buffer" => {
                    if let Ok(n) = v.parse::<u32>()
                        && cattube_core::player::BUFFERS.contains(&n)
                    {
                        p.buffer = n;
                    }
                }
                "sponsorblock_categories" => {
                    cats = Some(
                        v.split(',')
                            .map(str::trim)
                            .filter(|c| community::CATEGORIES.iter().any(|(k, _, _)| k == c))
                            .map(str::to_string)
                            .collect(),
                    )
                }
                "region" if v.len() == 2 && v.bytes().all(|b| b.is_ascii_uppercase()) => {
                    p.region = v.to_string()
                }
                _ => {}
            }
        }
        if let Some(c) = cats {
            p.sb_categories = c;
        }
        p
    }

    pub fn to_conf(&self) -> String {
        format!(
            "# CatTube settings\nlanguage = {}\naccent = {}\nmax_height = {}\ncodec = {}\nhdr = {}\nsubtitles = {}\nsubtitle_language = {}\nautoplay = {}\nsponsorblock = {}\nsponsorblock_categories = {}\nbuffer = {}\nregion = {}\nplayer_stats = {}\n",
            self.language.key(),
            self.accent,
            self.max_height,
            self.codec.key(),
            self.hdr,
            self.subs_on,
            self.sub_lang,
            self.autoplay.key(),
            self.sponsorblock,
            self.sb_categories.join(","),
            self.buffer,
            self.region,
            self.player_stats
        )
    }

    pub fn skips(&self, category: &str) -> bool {
        self.sb_categories.iter().any(|c| c == category)
    }
}

pub fn path(config: &Path) -> PathBuf {
    config.join("settings.conf")
}

pub fn load(config: &Path) -> Prefs {
    let low_power = cattube_core::env::low_power();
    let tight_memory = cattube_core::env::tight_memory();
    std::fs::read_to_string(path(config))
        .map(|t| Prefs::parse(&t, low_power, tight_memory))
        .unwrap_or_else(|_| Prefs::defaults_for(low_power, tight_memory))
}

pub fn save(config: &Path, p: &Prefs) -> std::io::Result<()> {
    std::fs::create_dir_all(config)?;
    cattube_core::util::write_atomic(&path(config), &p.to_conf())
}

/// The next value in `list` in `delta`'s direction, wrapping.
pub fn cycle<T: PartialEq + Copy>(list: &[T], cur: T, delta: i32) -> T {
    let n = list.len() as i32;
    let i = list.iter().position(|x| *x == cur).unwrap_or(0) as i32;
    list[(i + delta).rem_euclid(n) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cattube_core::player::RESOLUTIONS;

    #[test]
    fn round_trip() {
        let p = Prefs {
            accent: "teal".into(),
            language: crate::i18n::Language::Portuguese,
            max_height: LIMITS.clamp_height(1080),
            codec: LIMITS.allowed_codec(Codec::Av1),
            hdr: false,
            subs_on: true,
            sub_lang: "de".into(),
            autoplay: Autoplay::Loop,
            sponsorblock: false,
            sb_categories: vec!["sponsor".into(), "intro".into()],
            buffer: 768,
            region: "DE".into(),
            player_stats: true,
        };
        assert_eq!(Prefs::parse(&p.to_conf(), false, false), p);
        assert_eq!(Prefs::parse(&p.to_conf(), true, false), p);
        let junk = Prefs::parse(
            "max_height = 999\nspeed = 7\ncodec = xyz\nsponsorblock_categories = sponsor,evil\n",
            false,
            false,
        );
        assert_eq!(
            (junk.max_height, junk.codec),
            (LIMITS.clamp_height(2160), LIMITS.allowed_codec(Codec::Vp9))
        );
        assert_eq!(junk.sb_categories, vec!["sponsor".to_string()]);
        assert_eq!(cycle(&RESOLUTIONS, 480, 1), 0);
    }

    #[test]
    fn low_power_defaults_fill_only_missing_settings() {
        let p = Prefs::parse("accent = teal\nmax_height = 1080\n", true, false);
        assert_eq!(p.accent, "teal");
        assert_eq!(
            (p.max_height, p.codec, p.hdr, p.buffer),
            (
                LIMITS.clamp_height(1080),
                LIMITS.allowed_codec(Codec::Avc),
                false,
                64
            )
        );
        assert_eq!(
            Prefs::parse("", true, false).max_height,
            LIMITS.clamp_height(720)
        );
        // 1 GiB TV boxes default to 32 MiB buffer unless a setting already exists.
        assert_eq!(Prefs::parse("", true, true).buffer, 32);
        assert_eq!(Prefs::parse("buffer = 64\n", true, true).buffer, 64);
        assert_eq!(Prefs::parse("buffer = 32\n", false, false).buffer, 32);
    }
}
