//! Pure stream-selection, URL validation, EDL assembly, and chapter
//! metadata formatting for direct playback without mpv's `ytdl_hook`.

use crate::mpv::{Json, is_playable_url, option_value, parse_json};
use crate::player::Codec;
use crate::youtube::is_video_id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamSource {
    #[default]
    Ytdl,
    Innertube,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoFormat {
    pub url: String,
    pub height: u32,
    pub fps: f64,
    pub vcodec: String,
    pub acodec: String,
    pub hdr: bool,
    pub protocol: String,
    pub tbr: f64,
    pub format_id: String,
    pub available_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioFormat {
    pub url: String,
    pub acodec: String,
    pub abr: f64,
    pub language: String,
    pub title: String,
    pub is_default: bool,
    pub protocol: String,
    pub available_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleTrack {
    pub lang: String,
    pub name: String,
    pub url: String,
    pub auto: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub start_time: f64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResolvedStream {
    pub video_id: String,
    pub title: String,
    pub is_live: bool,
    pub duration: Option<f64>,
    pub user_agent: String,
    pub headers: Vec<(String, String)>,
    pub videos: Vec<VideoFormat>,
    pub audios: Vec<AudioFormat>,
    pub subtitles: Vec<SubtitleTrack>,
    pub chapters: Vec<Chapter>,
    pub source: StreamSource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectedPlayback {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub extra_audios: Vec<AudioFormat>,
    pub is_live: bool,
    pub height: u32,
    pub available_at: Option<u64>,
    pub user_agent: String,
    pub headers: Vec<(String, String)>,
}

fn clean_header_part(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

fn json_u32(v: Option<&Json>) -> u32 {
    v.and_then(Json::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or(0, |n| n.round() as u32)
}

fn json_u64(v: Option<&Json>) -> Option<u64> {
    v.and_then(Json::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n as u64)
}

fn json_f64(v: Option<&Json>) -> f64 {
    v.and_then(Json::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0)
}

fn json_str(v: Option<&Json>) -> String {
    v.and_then(Json::as_str).unwrap_or("").to_string()
}

/// Parse a `ytdl-server.py` `mode == "resolve"` JSON response (either the full
/// `{"ok": true, "stream": {...}}` envelope or the inner stream object).
pub fn parse_resolved_stream(json_text: &str) -> Option<ResolvedStream> {
    let root = parse_json(json_text.trim())?;
    if root.get("ok").and_then(Json::as_bool) == Some(false) {
        return None;
    }
    let obj = root.get("stream").unwrap_or(&root);
    let video_id = obj.get("video_id").and_then(Json::as_str)?;
    if !is_video_id(video_id) {
        return None;
    }
    let title = json_str(obj.get("title"));
    let is_live = obj.get("is_live").and_then(Json::as_bool).unwrap_or(false);
    let duration = obj
        .get("duration")
        .and_then(Json::as_f64)
        .filter(|d| d.is_finite() && *d > 0.0);
    let user_agent = clean_header_part(&json_str(obj.get("user_agent")));

    let mut headers = Vec::new();
    if let Some(Json::Obj(kv)) = obj.get("headers") {
        for (k, v) in kv {
            if let Some(val) = v.as_str() {
                let k = clean_header_part(k);
                let val = clean_header_part(val);
                if !k.is_empty() && !val.is_empty() {
                    headers.push((k, val));
                }
            }
        }
    }

    let mut videos = Vec::new();
    for v in obj.get("videos").and_then(Json::as_arr).unwrap_or(&[]) {
        let url = json_str(v.get("url"));
        if !is_playable_url(&url) {
            continue;
        }
        videos.push(VideoFormat {
            url,
            height: json_u32(v.get("height")),
            fps: json_f64(v.get("fps")),
            vcodec: json_str(v.get("vcodec")),
            acodec: json_str(v.get("acodec")),
            hdr: v.get("hdr").and_then(Json::as_bool).unwrap_or(false),
            protocol: json_str(v.get("protocol")),
            tbr: json_f64(v.get("tbr")),
            format_id: json_str(v.get("format_id")),
            available_at: json_u64(v.get("available_at")),
        });
    }
    if videos.is_empty() {
        return None;
    }

    let mut audios = Vec::new();
    for a in obj.get("audios").and_then(Json::as_arr).unwrap_or(&[]) {
        let url = json_str(a.get("url"));
        if !is_playable_url(&url) {
            continue;
        }
        audios.push(AudioFormat {
            url,
            acodec: json_str(a.get("acodec")),
            abr: json_f64(a.get("abr")),
            language: json_str(a.get("language")),
            title: json_str(a.get("title")),
            is_default: a.get("is_default").and_then(Json::as_bool).unwrap_or(false),
            protocol: json_str(a.get("protocol")),
            available_at: json_u64(a.get("available_at")),
        });
    }

    let mut subtitles = Vec::new();
    for s in obj.get("subtitles").and_then(Json::as_arr).unwrap_or(&[]) {
        let url = json_str(s.get("url"));
        let lang = json_str(s.get("lang"));
        if !is_playable_url(&url) || lang.is_empty() {
            continue;
        }
        subtitles.push(SubtitleTrack {
            lang,
            name: json_str(s.get("name")),
            url,
            auto: s.get("auto").and_then(Json::as_bool).unwrap_or(false),
        });
    }

    let mut chapters = Vec::new();
    for c in obj.get("chapters").and_then(Json::as_arr).unwrap_or(&[]) {
        let Some(start_time) = c
            .get("start_time")
            .and_then(Json::as_f64)
            .filter(|t| t.is_finite() && *t >= 0.0)
        else {
            continue;
        };
        let ctitle = json_str(c.get("title"));
        if !ctitle.trim().is_empty() {
            chapters.push(Chapter {
                start_time,
                title: ctitle,
            });
        }
    }

    Some(ResolvedStream {
        video_id: video_id.to_string(),
        title,
        is_live,
        duration,
        user_agent,
        headers,
        videos,
        audios,
        subtitles,
        chapters,
        source: StreamSource::Ytdl,
    })
}

fn sub_lang_bases(sub_langs: &str) -> Vec<String> {
    sub_langs
        .split(',')
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && {
                let mut parts = s.splitn(2, '-');
                let base = parts.next().unwrap_or("");
                let rest = parts.next();
                (2..=3).contains(&base.len())
                    && base.bytes().all(|b| b.is_ascii_alphabetic())
                    && rest.is_none_or(|r| {
                        !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
            }
        })
        .filter_map(|s| s.split('-').next().map(|b| b.to_ascii_lowercase()))
        .collect()
}

fn sub_lang_matches(lang: &str, bases: &[String]) -> bool {
    let low = lang.to_ascii_lowercase();
    let base = low.split('-').next().unwrap_or("");
    if !bases.iter().any(|b| b == base) {
        return false;
    }
    if low == base || low == format!("{base}-orig") {
        return true;
    }
    lang.get(base.len() + 1..)
        .and_then(|s| s.bytes().next())
        .is_some_and(|b| b.is_ascii_uppercase())
}

fn ensure_vtt_url(url: &str) -> String {
    if url.contains("fmt=") {
        return url.to_string();
    }
    if url.contains('?') {
        format!("{url}&fmt=vtt")
    } else {
        format!("{url}?fmt=vtt")
    }
}

/// The same caption track in YouTube's `json3` format (see [`captions_vtt`]).
pub fn json3_url(url: &str) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let kept: String = query
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("fmt="))
        .map(|kv| format!("{kv}&"))
        .collect();
    format!("{base}?{kept}fmt=json3")
}

fn vtt_time(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Automatic captions (`json3`) as WebVTT with one cue at a time. YouTube's
/// own VTT rolls two positioned lines, and mpv can keep an older line in one
/// row while the other changes. `None` without any text.
pub fn captions_vtt(json3: &str) -> Option<String> {
    let root = parse_json(json3)?;
    let mut cues: Vec<(u64, u64, String)> = Vec::new();
    for event in root.get("events").and_then(Json::as_arr)? {
        let raw: String = event
            .get("segs")
            .and_then(Json::as_arr)
            .unwrap_or(&[])
            .iter()
            .filter_map(|s| s.get("utf8").and_then(Json::as_str))
            .collect();
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let (Some(start), Some(duration)) = (
            event.get("tStartMs").and_then(Json::as_f64),
            event.get("dDurationMs").and_then(Json::as_f64),
        ) else {
            continue;
        };
        if line.is_empty() || start < 0.0 || duration <= 0.0 {
            continue;
        }
        let (start, end) = (start as u64, (start + duration) as u64);
        match cues.last_mut() {
            Some((at, until, text)) if *at == start => {
                text.push(' ');
                text.push_str(&line);
                *until = (*until).max(end);
            }
            // Out of order: not a sequence this can show.
            Some((at, ..)) if start < *at => {}
            _ => cues.push((start, end, line)),
        }
    }
    if cues.is_empty() {
        return None;
    }
    let mut out = String::from("WEBVTT\n\n");
    for (i, (start, end, text)) in cues.iter().enumerate() {
        let end = cues.get(i + 1).map_or(*end, |next| next.0.min(*end));
        let text = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        out.push_str(&format!(
            "{} --> {}\n{text}\n\n",
            vtt_time(*start),
            vtt_time(end)
        ));
    }
    Some(out)
}

fn parse_mime_codecs(mime: &str) -> (bool, bool, String, String) {
    let lower = mime.to_ascii_lowercase();
    let is_video = lower.starts_with("video/");
    let is_audio = lower.starts_with("audio/");
    let codecs = mime
        .find("codecs=\"")
        .and_then(|i| {
            let rest = &mime[i + 8..];
            rest.find('"').map(|end| &rest[..end])
        })
        .unwrap_or("");
    let mut parts = codecs.split(',').map(str::trim);
    if is_video {
        let vcodec = parts.next().unwrap_or("").to_string();
        let acodec = parts
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("none")
            .to_string();
        (true, false, vcodec, acodec)
    } else if is_audio {
        let acodec = parts.next().unwrap_or("").to_string();
        (false, true, String::new(), acodec)
    } else {
        (false, false, String::new(), String::new())
    }
}

fn is_hdr_format(f: &Json) -> bool {
    let Some(tf) = f
        .get("colorInfo")
        .and_then(|c| c.get("transferCharacteristics"))
        .and_then(Json::as_str)
    else {
        return false;
    };
    let upper = tf.to_ascii_uppercase();
    upper.contains("SMPTEST2084")
        || upper.contains("ARIB_STD_B67")
        || upper.contains("PQ")
        || upper.contains("HLG")
}

fn parse_timestamp_prefix(line: &str) -> Option<(f64, &str)> {
    let s = line.trim_start();
    let s = s
        .strip_prefix('[')
        .or_else(|| s.strip_prefix('('))
        .unwrap_or(s);
    let ts_end = s
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(s.len());
    let ts_str = s[..ts_end].trim_end_matches(':');
    let rest = &s[ts_str.len()..];
    let nums: Vec<u64> = ts_str
        .split(':')
        .map(|p| {
            if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            p.parse::<u64>().map_err(|_| ())
        })
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let secs = match nums.as_slice() {
        [m, sec] if *sec < 60 => m.saturating_mul(60).saturating_add(*sec),
        [h, m, sec] if *m < 60 && *sec < 60 => h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*sec),
        _ => return None,
    };
    let rest = rest
        .strip_prefix(']')
        .or_else(|| rest.strip_prefix(')'))
        .unwrap_or(rest)
        .trim_start();
    let rest = rest.trim_start_matches(['-', '–', '—', ':', '|']).trim();
    if rest.is_empty() {
        return None;
    }
    Some((secs as f64, rest))
}

fn parse_description_chapters(desc: &str) -> Vec<Chapter> {
    let mut chapters = Vec::new();
    let mut prev_t = -1.0f64;
    for line in desc.lines() {
        let Some((t, title)) = parse_timestamp_prefix(line) else {
            continue;
        };
        if t < prev_t {
            return Vec::new();
        }
        prev_t = t;
        chapters.push(Chapter {
            start_time: t,
            title: title.to_string(),
        });
    }
    if chapters.len() >= 2 && chapters[0].start_time <= 5.0 {
        chapters
    } else {
        Vec::new()
    }
}

/// Parse an InnerTube fast-path (`VISIONOS`) `/player` response directly into a
/// [`ResolvedStream`]. Returns `None` if the video is live, unavailable, uses
/// `signatureCipher`/`cipher`, or lacks adaptive HD + audio streams.
pub fn parse_innertube_player(
    body: &str,
    video_id: &str,
    sub_langs: &str,
) -> Option<ResolvedStream> {
    if !is_video_id(video_id) {
        return None;
    }
    let root = parse_json(body.trim())?;
    let status = root
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(Json::as_str)?;
    if status != "OK" {
        return None;
    }
    let vd = root.get("videoDetails");
    if vd.and_then(|d| d.get("isLive")).and_then(Json::as_bool) == Some(true) {
        return None;
    }
    let sd = root.get("streamingData")?;
    let adaptive = sd.get("adaptiveFormats").and_then(Json::as_arr)?;
    if adaptive.is_empty() {
        return None;
    }
    let muxed = sd.get("formats").and_then(Json::as_arr).unwrap_or(&[]);

    let mut videos = Vec::new();
    let mut audios = Vec::new();
    let mut adaptive_video_count = 0usize;

    for (from_adaptive, list) in [(true, adaptive), (false, muxed)] {
        for f in list {
            if f.get("signatureCipher").is_some() || f.get("cipher").is_some() {
                return None;
            }
            let url = json_str(f.get("url"));
            if !is_playable_url(&url) {
                continue;
            }
            let mime = json_str(f.get("mimeType"));
            let (is_video, is_audio, vcodec, acodec) = parse_mime_codecs(&mime);
            let bitrate_kbps =
                json_f64(f.get("averageBitrate").or_else(|| f.get("bitrate"))) / 1000.0;
            if is_video {
                let height = json_u32(f.get("height"));
                if height == 0 || vcodec.is_empty() {
                    continue;
                }
                let final_acodec = if from_adaptive {
                    "none".to_string()
                } else if acodec == "none" && json_u32(f.get("audioChannels")) > 0 {
                    "mp4a.40.2".to_string()
                } else {
                    acodec
                };
                if from_adaptive {
                    adaptive_video_count += 1;
                }
                let format_id = f
                    .get("itag")
                    .and_then(Json::as_f64)
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| (n.round() as u64).to_string())
                    .unwrap_or_default();
                videos.push(VideoFormat {
                    url,
                    height,
                    fps: json_f64(f.get("fps")),
                    vcodec,
                    acodec: final_acodec,
                    hdr: is_hdr_format(f),
                    protocol: "https".to_string(),
                    tbr: bitrate_kbps,
                    format_id,
                    available_at: None,
                });
            } else if is_audio && from_adaptive && !acodec.is_empty() {
                let track = f.get("audioTrack");
                let track_id = track
                    .and_then(|t| t.get("id"))
                    .and_then(Json::as_str)
                    .unwrap_or("");
                let language = track_id.split('.').next().unwrap_or("").to_string();
                let title = track
                    .and_then(|t| t.get("displayName"))
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_default = track
                    .and_then(|t| t.get("audioIsDefault"))
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                audios.push(AudioFormat {
                    url,
                    acodec,
                    abr: bitrate_kbps,
                    language,
                    title,
                    is_default,
                    protocol: "https".to_string(),
                    available_at: None,
                });
            }
        }
    }

    if adaptive_video_count == 0 || audios.is_empty() {
        return None;
    }

    let bases = sub_lang_bases(sub_langs);
    let mut subtitles = Vec::new();
    if !bases.is_empty()
        && let Some(tracks) = root
            .get("captions")
            .and_then(|c| c.get("playerCaptionsTracklistRenderer"))
            .and_then(|r| r.get("captionTracks"))
            .and_then(Json::as_arr)
    {
        for t in tracks {
            let lang = json_str(t.get("languageCode"));
            let base_url = json_str(t.get("baseUrl"));
            if lang.is_empty()
                || !sub_lang_matches(&lang, &bases)
                || !is_playable_url(&base_url)
                || base_url.contains("tlang=")
            {
                continue;
            }
            let name = {
                let n = crate::youtube::text(t.get("name"));
                if n.is_empty() { lang.clone() } else { n }
            };
            let auto = t.get("kind").and_then(Json::as_str) == Some("asr");
            subtitles.push(SubtitleTrack {
                lang,
                name,
                url: ensure_vtt_url(&base_url),
                auto,
            });
        }
    }

    let title = vd
        .and_then(|d| d.get("title"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    let duration = vd
        .and_then(|d| d.get("lengthSeconds"))
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .filter(|d| d.is_finite() && *d > 0.0);
    let chapters = vd
        .and_then(|d| d.get("shortDescription"))
        .and_then(Json::as_str)
        .map(parse_description_chapters)
        .unwrap_or_default();

    Some(ResolvedStream {
        video_id: video_id.to_string(),
        title,
        is_live: false,
        duration,
        user_agent: crate::youtube::FASTPATH_USER_AGENT.to_string(),
        headers: Vec::new(),
        videos,
        audios,
        subtitles,
        chapters,
        source: StreamSource::Innertube,
    })
}

fn codec_matches(vcodec: &str, codec: Codec) -> bool {
    codec.matches(vcodec)
}

fn is_av1(vcodec: &str) -> bool {
    vcodec.starts_with("av01")
}

/// HLS (m3u8): YouTube's VOD playlists do not open inside an EDL (HTTP 400).
fn is_hls(protocol: &str) -> bool {
    protocol.starts_with("m3u8")
}

fn is_muxed(v: &VideoFormat) -> bool {
    !v.acodec.is_empty() && v.acodec != "none"
}

fn best_audio_for(audios: &[AudioFormat]) -> Option<&AudioFormat> {
    audios.iter().max_by(|a, b| {
        u8::from(!is_hls(&a.protocol))
            .cmp(&u8::from(!is_hls(&b.protocol)))
            .then_with(|| a.is_default.cmp(&b.is_default))
            .then_with(|| {
                let pa = audio_codec_rank(&a.acodec);
                let pb = audio_codec_rank(&b.acodec);
                pa.cmp(&pb)
            })
            .then_with(|| a.abr.total_cmp(&b.abr))
    })
}

fn audio_codec_rank(acodec: &str) -> u8 {
    if acodec.contains("opus") {
        2
    } else if acodec.starts_with("mp4a") {
        1
    } else {
        0
    }
}

fn pick_best<F>(
    videos: &[VideoFormat],
    has_audio: bool,
    is_live: bool,
    hdr_pref: bool,
    pref_codec: Codec,
    pred: F,
) -> Option<&VideoFormat>
where
    F: Fn(&VideoFormat) -> bool,
{
    videos
        .iter()
        .filter(|v| {
            let playable_audio = has_audio || is_muxed(v);
            playable_audio && pred(v)
        })
        .max_by(|a, b| {
            // For live streams, prefer already-muxed streams (e.g., HLS) so audio stays synchronized.
            let live_mux_a = u8::from(is_live && is_muxed(a));
            let live_mux_b = u8::from(is_live && is_muxed(b));
            // For VOD, direct (https) streams over HLS, at any height: yt-dlp's
            // own order, and an HLS playlist does not open inside the EDL.
            let vod_direct_a = u8::from(!is_live && !is_hls(&a.protocol));
            let vod_direct_b = u8::from(!is_live && !is_hls(&b.protocol));
            // For VOD with separate audio, prefer video-only adaptive streams over legacy muxed streams.
            let vod_sep_a = u8::from(!is_live && has_audio && !is_muxed(a));
            let vod_sep_b = u8::from(!is_live && has_audio && !is_muxed(b));
            live_mux_a
                .cmp(&live_mux_b)
                .then_with(|| vod_direct_a.cmp(&vod_direct_b))
                .then_with(|| vod_sep_a.cmp(&vod_sep_b))
                .then_with(|| a.height.cmp(&b.height))
                .then_with(|| {
                    u8::from(codec_matches(&a.vcodec, pref_codec))
                        .cmp(&u8::from(codec_matches(&b.vcodec, pref_codec)))
                })
                .then_with(|| u8::from(hdr_pref && a.hdr).cmp(&u8::from(hdr_pref && b.hdr)))
                .then_with(|| a.fps.total_cmp(&b.fps))
                .then_with(|| a.tbr.total_cmp(&b.tbr))
        })
}

/// Select the best matching video + audio pair for the active playback preferences,
/// following the same quality/codec/low-power rules as [`crate::player::format_string`].
/// Streams outside the build's limits ([`crate::player::LIMITS`]) are never chosen.
pub fn select_stream(
    resolved: &ResolvedStream,
    max_height: u32,
    codec: Codec,
    hdr: bool,
    low_power: bool,
) -> Option<SelectedPlayback> {
    select_stream_in(
        crate::player::LIMITS,
        resolved,
        max_height,
        codec,
        hdr,
        low_power,
    )
}

fn select_stream_in(
    limits: crate::player::BuildLimits,
    resolved: &ResolvedStream,
    max_height: u32,
    codec: Codec,
    hdr: bool,
    low_power: bool,
) -> Option<SelectedPlayback> {
    let max_height = limits.clamp_height(max_height);
    let codec = limits.allowed_codec(codec);
    let videos: std::borrow::Cow<[VideoFormat]> = if limits == crate::player::BuildLimits::NONE {
        std::borrow::Cow::Borrowed(&resolved.videos)
    } else {
        resolved
            .videos
            .iter()
            .filter(|v| limits.allows(&v.vcodec, v.height))
            .cloned()
            .collect()
    };
    if videos.is_empty() {
        return None;
    }
    let primary_audio = if resolved.is_live {
        None
    } else {
        best_audio_for(&resolved.audios)
    };
    let has_audio = primary_audio.is_some();
    let height_ok = |v: &VideoFormat| max_height == 0 || (v.height > 0 && v.height <= max_height);
    let sdr_ok = |v: &VideoFormat| hdr || !v.hdr;
    let fps30 = |v: &VideoFormat| v.fps <= 0.0 || v.fps <= 30.5;
    let fps60 = |v: &VideoFormat| v.fps <= 0.0 || v.fps <= 60.5;

    let mut chosen: Option<&VideoFormat> = None;
    if low_power {
        match codec {
            Codec::Avc => {
                if max_height > 720 {
                    chosen = chosen.or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            v.height > 720
                                && v.height <= max_height
                                && sdr_ok(v)
                                && fps30(v)
                                && codec_matches(&v.vcodec, Codec::Avc)
                        })
                    });
                    chosen = chosen.or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            v.height > 0
                                && v.height <= 720
                                && sdr_ok(v)
                                && fps60(v)
                                && codec_matches(&v.vcodec, Codec::Avc)
                        })
                    });
                } else if max_height > 0 {
                    chosen = chosen.or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v)
                                && sdr_ok(v)
                                && fps60(v)
                                && codec_matches(&v.vcodec, Codec::Avc)
                        })
                    });
                } else {
                    chosen = chosen.or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            sdr_ok(v) && fps30(v) && codec_matches(&v.vcodec, Codec::Avc)
                        })
                    });
                }
                chosen = chosen
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && fps30(v) && !is_av1(&v.vcodec)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && !is_av1(&v.vcodec)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && fps30(v)
                        })
                    });
            }
            Codec::Vp9 => {
                chosen = chosen
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v)
                                && sdr_ok(v)
                                && fps30(v)
                                && codec_matches(&v.vcodec, Codec::Vp9)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && fps30(v) && !is_av1(&v.vcodec)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && !is_av1(&v.vcodec)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && fps30(v)
                        })
                    });
            }
            Codec::Av1 => {
                chosen = chosen
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v)
                                && sdr_ok(v)
                                && fps30(v)
                                && codec_matches(&v.vcodec, Codec::Av1)
                        })
                    })
                    .or_else(|| {
                        pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                            height_ok(v) && sdr_ok(v) && fps30(v)
                        })
                    });
            }
        }
    }

    // General / fallback tiers.
    chosen = chosen
        .or_else(|| {
            pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                height_ok(v) && sdr_ok(v) && codec_matches(&v.vcodec, codec)
            })
        })
        .or_else(|| {
            pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |v| {
                height_ok(v) && sdr_ok(v)
            })
        })
        .or_else(|| pick_best(&videos, has_audio, resolved.is_live, hdr, codec, height_ok))
        .or_else(|| pick_best(&videos, has_audio, resolved.is_live, hdr, codec, |_| true))
        .or_else(|| videos.first());

    let video = chosen?;
    let muxed = is_muxed(video);
    // A video-only stream with no audio to pair would play silent (YouTube's
    // live HLS now comes as separate video and audio playlists): None leaves
    // it to ytdl_hook, which pairs them.
    if !muxed && (resolved.is_live || primary_audio.is_none()) {
        return None;
    }
    let audio = if resolved.is_live || muxed {
        None
    } else {
        primary_audio
    };

    let mut extra_audios = Vec::new();
    if let Some(main_audio) = audio {
        let mut seen: Vec<(String, String)> = vec![(
            main_audio.language.to_ascii_lowercase(),
            main_audio.title.to_ascii_lowercase(),
        )];
        for a in &resolved.audios {
            if a.url == main_audio.url {
                continue;
            }
            let key = (
                a.language.to_ascii_lowercase(),
                a.title.to_ascii_lowercase(),
            );
            if key == (String::new(), String::new()) || seen.contains(&key) {
                continue;
            }
            seen.push(key);
            extra_audios.push(a.clone());
        }
    }

    let available_at = match (video.available_at, audio.and_then(|a| a.available_at)) {
        (Some(va), Some(aa)) => Some(va.max(aa)),
        (Some(va), None) => Some(va),
        (None, Some(aa)) => Some(aa),
        (None, None) => None,
    };

    Some(SelectedPlayback {
        video_url: video.url.clone(),
        audio_url: audio.map(|a| a.url.clone()),
        extra_audios,
        is_live: resolved.is_live,
        height: video.height,
        available_at,
        user_agent: resolved.user_agent.clone(),
        headers: resolved.headers.clone(),
    })
}

/// Build an mpv playback URI for `video_url` and optional separate `audio_url`.
/// Separate streams use mpv's length-prefixed `edl://` syntax so special URL
/// characters (commas, semicolons, percent signs) are never misinterpreted.
pub fn edl_uri(video_url: &str, audio_url: Option<&str>) -> String {
    match audio_url {
        None => video_url.to_string(),
        Some(audio) => format!(
            "edl://!no_clip;!no_chapters;{};!new_stream;!no_clip;!no_chapters;{}",
            option_value(video_url),
            option_value(audio)
        ),
    }
}

fn escape_ffmetadata(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '=' | ';' | '#' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Format video chapters as an FFmpeg `;FFMETADATA1` file for `chapters-file=`.
pub fn ffmetadata_chapters(chapters: &[Chapter], duration: Option<f64>) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for (i, ch) in chapters.iter().enumerate() {
        let start = ch.start_time.max(0.0);
        let end = chapters
            .get(i + 1)
            .map(|next| next.start_time.max(start))
            .or_else(|| duration.filter(|d| d.is_finite() && *d > start))
            .unwrap_or(start + 1.0);
        let start_ms = (start * 1000.0).round() as u64;
        let end_ms = (end.max(start) * 1000.0).round() as u64;
        out.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={start_ms}\nEND={end_ms}\ntitle={}\n",
            escape_ffmetadata(&ch.title)
        ));
    }
    out
}

/// The request headers a resolved stream may carry to mpv (what mpv's
/// `ytdl_hook` passes on, and `Origin`).
const PASSED_HEADERS: [&str; 4] = ["Cookie", "Referer", "X-Forwarded-For", "Origin"];

/// Build per-file options for `mpv` `loadfile` when loading a resolved stream
/// directly. No per-file `ytdl=no`: turning `ytdl` off unloads mpv's
/// `ytdl_hook` and turning it back on reloads it asynchronously, racing the
/// next `loadfile`. The hook skips these URLs by itself: an `edl://` is not
/// http, and googlevideo URLs are in its `exclude` (see `mpv_argv_idle`).
pub fn loadfile_options(
    start: f64,
    is_live: bool,
    title: &str,
    user_agent: &str,
    chapters_file: Option<&str>,
    headers: &[(String, String)],
) -> String {
    let mut opts: Vec<String> = Vec::new();
    if !is_live && start.is_finite() && start > 0.0 {
        opts.push(format!("start={start:.3}"));
    }
    if !title.trim().is_empty() {
        opts.push(format!("force-media-title={}", option_value(title)));
    }
    if !user_agent.is_empty() {
        opts.push(format!("user-agent={}", option_value(user_agent)));
    }
    if let Some(cf) = chapters_file
        && !cf.is_empty()
    {
        opts.push(format!("chapters-file={}", option_value(cf)));
    }
    // Only the headers mpv's ytdl_hook passes on (plus Origin), never
    // yt-dlp's generic browser ones (Accept, Accept-Language, Sec-Fetch-Mode).
    // http-header-fields is a comma-separated list: "Accept: text/html,
    // application/xhtml+xml,..." became several broken header lines, and
    // googlevideo answered every stream with HTTP 400. A value with a comma
    // (or a backslash, mpv's list escape) cannot travel safely: it is left out.
    let extra_headers: Vec<String> = headers
        .iter()
        .filter(|(k, v)| {
            PASSED_HEADERS.iter().any(|h| k.eq_ignore_ascii_case(h))
                && !v.is_empty()
                && !v.contains([',', '\\'])
                && !v.chars().any(char::is_control)
        })
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    if !extra_headers.is_empty() {
        opts.push(format!(
            "http-header-fields={}",
            option_value(&extra_headers.join(","))
        ));
    }
    opts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_resolved(live: bool) -> ResolvedStream {
        ResolvedStream {
            video_id: "WhWc3b3KhnY".into(),
            title: "Test, Video = 1".into(),
            is_live: live,
            duration: Some(300.0),
            user_agent: "Mozilla/5.0".into(),
            headers: vec![
                ("User-Agent".into(), "Mozilla/5.0".into()),
                ("Origin".into(), "https://www.youtube.com".into()),
            ],
            videos: vec![
                VideoFormat {
                    url: "https://cdn.example/18.mp4".into(),
                    height: 360,
                    fps: 30.0,
                    vcodec: "avc1.42001E".into(),
                    acodec: "mp4a.40.2".into(),
                    hdr: false,
                    protocol: "https".into(),
                    tbr: 500.0,
                    format_id: "18".into(),
                    available_at: None,
                },
                VideoFormat {
                    url: "https://cdn.example/avc720_60.mp4".into(),
                    height: 720,
                    fps: 60.0,
                    vcodec: "avc1.640020".into(),
                    acodec: "none".into(),
                    hdr: false,
                    protocol: "https".into(),
                    tbr: 2200.0,
                    format_id: "298".into(),
                    available_at: Some(100),
                },
                VideoFormat {
                    url: "https://cdn.example/avc1080_30.mp4".into(),
                    height: 1080,
                    fps: 30.0,
                    vcodec: "avc1.640028".into(),
                    acodec: "none".into(),
                    hdr: false,
                    protocol: "https".into(),
                    tbr: 3200.0,
                    format_id: "137".into(),
                    available_at: None,
                },
                VideoFormat {
                    url: "https://cdn.example/vp9_1080_60.webm".into(),
                    height: 1080,
                    fps: 60.0,
                    vcodec: "vp09.00.41.08".into(),
                    acodec: "none".into(),
                    hdr: false,
                    protocol: "https".into(),
                    tbr: 3600.0,
                    format_id: "303".into(),
                    available_at: None,
                },
                VideoFormat {
                    url: "https://cdn.example/vp9_1080_30_hdr.webm".into(),
                    height: 1080,
                    fps: 30.0,
                    vcodec: "vp09.02.41.10".into(),
                    acodec: "none".into(),
                    hdr: true,
                    protocol: "https".into(),
                    tbr: 4500.0,
                    format_id: "335".into(),
                    available_at: None,
                },
                VideoFormat {
                    url: "https://cdn.example/av1_720_30.mp4".into(),
                    height: 720,
                    fps: 30.0,
                    vcodec: "av01.0.05M.08".into(),
                    acodec: "none".into(),
                    hdr: false,
                    protocol: "https".into(),
                    tbr: 1500.0,
                    format_id: "398".into(),
                    available_at: None,
                },
            ],
            audios: vec![
                AudioFormat {
                    url: "https://cdn.example/audio_en.webm".into(),
                    acodec: "opus".into(),
                    abr: 128.0,
                    language: "en".into(),
                    title: "English".into(),
                    is_default: true,
                    protocol: "https".into(),
                    available_at: Some(120),
                },
                AudioFormat {
                    url: "https://cdn.example/audio_pt.m4a".into(),
                    acodec: "mp4a.40.2".into(),
                    abr: 128.0,
                    language: "pt".into(),
                    title: "Portuguese".into(),
                    is_default: false,
                    protocol: "https".into(),
                    available_at: None,
                },
            ],
            subtitles: vec![],
            chapters: vec![],
            source: StreamSource::Ytdl,
        }
    }

    #[test]
    fn parse_resolved_stream_validates_urls_and_fields() {
        let raw = r#"{
            "ok": true,
            "stream": {
                "video_id": "WhWc3b3KhnY",
                "title": "Spring",
                "is_live": false,
                "duration": 465.5,
                "user_agent": "UA\nEvil",
                "headers": {"Referer": "https://www.youtube.com/"},
                "videos": [
                    {"url": "javascript:alert(1)", "height": 1080, "fps": 30, "vcodec": "avc1", "acodec": "none"},
                    {"url": "https://cdn.example/v.mp4", "height": 720, "fps": 30, "vcodec": "avc1.64001f", "acodec": "none", "hdr": false, "tbr": 1800, "format_id": "136", "available_at": 1700000000}
                ],
                "audios": [
                    {"url": "https://cdn.example/a.webm", "acodec": "opus", "abr": 128, "language": "en", "title": "English", "is_default": true}
                ],
                "subtitles": [
                    {"lang": "en", "name": "English", "url": "https://www.youtube.com/api/timedtext?v=1", "auto": false}
                ],
                "chapters": [
                    {"start_time": 0, "title": "Intro"},
                    {"start_time": 42.5, "title": "Main"}
                ]
            }
        }"#;
        let parsed = parse_resolved_stream(raw).unwrap();
        assert_eq!(parsed.video_id, "WhWc3b3KhnY");
        assert_eq!(parsed.user_agent, "UAEvil");
        assert_eq!(parsed.videos.len(), 1);
        assert_eq!(parsed.videos[0].available_at, Some(1700000000));
        assert_eq!(parsed.audios.len(), 1);
        assert_eq!(parsed.subtitles.len(), 1);
        assert_eq!(parsed.chapters.len(), 2);
        assert!(parse_resolved_stream(r#"{"ok":false,"error":"nope"}"#).is_none());
        assert!(parse_resolved_stream(r#"{"video_id":"bad"}"#).is_none());
    }

    #[test]
    fn select_stream_follows_low_power_and_standard_policies() {
        let s = sample_resolved(false);

        // Low-power AVC capped at 720p picks 720p60 AVC and opus audio, propagates max available_at.
        let lp720 = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            720,
            Codec::Avc,
            false,
            true,
        )
        .unwrap();
        assert_eq!(lp720.video_url, "https://cdn.example/avc720_60.mp4");
        assert_eq!(
            lp720.audio_url.as_deref(),
            Some("https://cdn.example/audio_en.webm")
        );
        assert_eq!(lp720.available_at, Some(120));
        assert_eq!(lp720.extra_audios.len(), 1);
        assert_eq!(lp720.extra_audios[0].language, "pt");

        // Low-power AVC capped at 1080p prefers 1080p30 AVC over 720p60.
        let lp1080 = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            1080,
            Codec::Avc,
            false,
            true,
        )
        .unwrap();
        assert_eq!(lp1080.video_url, "https://cdn.example/avc1080_30.mp4");

        // Low-power VP9 avoids 60fps and avoids AV1, falling back to 1080p30 AVC when VP9 30fps SDR is absent.
        let lp_vp9 = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            1080,
            Codec::Vp9,
            false,
            true,
        )
        .unwrap();
        assert_eq!(lp_vp9.video_url, "https://cdn.example/avc1080_30.mp4");

        // Standard VP9 SDR 1080p picks 1080p60 VP9 (not HDR).
        let std_vp9 = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            1080,
            Codec::Vp9,
            false,
            false,
        )
        .unwrap();
        assert_eq!(std_vp9.video_url, "https://cdn.example/vp9_1080_60.webm");

        // Standard VP9 with HDR enabled picks HDR VP9.
        let std_hdr = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            1080,
            Codec::Vp9,
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            std_hdr.video_url,
            "https://cdn.example/vp9_1080_30_hdr.webm"
        );

        // Explicit AV1 choice picks AV1.
        let av1 = select_stream_in(
            crate::player::BuildLimits::NONE,
            &s,
            720,
            Codec::Av1,
            false,
            true,
        )
        .unwrap();
        assert_eq!(av1.video_url, "https://cdn.example/av1_720_30.mp4");
    }

    #[test]
    fn select_stream_keeps_within_the_build_limits() {
        use crate::player::BuildLimits;
        let s = sample_resolved(false);
        let avc_720 = BuildLimits {
            max_height: 720,
            codecs: &[Codec::Avc],
        };
        // "Best" and a VP9 preference still end at 720p AVC.
        for (h, codec, low_power) in [(0, Codec::Vp9, false), (1080, Codec::Av1, true)] {
            let sel = select_stream_in(avc_720, &s, h, codec, false, low_power).unwrap();
            assert_eq!(sel.video_url, "https://cdn.example/avc720_60.mp4");
        }
        // Only VP9: never the AVC or AV1 streams, even as a last resort.
        let vp9 = BuildLimits {
            max_height: 0,
            codecs: &[Codec::Vp9],
        };
        let sel = select_stream_in(vp9, &s, 720, Codec::Avc, false, true).unwrap();
        assert!(sel.video_url.ends_with(".webm"), "{}", sel.video_url);
        let none = BuildLimits {
            max_height: 480,
            codecs: &[Codec::Vp9],
        };
        assert_eq!(
            select_stream_in(none, &s, 0, Codec::Vp9, false, false),
            None
        );
    }

    #[test]
    fn select_stream_omits_audio_for_live_and_muxed_streams() {
        let mut live = sample_resolved(true);
        live.videos = vec![VideoFormat {
            url: "https://cdn.example/live.m3u8".into(),
            height: 720,
            fps: 30.0,
            vcodec: "avc1".into(),
            acodec: "mp4a.40.2".into(),
            hdr: false,
            protocol: "m3u8_native".into(),
            tbr: 2000.0,
            format_id: "95".into(),
            available_at: None,
        }];
        let picked = select_stream_in(
            crate::player::BuildLimits::NONE,
            &live,
            720,
            Codec::Avc,
            false,
            true,
        )
        .unwrap();
        assert!(picked.audio_url.is_none());
        assert!(picked.extra_audios.is_empty());
    }

    #[test]
    fn automatic_captions_become_one_cue_at_a_time() {
        let json = r#"{"wireMagic":"pb3","events":[
            {"tStartMs":0,"dDurationMs":60000,"id":1,"wpWinPosId":1},
            {"tStartMs":1200,"dDurationMs":4000,"segs":[{"utf8":"hello"},{"utf8":" world","tOffsetMs":300}]},
            {"tStartMs":3000,"dDurationMs":2200,"aAppend":1,"segs":[{"utf8":"\n"}]},
            {"tStartMs":3010,"dDurationMs":2000,"segs":[{"utf8":"a <b> & c"}]},
            {"tStartMs":3010,"dDurationMs":3000,"segs":[{"utf8":"same time"}]},
            {"tStartMs":100,"dDurationMs":50,"segs":[{"utf8":"late"}]},
            {"tStartMs":3723004,"dDurationMs":1000,"segs":[{"utf8":"end"}]}
        ]}"#;
        assert_eq!(
            captions_vtt(json).unwrap(),
            "WEBVTT\n\n\
             00:00:01.200 --> 00:00:03.010\nhello world\n\n\
             00:00:03.010 --> 00:00:06.010\na &lt;b&gt; &amp; c same time\n\n\
             01:02:03.004 --> 01:02:04.004\nend\n\n"
        );
        assert_eq!(captions_vtt(r#"{"events":[]}"#), None);
        assert_eq!(captions_vtt("<html>"), None);
        assert_eq!(
            json3_url("https://y/api/timedtext?fmt=vtt&lang=en&kind=asr"),
            "https://y/api/timedtext?lang=en&kind=asr&fmt=json3"
        );
        assert_eq!(json3_url("https://y/t"), "https://y/t?fmt=json3");
    }

    #[test]
    fn select_stream_never_picks_a_silent_video_only_stream() {
        // live HLS as YouTube serves it now: video-only playlists, audio apart
        let mut live = sample_resolved(true);
        live.videos = [(1080, "270"), (720, "232")]
            .into_iter()
            .map(|(height, id)| VideoFormat {
                url: format!(
                    "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/{id}"
                ),
                height,
                fps: 30.0,
                vcodec: "avc1.4D401F".into(),
                acodec: "none".into(),
                hdr: false,
                protocol: "m3u8_native".into(),
                tbr: 2000.0,
                format_id: id.into(),
                available_at: None,
            })
            .collect();
        assert_eq!(
            select_stream_in(
                crate::player::BuildLimits::NONE,
                &live,
                720,
                Codec::Avc,
                false,
                true
            ),
            None
        );
        // a VOD without any audio format, likewise
        let mut vod = sample_resolved(false);
        vod.videos.retain(|v| !is_muxed(v));
        vod.audios.clear();
        assert!(!vod.videos.is_empty());
        assert_eq!(
            select_stream_in(
                crate::player::BuildLimits::NONE,
                &vod,
                720,
                Codec::Avc,
                false,
                true
            ),
            None
        );
    }

    #[test]
    fn select_stream_prefers_direct_over_hls_for_vod() {
        let mut vod = sample_resolved(false);
        let mut hls = vod.videos[0].clone();
        hls.url = "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/232".into();
        hls.protocol = "m3u8_native".into();
        hls.height = 720;
        hls.tbr = 99_999.0;
        hls.acodec = "none".into();
        vod.videos.push(hls);
        let picked = select_stream_in(
            crate::player::BuildLimits::NONE,
            &vod,
            1080,
            Codec::Avc,
            false,
            true,
        )
        .unwrap();
        assert!(
            !picked.video_url.contains("hls_playlist"),
            "{}",
            picked.video_url
        );
    }

    #[test]
    fn edl_ffmetadata_and_loadfile_options_quote_special_characters() {
        let v = "https://cdn.example/videoplayback?a=1,2;3%20x";
        let a = "https://cdn.example/audio?b=4;5";
        assert_eq!(edl_uri(v, None), v);
        let edl = edl_uri(v, Some(a));
        assert_eq!(
            edl,
            format!(
                "edl://!no_clip;!no_chapters;%{}%{v};!new_stream;!no_clip;!no_chapters;%{}%{a}",
                v.len(),
                a.len()
            )
        );

        let meta = ffmetadata_chapters(
            &[
                Chapter {
                    start_time: 0.0,
                    title: "Intro = 1; #test\\".into(),
                },
                Chapter {
                    start_time: 65.5,
                    title: "Part 2".into(),
                },
            ],
            Some(120.0),
        );
        assert!(meta.starts_with(";FFMETADATA1\n"));
        assert!(meta.contains("START=0\nEND=65500\ntitle=Intro \\= 1\\; \\#test\\\\\n"));
        assert!(meta.contains("START=65500\nEND=120000\ntitle=Part 2\n"));

        let opts = loadfile_options(
            42.5,
            false,
            "My, Title=1",
            "UA/1.0",
            Some("/tmp/ch,1.ffmeta"),
            &[
                ("User-Agent".into(), "Ignored".into()),
                ("Origin".into(), "https://www.youtube.com".into()),
            ],
        );
        assert!(!opts.contains("ytdl"));
        assert!(opts.starts_with("start=42.500,"));
        assert!(opts.contains("force-media-title=%11%My, Title=1"));
        assert!(opts.contains("user-agent=%6%UA/1.0"));
        assert!(opts.contains("chapters-file=%16%/tmp/ch,1.ffmeta"));
        assert!(opts.contains("http-header-fields=%31%Origin: https://www.youtube.com"));
        assert!(!opts.contains("Ignored"));

        // yt-dlp's browser headers never reach mpv: their commas split
        // http-header-fields into broken lines (googlevideo: HTTP 400)
        let ytdlp_headers = [
            (
                "Accept".to_string(),
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
            ),
            ("Accept-Language".to_string(), "en-us,en;q=0.5".to_string()),
            ("Sec-Fetch-Mode".to_string(), "navigate".to_string()),
            (
                "Referer".to_string(),
                "https://www.youtube.com/".to_string(),
            ),
            ("Cookie".to_string(), "a=1, b=2".to_string()),
        ];
        let opts = loadfile_options(0.0, false, "", "UA", None, &ytdlp_headers);
        assert_eq!(
            opts,
            "user-agent=%2%UA,http-header-fields=%33%Referer: https://www.youtube.com/"
        );

        let live_opts = loadfile_options(42.5, true, "", "", None, &[]);
        assert_eq!(live_opts, "");
    }

    #[test]
    fn parse_innertube_player_extracts_adaptive_vod_and_rejects_bad_states() {
        let valid = r#"{
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {
                "videoId": "WhWc3b3KhnY",
                "title": "VR Video",
                "lengthSeconds": "320",
                "isLive": false,
                "shortDescription": "Welcome!\n0:00 Intro\n1:30 - Middle Part\n2:45:Outro"
            },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 137,
                        "url": "https://cdn.example/1080.mp4",
                        "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                        "bitrate": 3200000,
                        "width": 1920,
                        "height": 1080,
                        "fps": 30
                    },
                    {
                        "itag": 335,
                        "url": "https://cdn.example/1080_hdr.webm",
                        "mimeType": "video/webm; codecs=\"vp09.02.41.10\"",
                        "bitrate": 4100000,
                        "height": 1080,
                        "fps": 60,
                        "colorInfo": {"transferCharacteristics": "TRANSFER_CHARACTERISTICS_SMPTEST2084"}
                    },
                    {
                        "itag": 251,
                        "url": "https://cdn.example/audio.webm",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 128000,
                        "audioTrack": {"id": "en.4", "displayName": "English", "audioIsDefault": true}
                    }
                ],
                "formats": [
                    {
                        "itag": 18,
                        "url": "https://cdn.example/18.mp4",
                        "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                        "bitrate": 500000,
                        "height": 360,
                        "fps": 30
                    }
                ]
            },
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        {"baseUrl": "https://www.youtube.com/api/timedtext?lang=en", "name": {"simpleText": "English"}, "languageCode": "en"},
                        {"baseUrl": "https://www.youtube.com/api/timedtext?lang=en&tlang=pt", "name": {"simpleText": "Bad"}, "languageCode": "pt"},
                        {"baseUrl": "https://www.youtube.com/api/timedtext?lang=fr", "name": {"simpleText": "French"}, "languageCode": "fr"}
                    ]
                }
            }
        }"#;
        let parsed = parse_innertube_player(valid, "WhWc3b3KhnY", "en").unwrap();
        assert_eq!(parsed.source, StreamSource::Innertube);
        assert_eq!(parsed.title, "VR Video");
        assert_eq!(parsed.duration, Some(320.0));
        assert_eq!(parsed.user_agent, crate::youtube::FASTPATH_USER_AGENT);
        assert_eq!(parsed.videos.len(), 3);
        assert!(parsed.videos[1].hdr);
        assert_eq!(parsed.audios.len(), 1);
        assert!(parsed.audios[0].is_default);
        assert_eq!(parsed.audios[0].language, "en");
        assert_eq!(parsed.subtitles.len(), 1);
        assert!(parsed.subtitles[0].url.ends_with("&fmt=vtt"));
        assert_eq!(parsed.chapters.len(), 3);
        assert_eq!(parsed.chapters[1].start_time, 90.0);
        assert_eq!(parsed.chapters[1].title, "Middle Part");

        let login_req = valid.replace(r#""status": "OK""#, r#""status": "LOGIN_REQUIRED""#);
        assert!(parse_innertube_player(&login_req, "WhWc3b3KhnY", "en").is_none());

        let ciphered = valid.replace(
            r#""url": "https://cdn.example/1080.mp4""#,
            r#""signatureCipher": "s=abc""#,
        );
        assert!(parse_innertube_player(&ciphered, "WhWc3b3KhnY", "en").is_none());

        let live = valid.replace(r#""isLive": false"#, r#""isLive": true"#);
        assert!(parse_innertube_player(&live, "WhWc3b3KhnY", "en").is_none());

        let only_360 = r#"{
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "WhWc3b3KhnY", "isLive": false},
            "streamingData": {
                "adaptiveFormats": [],
                "formats": [{"itag": 18, "url": "https://cdn.example/18.mp4", "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"", "height": 360}]
            }
        }"#;
        assert!(parse_innertube_player(only_360, "WhWc3b3KhnY", "").is_none());
    }
}
