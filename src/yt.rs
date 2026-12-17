//! CatTube's network and playback jobs (run on background threads). The
//! YouTube API and the screens are in `cattube_core`; this
//! file only runs `curl` / `mpv` / yt-dlp and turns the answers into data.

use cattube_core::community;
use cattube_core::library::{self, Channel, FeedCache, FeedVideo};
use cattube_core::mpv::{self, Arg};
use cattube_core::player::{self, PlayOptions};
use cattube_core::process::{Cmd, Runner, SystemRunner};
use cattube_core::stream::{self, ResolvedStream};
use cattube_core::youtube::{self as yt, Details, Page};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(25);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The time now in Unix seconds (signed, as feeds' dates are).
pub fn unix_now() -> i64 {
    i64::try_from(now()).unwrap_or(i64::MAX)
}

fn run(cmd: &Cmd) -> Result<String, String> {
    match SystemRunner.run(cmd) {
        Ok(o) if o.success() => Ok(o.stdout),
        Ok(o) => Err(friendly(&format!("{} {}", o.stderr, o.stdout))),
        Err(e) => Err(friendly(&e.to_string())),
    }
}

/// A request's failure in a sentence for the TV.
pub fn friendly(t: &str) -> String {
    let t = t.to_ascii_lowercase();
    if t.contains("could not resolve")
        || t.contains("failed to connect")
        || t.contains("network is unreachable")
    {
        "No internet connection".into()
    } else if t.contains("timed out") || t.contains("timeout") {
        "YouTube took too long to answer".into()
    } else if t.contains("401") || t.contains("403") {
        "YouTube said no".into()
    } else {
        "YouTube didn't answer properly".into()
    }
}

/// Connections to YouTube kept open between requests: a new `curl` for
/// each one paid a process start and a TLS handshake every time (about
/// 0.1 s on a desktop, more on a TV box).
static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(TIMEOUT)
        .max_idle_connections_per_host(4)
        .user_agent(yt::USER_AGENT)
        .build()
});

/// Persistent HTTP/TLS pool for thumbnails, avatars and plain GETs (e.g.
/// SponsorBlock, search suggestions) without YouTube InnerTube headers.
static PLAIN_AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .max_idle_connections_per_host(4)
        .build()
});

/// Dedicated fast-path pool with short connect/read timeouts for the InnerTube
/// fast-path client's `/visitor_id` and `/player` calls and the CDN `Range` probes.
static FASTPATH_AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(6))
        .max_idle_connections_per_host(4)
        .user_agent(yt::FASTPATH_USER_AGENT)
        .build()
});

/// Maximum accepted thumbnail / avatar download size (8 MiB).
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

fn read_response_text(reply: Result<ureq::Response, ureq::Error>) -> Result<String, String> {
    match reply {
        Ok(r) => r.into_string().map_err(|e| friendly(&e.to_string())),
        Err(ureq::Error::Status(code, _)) => Err(friendly(&format!("http {code}"))),
        Err(ureq::Error::Transport(t)) => Err(friendly(&match t.kind() {
            ureq::ErrorKind::Dns => "could not resolve".to_string(),
            ureq::ErrorKind::ConnectionFailed => "failed to connect".to_string(),
            _ => t.to_string(),
        })),
    }
}

/// One InnerTube request to YouTube: a POST of JSON when there is a `body`,
/// else a GET. The answer's text, or a sentence for the TV.
fn curl(url: &str, body: Option<&str>) -> Result<String, String> {
    let request = |method: &str| {
        AGENT
            .request(method, url)
            .set("X-YouTube-Client-Name", yt::CLIENT_NUMBER)
            .set("X-YouTube-Client-Version", yt::CLIENT_VERSION)
            .set("Origin", "https://www.youtube.com")
            .set("Referer", "https://www.youtube.com/tv")
    };
    let reply = match body {
        Some(b) => request("POST")
            .set("Content-Type", "application/json")
            .send_string(b),
        None => request("GET").call(),
    };
    read_response_text(reply)
}

/// Plain GET without YouTube InnerTube headers (SponsorBlock, suggestions).
fn get_plain(url: &str) -> Result<String, String> {
    read_response_text(PLAIN_AGENT.get(url).call())
}

// --------------------------------------------------------------- lists

pub fn page(ctx: &str, browse_id: &str) -> Result<Page, String> {
    if browse_id == yt::feeds::HOME {
        return explore(ctx);
    }
    let body = yt::browse_body(ctx, browse_id).ok_or("That can't be opened")?;
    let reply = curl(&yt::endpoint_url("browse"), Some(&body))?;
    yt::parse_page(&reply).ok_or_else(|| "YouTube didn't answer properly".into())
}

/// Home: YouTube's topic channels, fetched side by side.
fn explore(ctx: &str) -> Result<Page, String> {
    let handles: Vec<_> = yt::feeds::TOPICS
        .iter()
        .map(|(name, id)| {
            let (ctx, id) = (ctx.to_string(), id.to_string());
            (*name, std::thread::spawn(move || page(&ctx, &id)))
        })
        .collect();
    let mut topics = Vec::new();
    let mut error = None;
    for (name, h) in handles {
        match h.join() {
            Ok(Ok(p)) => topics.push((name, p)),
            Ok(Err(e)) => error = Some(e),
            Err(_) => {}
        }
    }
    let p = yt::explore(topics, 2);
    match (p.shelves.is_empty(), error) {
        (true, Some(e)) => Err(e),
        _ => Ok(p),
    }
}

pub fn more(ctx: &str, token_: &str) -> Result<Page, String> {
    let body = yt::continuation_body(ctx, token_).ok_or("bad continuation")?;
    let reply = curl(&yt::endpoint_url("browse"), Some(&body))?;
    yt::parse_page(&reply).ok_or_else(|| "YouTube didn't answer properly".into())
}

/// The next results of a search (its continuation).
pub fn search_more(ctx: &str, token_: &str) -> Result<Page, String> {
    let body = yt::continuation_body(ctx, token_).ok_or("bad continuation")?;
    let reply = curl(&yt::endpoint_url("search"), Some(&body))?;
    yt::parse_page(&reply).ok_or_else(|| "YouTube didn't answer properly".into())
}

pub fn search(ctx: &str, q: &str) -> Result<Page, String> {
    let reply = curl(&yt::endpoint_url("search"), Some(&yt::search_body(ctx, q)))?;
    yt::parse_page(&reply).ok_or_else(|| "YouTube didn't answer properly".into())
}

pub fn suggestions(q: &str, hl: &str) -> Vec<String> {
    get_plain(&yt::suggest_url_for(q, hl))
        .map(|b| yt::parse_suggestions(&b))
        .unwrap_or_default()
}

pub fn details(ctx: &str, id: &str) -> Result<Details, String> {
    let body = yt::next_body(ctx, id).ok_or("not a video")?;
    let reply = curl(&yt::endpoint_url("next"), Some(&body))?;
    yt::parse_details(&reply).ok_or_else(|| "YouTube didn't answer properly".into())
}

// --------------------------------------------------------- subscriptions

/// A channel's public feed: its name and newest videos. Asked for like
/// any public page, without an account or cookies.
fn channel_feed(channel_id: &str) -> Result<(String, Vec<FeedVideo>), String> {
    let url = library::feed_url(channel_id).ok_or("That can't be opened")?;
    let body = get_plain(&url)?;
    library::parse_feed(&body).ok_or_else(|| "YouTube didn't answer properly".into())
}

/// The channels' latest videos for the Subscriptions tab. A channel asked
/// for in the last [`library::FEED_TTL_SECS`] comes from the cache folder;
/// the others are asked for, `workers` at a time, and a channel that does
/// not answer keeps what it said last. The error is given only when no
/// channel answered.
pub fn subscription_feeds(
    cache_dir: &Path,
    channels: &[Channel],
    workers: usize,
    now: i64,
) -> (FeedCache, Option<String>) {
    let path = cache_dir.join(library::FEED_CACHE_FILE);
    let mut cache = std::fs::read_to_string(&path)
        .map(|t| FeedCache::parse(&t))
        .unwrap_or_default();
    let before = cache.channels.len();
    cache.keep_only(channels);
    let stale: Vec<&str> = channels
        .iter()
        .filter(|c| cache.stale(&c.id, now))
        .map(|c| c.id.as_str())
        .collect();
    if stale.is_empty() && cache.channels.len() == before {
        return (cache, None);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let answers = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers.clamp(1, stale.len().max(1)) {
            s.spawn(|| {
                while let Some(id) =
                    stale.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let r = channel_feed(id);
                    answers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((id.to_string(), r));
                }
            });
        }
    });
    let mut answered = 0;
    let mut error = None;
    for (id, r) in answers.into_inner().unwrap_or_else(|e| e.into_inner()) {
        match r {
            Ok((name, videos)) => {
                answered += 1;
                cache.channels.insert(
                    id,
                    library::CachedFeed {
                        fetched: now,
                        name,
                        videos,
                    },
                );
            }
            Err(e) => error = Some(e),
        }
    }
    // A disposable cache: written without forcing it to the flash.
    let _ = std::fs::create_dir_all(cache_dir);
    if let Err(e) = cattube_core::util::write_atomic_no_sync(&path, &cache.to_text()) {
        eprintln!("cattube: could not keep the subscriptions' videos ({e})");
    }
    (cache, error.filter(|_| answered == 0))
}

// ------------------------------------------------------------- pictures

/// `images/<hash>.<ext>` in the cache folder for a picture address.
fn image_path(cache: &Path, url: &str) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let ext = if url.contains(".webp") {
        "webp"
    } else if url.contains(".png") {
        "png"
    } else {
        "jpg"
    };
    cache.join("images").join(format!("{h:016x}.{ext}"))
}

/// Existing disk-cache path for `url`, if already downloaded.
pub fn cached_image_path(cache: &Path, url: &str) -> Option<String> {
    if !cattube_core::mpv::is_playable_url(url) {
        return None;
    }
    let path = image_path(cache, url);
    path.is_file().then(|| path.to_string_lossy().into_owned())
}

/// Remove a corrupt/undecodable cached image file.
pub fn remove_cached_image(cache: &Path, url: &str) {
    let _ = std::fs::remove_file(image_path(cache, url));
}

/// Download `url` into `target` atomically via persistent HTTP/TLS (`ureq`)
/// and return the raw bytes so callers can decode directly from memory.
fn download_image_bytes(url: &str, target: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let resp = PLAIN_AGENT.get(url).call().ok()?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_IMAGE_BYTES {
        return None;
    }
    if let Some(parent) = target.parent()
        && std::fs::create_dir_all(parent).is_ok()
    {
        let tmp = cattube_core::util::unique_tmp_path(target, "part");
        if std::fs::write(&tmp, &bytes).is_err() || std::fs::rename(&tmp, target).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Some(bytes)
}

/// Download a picture into the cache; returns its bytes in memory (decoding
/// directly avoids re-reading from flash right after writing).
pub fn fetch_image_bytes(cache: &Path, url: &str) -> Option<Vec<u8>> {
    if !cattube_core::mpv::is_playable_url(url) {
        return None;
    }
    let path = image_path(cache, url);
    if let Ok(bytes) = std::fs::read(&path) {
        return Some(bytes);
    }
    download_image_bytes(url, &path)
}

/// Download a batch of missing pictures in-process (bounded parallelism over
/// persistent keep-alive connections) and return their bytes in memory so
/// callers can decode immediately without re-reading from disk.
pub fn fetch_missing_image_bytes(
    cache: &Path,
    urls: &[String],
    low_power: bool,
) -> Vec<(String, Option<Vec<u8>>)> {
    if urls.len() <= 1 {
        return urls
            .iter()
            .map(|u| (u.clone(), fetch_image_bytes(cache, u)))
            .collect();
    }
    let parallel_max = if low_power { 4 } else { 8 };
    let mut out = Vec::with_capacity(urls.len());
    for chunk in urls.chunks(parallel_max) {
        let results: Vec<(String, Option<Vec<u8>>)> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|u| s.spawn(move || (u.clone(), fetch_image_bytes(cache, u))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        out.extend(results);
    }
    out
}

/// Evict oldest cached images when `cache/images` grows beyond `max_bytes` or
/// `max_files`, and clean up abandoned `.part` files left by crashed runs.
pub fn prune_image_cache(cache: &Path, max_bytes: u64, max_files: usize) {
    prune_image_cache_with_age(cache, max_bytes, max_files, Duration::from_secs(3600));
}

fn prune_image_cache_with_age(
    cache: &Path,
    max_bytes: u64,
    max_files: usize,
    part_max_age: Duration,
) {
    let dir = cache.join("images");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if path.extension().is_some_and(|e| e == "part") {
            let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
            if age >= part_max_age {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        files.push((modified, len, path));
    }
    if files.len() <= max_files && total_bytes <= max_bytes {
        return;
    }
    files.sort_unstable_by_key(|(m, _, _)| *m);
    let mut remaining = files.len();
    for (_, len, path) in files {
        if remaining <= max_files && total_bytes <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            remaining -= 1;
        }
    }
}

// ---------------------------------------------------------------- tools

static TOOLS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolsStatus {
    pub version: String,
    pub updated: bool,
}

/// Make sure yt-dlp (and a JavaScript runtime for it) are there, and keep
/// yt-dlp up to date. Returns a line for Settings and whether anything changed.
pub fn ensure_tools(data: &Path) -> Result<ToolsStatus, String> {
    ensure_tools_inner(data, false)
}

/// Update yt-dlp now (Settings).
pub fn update_tools(data: &Path) -> Result<ToolsStatus, String> {
    ensure_tools_inner(data, true)
}

fn ensure_tools_inner(data: &Path, force_update: bool) -> Result<ToolsStatus, String> {
    let _guard = TOOLS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = std::fs::create_dir_all(data);
    let ytdlp = player::yt_dlp_path(data);
    let checked = data.join("yt-dlp.checked");
    let find = |n: &str| cattube_core::process::find_executable(n);
    let before_ytdlp = yt_dlp_stamp(&ytdlp);
    let before_deno = std::fs::read_to_string(data.join(DENO_SHA256)).ok();
    let before_js = player::js_runtime(data, &find);
    if !ytdlp.is_file() {
        let tmp = cattube_core::util::unique_tmp_path(&ytdlp, "part");
        if let Err(e) = download_verified(
            player::YT_DLP_URL,
            player::YT_DLP_SUMS_URL,
            player::YT_DLP_ASSET,
            &tmp,
        ) {
            eprintln!("cattube: yt-dlp: {e}");
            let _ = std::fs::remove_file(&tmp);
            return Err("Could not download yt-dlp".to_string());
        }
        set_exec(&tmp);
        if let Err(e) = std::fs::rename(&tmp, &ytdlp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        touch(&checked);
    } else if force_update || stale(&checked) {
        match run(&player::update_cmd(&ytdlp)) {
            Ok(_) => touch(&checked),
            Err(e) if force_update => return Err(format!("Could not update yt-dlp ({e})")),
            Err(_) => {}
        }
    }
    unpack_yt_dlp(data);
    let own_deno = player::own_deno_path(data);
    let selected = player::js_runtime(data, &find);
    if selected.is_none() {
        // A Deno that cannot run on this device is not fetched again for a day.
        if force_update || stale(&data.join(DENO_FAILED)) {
            install_deno(data)?;
        }
    } else if selected.as_deref() == Some(format!("deno:{}", own_deno.display()).as_str()) {
        refresh_deno(data, force_update);
    }
    let after_ytdlp = yt_dlp_stamp(&ytdlp);
    let after_deno = std::fs::read_to_string(data.join(DENO_SHA256)).ok();
    let after_js = player::js_runtime(data, &find);
    let updated = before_ytdlp != after_ytdlp || before_deno != after_deno || before_js != after_js;
    Ok(ToolsStatus {
        version: ytdlp_version(data),
        updated,
    })
}

/// Handle for the resident `yt-dlp` process (`ytdl-server.py`), keeping its
/// stdin pipe open so dropping/stopping asks it to exit cleanly and unlink
/// its socket files before falling back to `kill`.
pub struct YtdlServer {
    child: Option<std::process::Child>,
    stdin: Option<std::process::ChildStdin>,
    socket: PathBuf,
}

impl YtdlServer {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // Closing stdin signals EOF to serve(), running its finally cleanup.
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut exited = false;
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        exited = true;
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                }
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if std::os::unix::net::UnixStream::connect(&self.socket).is_err() {
            let _ = std::fs::remove_file(&self.socket);
        }
    }
}

impl Drop for YtdlServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Start (or restart, after yt-dlp changed) the yt-dlp that stays loaded
/// between videos (see [`player::ytdl_server_argv`]). It ends by itself
/// when CatTube does. `CATTUBE_YTDL_RESIDENT=0` turns it off.
pub fn start_ytdl_server(data: &Path, old: Option<YtdlServer>) -> Option<YtdlServer> {
    if let Some(old) = old {
        old.stop();
    }
    let socket = player::ytdl_server_socket();
    if std::env::var("CATTUBE_YTDL_RESIDENT").is_ok_and(|v| v == "0") {
        if std::os::unix::net::UnixStream::connect(&socket).is_err() {
            let _ = std::fs::remove_file(&socket);
        }
        return None;
    }
    let find = |n: &str| cattube_core::process::find_executable(n);
    let js = player::js_runtime(data, &find);
    let argv =
        player::ytdl_server_argv(data, &cattube_core::env::data_dir(), &socket, js.as_deref())?;
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .map_err(|e| eprintln!("cattube: resident yt-dlp: {e}"))
        .ok()?;
    let stdin = child.stdin.take();
    Some(YtdlServer {
        child: Some(child),
        stdin,
        socket,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamEarlyError {
    Fallback,
    BrokenPipe,
}

fn build_ytdl_stream_request(args: &[String], cwd: &str) -> String {
    let args_json: Vec<String> = args.iter().map(|a| mpv::json_string(a)).collect();
    format!(
        "{{\"mode\":\"stream\",\"args\":[{}],\"cwd\":{}}}\n",
        args_json.join(","),
        mpv::json_string(cwd)
    )
}

fn run_ytdl_stream<R: std::io::Read>(
    stream: &mut R,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Result<i32, StreamEarlyError> {
    const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
    let mut received_any = false;
    let mut hdr = [0u8; 5];
    let mut buf = Vec::new();
    loop {
        if stream.read_exact(&mut hdr).is_err() {
            return Err(if received_any {
                StreamEarlyError::BrokenPipe
            } else {
                StreamEarlyError::Fallback
            });
        }
        received_any = true;
        let tag = hdr[0];
        let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if len > MAX_FRAME_LEN {
            return Err(StreamEarlyError::BrokenPipe);
        }
        buf.resize(len, 0);
        if len > 0 && stream.read_exact(&mut buf).is_err() {
            return Err(StreamEarlyError::BrokenPipe);
        }
        match tag {
            1 => {
                let _ = out.write_all(&buf);
                let _ = out.flush();
            }
            2 => {
                let _ = err.write_all(&buf);
                let _ = err.flush();
            }
            3 => {
                if len != 4 {
                    return Err(StreamEarlyError::BrokenPipe);
                }
                return Ok(i32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]));
            }
            _ => return Err(StreamEarlyError::BrokenPipe),
        }
    }
}

fn exec_python_ytdlp(ytdlp_dir: &str, args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new("python3")
        .arg(ytdlp_dir)
        .args(args)
        .exec();
    eprintln!("cattube: yt-dlp: {err}");
    std::process::exit(127);
}

/// Run yt-dlp via the resident server's framed `stream` protocol, falling back
/// directly to `python3 <ytdlp_dir>` if the server is unavailable or fails
/// before sending any frame.
pub fn ytdl_run(socket: &Path, ytdlp_dir: &str, args: &[String]) -> ! {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let Ok(mut stream) = UnixStream::connect(socket) else {
        exec_python_ytdlp(ytdlp_dir, args);
    };
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());
    let req = build_ytdl_stream_request(args, &cwd);
    if req.len() >= (1 << 20)
        || stream.write_all(req.as_bytes()).is_err()
        || stream.flush().is_err()
    {
        exec_python_ytdlp(ytdlp_dir, args);
    }
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    match run_ytdl_stream(&mut stream, &mut out, &mut err) {
        Ok(code) => std::process::exit(code),
        Err(StreamEarlyError::Fallback) => exec_python_ytdlp(ytdlp_dir, args),
        Err(StreamEarlyError::BrokenPipe) => std::process::exit(1),
    }
}

/// Which single-file yt-dlp an unpacked copy came from (kept in it).
const YT_DLP_SOURCE: &str = ".cattube-source";

/// The single file's size and change time: it changes when yt-dlp updates.
fn yt_dlp_stamp(zipapp: &Path) -> Option<String> {
    let meta = std::fs::metadata(zipapp).ok()?;
    let t = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!(
        "{} {}.{:09}",
        meta.len(),
        t.as_secs(),
        t.subsec_nanos()
    ))
}

/// Keep an unpacked copy of yt-dlp next to the single file, made again
/// when that changes (see [`player::yt_dlp_dir`]). It is unpacked and
/// tried away from its place and then swapped in; on any failure mpv
/// simply keeps running the single file.
fn unpack_yt_dlp(data: &Path) {
    let zipapp = player::yt_dlp_path(data);
    let Some(stamp) = yt_dlp_stamp(&zipapp) else {
        return;
    };
    let dir = player::yt_dlp_dir(data);
    let launcher = player::yt_dlp_launcher(data);
    let script = player::yt_dlp_launcher_script(data);
    let current = std::fs::read_to_string(dir.join(YT_DLP_SOURCE)).is_ok_and(|s| s == stamp);
    if !current {
        let new = cattube_core::util::unique_tmp_path(&dir, "dir");
        let ready = std::fs::create_dir(&new).is_ok()
            && run(&player::unzip_all_cmd(&zipapp, &new)).is_ok()
            && new.join("__main__.py").is_file()
            && run(&player::warm_yt_dlp_cmd(&new)).is_ok()
            && std::fs::write(new.join(YT_DLP_SOURCE), &stamp).is_ok();
        if !ready {
            eprintln!("cattube: could not unpack yt-dlp; using the single file");
            let _ = std::fs::remove_dir_all(&new);
            return;
        }
        let old = cattube_core::util::unique_tmp_path(&dir, "old");
        let moved_old = dir.exists() && std::fs::rename(&dir, &old).is_ok();
        if std::fs::rename(&new, &dir).is_err() {
            if moved_old {
                let _ = std::fs::rename(&old, &dir);
            }
            let _ = std::fs::remove_dir_all(&new);
            return;
        }
        if moved_old {
            let _ = std::fs::remove_dir_all(&old);
        }
    }
    if std::fs::read_to_string(&launcher).ok().as_deref() != Some(script.as_str()) {
        let tmp = cattube_core::util::unique_tmp_path(&launcher, "tmp");
        if std::fs::write(&tmp, &script).is_ok() {
            set_exec(&tmp);
            if std::fs::rename(&tmp, &launcher).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

const DENO_CHECKED: &str = "deno.checked";
const DENO_FAILED: &str = "deno.failed";
const DENO_SHA256: &str = "deno.sha256";

/// Download `url` to `out` and compare it with the release's published
/// checksum. Returns that checksum.
fn download_verified(url: &str, sums_url: &str, asset: &str, out: &Path) -> Result<String, String> {
    run(&player::download_cmd(url, out))?;
    let sums = run(&player::fetch_text_cmd(sums_url))?;
    let want = player::expected_sha256(&sums, asset)
        .ok_or_else(|| format!("no checksum published for {asset}"))?;
    let got = run(&player::sha256_cmd(out))?;
    if got.trim().eq_ignore_ascii_case(&want) {
        Ok(want)
    } else {
        Err(format!("checksum mismatch for {asset}"))
    }
}

/// Fetch, verify and try Deno away from its final place, then move it in
/// with one rename: an interruption never leaves a broken runtime.
fn install_deno(data: &Path) -> Result<(), String> {
    let zip = cattube_core::util::unique_tmp_path(&data.join("deno.zip"), "part");
    let dir = cattube_core::util::unique_tmp_path(&data.join("deno-new"), "dir");
    let result = (|| {
        let sum = download_verified(
            player::DENO_URL,
            player::DENO_SUM_URL,
            player::DENO_ASSET,
            &zip,
        )
        .map_err(|e| {
            eprintln!("cattube: Deno: {e}");
            "Could not download Deno (needed for full quality)".to_string()
        })?;
        std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
        run(&player::unzip_cmd(&zip, &dir)).map_err(|_| "Could not unpack Deno".to_string())?;
        let new = player::own_deno_path(&dir);
        set_exec(&new);
        let check = SystemRunner.run(
            &Cmd::new(new.display().to_string())
                .arg("--version")
                .timeout(Duration::from_secs(30)),
        );
        match check {
            Ok(o) if o.success() => {}
            Ok(o) if o.timed_out => return Err("Deno did not start in time".to_string()),
            _ => {
                touch(&data.join(DENO_FAILED));
                return Err("Deno does not run on this device".to_string());
            }
        }
        std::fs::rename(&new, player::own_deno_path(data)).map_err(|e| e.to_string())?;
        let _ = std::fs::write(data.join(DENO_SHA256), &sum);
        let _ = std::fs::remove_file(data.join(DENO_FAILED));
        touch(&data.join(DENO_CHECKED));
        Ok(())
    })();
    let _ = std::fs::remove_file(&zip);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Keep CatTube's own Deno current; the installed one stays on any failure.
fn refresh_deno(data: &Path, force: bool) {
    let checked = data.join(DENO_CHECKED);
    if !force && !stale_after(&checked, player::DENO_UPDATE_EVERY) {
        return;
    }
    let Ok(sums) = run(&player::fetch_text_cmd(player::DENO_SUM_URL)) else {
        return;
    };
    let Some(latest) = player::expected_sha256(&sums, player::DENO_ASSET) else {
        return;
    };
    let installed = std::fs::read_to_string(data.join(DENO_SHA256)).unwrap_or_default();
    if installed.trim() == latest {
        touch(&checked);
    } else if let Err(e) = install_deno(data) {
        eprintln!("cattube: Deno update: {e}");
    }
}

pub fn ytdlp_version(data: &Path) -> String {
    if let Some(v) = player::yt_dlp_version_from_unpacked(data) {
        return format!("yt-dlp {v}");
    }
    let runner = player::yt_dlp_runner(data);
    SystemRunner
        .run(&Cmd::new(runner.display().to_string()).arg("--version"))
        .ok()
        .filter(|o| o.success())
        .map(|o| format!("yt-dlp {}", o.stdout.trim()))
        .unwrap_or_else(|| "yt-dlp is not there yet".into())
}

fn set_exec(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
}

fn touch(p: &Path) {
    let tmp = cattube_core::util::unique_tmp_path(p, "tmp");
    if std::fs::write(&tmp, now().to_string()).is_err() || std::fs::rename(&tmp, p).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn stale(p: &Path) -> bool {
    stale_after(p, player::UPDATE_EVERY)
}

fn stale_after(p: &Path, every: Duration) -> bool {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_none_or(|t| now().saturating_sub(t) > every.as_secs())
}

// ---------------------------------------------------------------- player

/// Whether direct stream extraction (bypassing mpv's `ytdl_hook`) is enabled.
/// `CATTUBE_YTDL_DIRECT=0` disables it and falls back to `ytdl_hook`.
pub fn direct_extract_enabled() -> bool {
    !std::env::var("CATTUBE_YTDL_DIRECT").is_ok_and(|v| v == "0")
}

fn resolve_via_socket(
    socket: &Path,
    video_id: &str,
    sub_langs: &str,
    is_live: bool,
) -> Result<ResolvedStream, String> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(25)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    let req = format!(
        "{{\"mode\":\"resolve\",\"video_id\":{},\"sub_langs\":{},\"is_live\":{}}}\n",
        mpv::json_string(video_id),
        mpv::json_string(sub_langs),
        is_live
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut br = BufReader::new(s.take(256 * 1024));
    let mut line = String::new();
    br.read_line(&mut line).map_err(|e| e.to_string())?;
    if let Some(parsed) = stream::parse_resolved_stream(&line) {
        return Ok(parsed);
    }
    let err = mpv::parse_json(line.trim())
        .and_then(|v| {
            v.get("error")
                .and_then(mpv::Json::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Could not resolve video streams".to_string());
    Err(err)
}

/// Ask the resident `ytdl-server.py` (`mode == "resolve"`) for compact
/// stream URLs, subtitles, and chapters without invoking `ytdl_hook`.
pub fn resolve_via_server(
    video_id: &str,
    sub_langs: &str,
    is_live: bool,
) -> Result<ResolvedStream, String> {
    resolve_via_socket(&player::ytdl_server_socket(), video_id, sub_langs, is_live)
}

/// Whether the direct InnerTube fast-path (the `VISIONOS` client) is enabled.
/// `CATTUBE_FASTPATH=0` disables it.
pub fn fastpath_enabled() -> bool {
    !std::env::var("CATTUBE_FASTPATH").is_ok_and(|v| v == "0")
}

const FASTPATH_FAILURE_THRESHOLD: u32 = 3;
const FASTPATH_COOLDOWN: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct FastPathCircuit {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl FastPathCircuit {
    fn allow_at(&mut self, now: Instant) -> bool {
        match self.open_until {
            Some(until) if now < until => false,
            Some(_) => {
                self.open_until = None;
                true
            }
            None => true,
        }
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.open_until = None;
    }

    fn record_failure_at(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= FASTPATH_FAILURE_THRESHOLD {
            self.open_until = Some(now + FASTPATH_COOLDOWN);
        }
    }
}

static FASTPATH_CIRCUIT: std::sync::LazyLock<Mutex<FastPathCircuit>> =
    std::sync::LazyLock::new(|| Mutex::new(FastPathCircuit::default()));

fn fastpath_circuit_allows() -> bool {
    FASTPATH_CIRCUIT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allow_at(Instant::now())
}

fn record_fastpath_success() {
    FASTPATH_CIRCUIT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_success();
}

fn record_fastpath_failure() {
    FASTPATH_CIRCUIT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_failure_at(Instant::now());
}

/// The fast-path client's `visitorData`: without one YouTube answers
/// `LOGIN_REQUIRED` ("confirm you're not a bot"). Asked once, kept for the
/// session, asked again after a refusal.
static FASTPATH_VISITOR: Mutex<Option<String>> = Mutex::new(None);

fn fastpath_post(endpoint: &str, body: &str, visitor: &str) -> Result<String, String> {
    let mut req = FASTPATH_AGENT
        .post(&yt::endpoint_url(endpoint))
        .set("Content-Type", "application/json")
        .set("X-YouTube-Client-Name", yt::FASTPATH_CLIENT_NUMBER)
        .set("X-YouTube-Client-Version", yt::FASTPATH_CLIENT_VERSION);
    if !visitor.is_empty() {
        req = req.set("X-Goog-Visitor-Id", visitor);
    }
    read_response_text(req.send_string(body))
}

fn fastpath_visitor(hl: &str, gl: &str) -> Result<String, String> {
    if let Some(v) = FASTPATH_VISITOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(v);
    }
    let text = fastpath_post("visitor_id", &yt::visitor_body(hl, gl), "")?;
    let v = yt::parse_visitor_data(&text)
        .ok_or_else(|| "InnerTube fast-path got no visitorData".to_string())?;
    *FASTPATH_VISITOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
    Ok(v)
}

/// Ask for the fast path's `visitorData` while the app opens, so the first
/// video does not wait for it.
pub fn warm_fastpath(hl: String, gl: String) {
    if !fastpath_enabled() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("cattube-visitor".into())
        .spawn(move || {
            let _ = fastpath_visitor(&hl, &gl);
        });
}

/// Where a stream is probed: its middle (`clen`, the length, is in the URL).
/// Streams that want a PO token serve their first megabytes and refuse the
/// rest with 403, so a probe at the start passes and playback breaks later.
fn probe_offset(url: &str) -> u64 {
    url.split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("clen="))
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(0, |len| len / 2)
}

fn probe_stream_url_with(agent: &ureq::Agent, url: &str, user_agent: &str) -> bool {
    let at = probe_offset(url);
    let mut req = agent.get(url).set("Range", &format!("bytes={at}-{at}"));
    if !user_agent.is_empty() {
        req = req.set("User-Agent", user_agent);
    }
    matches!(req.call(), Ok(r) if matches!(r.status(), 200 | 206))
}

fn probe_stream_url(url: &str, user_agent: &str) -> bool {
    probe_stream_url_with(&FASTPATH_AGENT, url, user_agent)
}

#[derive(Clone)]
struct ResolveParams {
    video_id: String,
    hl: String,
    gl: String,
    sub_langs: String,
    is_live: bool,
    max_height: u32,
    codec: player::Codec,
    hdr: bool,
    low_power: bool,
}

impl ResolveParams {
    fn from_play_options(o: &PlayOptions, hl: &str, gl: &str) -> Self {
        Self {
            video_id: o.video_id.clone(),
            hl: hl.to_string(),
            gl: gl.to_string(),
            sub_langs: o.sub_langs.clone(),
            is_live: o.is_live,
            max_height: o.max_height,
            codec: o.codec,
            hdr: o.hdr,
            low_power: o.low_power,
        }
    }

    fn from_session(s: &Session, tile: &yt::Tile, height: u32) -> Self {
        Self {
            video_id: tile.id.clone(),
            hl: s.hl.clone(),
            gl: s.gl.clone(),
            sub_langs: s.sub_langs.clone(),
            is_live: tile.kind == yt::Kind::Live,
            max_height: height,
            codec: s.codec,
            hdr: s.hdr,
            low_power: s.low_power,
        }
    }
}

fn resolve_via_innertube(p: &ResolveParams) -> Result<ResolvedStream, String> {
    if !fastpath_enabled() {
        return Err("InnerTube fast-path disabled".into());
    }
    if !fastpath_circuit_allows() {
        return Err("InnerTube fast-path circuit open".into());
    }
    let visitor = match fastpath_visitor(&p.hl, &p.gl) {
        Ok(v) => v,
        Err(e) => {
            record_fastpath_failure();
            return Err(e);
        }
    };
    let body = yt::player_body_fastpath(&p.video_id, &p.hl, &p.gl, &visitor)
        .ok_or_else(|| "Invalid video ID".to_string())?;
    let text = match fastpath_post("player", &body, &visitor) {
        Ok(t) => t,
        Err(e) => {
            record_fastpath_failure();
            return Err(e);
        }
    };
    let Some(resolved) = stream::parse_innertube_player(&text, &p.video_id, &p.sub_langs) else {
        if text.contains("\"LOGIN_REQUIRED\"") {
            // the visitorData was refused: the next video asks for a new one
            *FASTPATH_VISITOR.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        record_fastpath_failure();
        return Err("InnerTube fast-path response incomplete".into());
    };
    let Some(sel) = stream::select_stream(&resolved, p.max_height, p.codec, p.hdr, p.low_power)
    else {
        record_fastpath_failure();
        return Err("InnerTube fast-path had no selectable stream".into());
    };
    // Video and audio both: either can be the one YouTube refuses.
    let (video_ok, audio_ok) = std::thread::scope(|sc| {
        let audio = sc.spawn(|| {
            sel.audio_url
                .as_deref()
                .is_none_or(|a| probe_stream_url(a, &resolved.user_agent))
        });
        (
            probe_stream_url(&sel.video_url, &resolved.user_agent),
            audio.join().unwrap_or(false),
        )
    });
    if !(video_ok && audio_ok) {
        record_fastpath_failure();
        return Err("InnerTube stream URL probe failed".into());
    }
    record_fastpath_success();
    Ok(resolved)
}

fn resolve_stream(p: &ResolveParams) -> Result<ResolvedStream, String> {
    if !p.is_live
        && let Ok(resolved) = resolve_via_innertube(p)
    {
        return Ok(resolved);
    }
    resolve_via_server(&p.video_id, &p.sub_langs, p.is_live)
}

/// Lives go to ytdl_hook from the start: YouTube serves them as separate
/// video and audio HLS playlists, which the direct path cannot pair (it
/// played them silent, at any height).
fn can_direct_resolve(is_live: bool) -> bool {
    !is_live
        && direct_extract_enabled()
        && (resident_socket_up() || (fastpath_enabled() && fastpath_circuit_allows()))
}

/// Capture the actual player before replacing or closing it, not its last poll.
pub fn checkpoint_player(data: &Path) {
    let Ok(mut conn) = mpv::IpcConn::connect(&player::player_socket()) else {
        return;
    };
    let budget = Duration::from_millis(80);
    let ud_id = conn
        .command_with_timeout(
            &[
                Arg::Str("get_property"),
                Arg::Str("user-data/cattube/video-id"),
            ],
            budget,
        )
        .ok()
        .and_then(|j| j.as_str().map(str::to_string))
        .filter(|s| yt::is_video_id(s));
    let path_str = conn
        .command_with_timeout(&[Arg::Str("get_property"), Arg::Str("path")], budget)
        .ok()
        .and_then(|j| j.as_str().map(str::to_string));
    let id = ud_id.or_else(|| {
        let path = path_str.as_deref()?;
        let found = path
            .split(['?', '&'])
            .find_map(|part| part.strip_prefix("v="))
            .or_else(|| path.split('?').next()?.rsplit('/').next())?;
        yt::is_video_id(found).then(|| found.to_string())
    });
    let Some(id) = id else { return };
    // Live streams keep no resume position: never write a checkpoint for them.
    let ud_live = conn
        .command_with_timeout(
            &[
                Arg::Str("get_property"),
                Arg::Str("user-data/cattube/is-live"),
            ],
            budget,
        )
        .ok()
        .is_some_and(|j| j.as_str() == Some("yes"));
    let ytdl_live = conn
        .command_with_timeout(
            &[
                Arg::Str("get_property"),
                Arg::Str("metadata/by-key/ytdl_is_live"),
            ],
            budget,
        )
        .ok()
        .is_some_and(|j| j.as_str() == Some("true"));
    if ud_live || ytdl_live {
        return;
    }
    let get = |conn: &mut mpv::IpcConn, name: &str| {
        conn.command_with_timeout(&[Arg::Str("get_property"), Arg::Str(name)], budget)
            .ok()
            .and_then(|j| j.as_f64())
    };
    if let Some(position) = get(&mut conn, "time-pos") {
        let duration = get(&mut conn, "duration");
        let same_ud = conn
            .command_with_timeout(
                &[
                    Arg::Str("get_property"),
                    Arg::Str("user-data/cattube/video-id"),
                ],
                budget,
            )
            .ok()
            .is_some_and(|j| j.as_str() == Some(id.as_str()));
        let same_path = path_str.as_deref().is_some_and(|path| {
            conn.command_with_timeout(&[Arg::Str("get_property"), Arg::Str("path")], budget)
                .ok()
                .is_some_and(|j| j.as_str() == Some(path))
        });
        if !same_ud && !same_path {
            return;
        }
        let finished =
            player::checkpoint(data, &id).is_some_and(|p| p.finished && position >= p.position);
        let _ = player::store_checkpoint(
            data,
            &id,
            player::Checkpoint {
                position,
                duration,
                finished,
            },
        );
    }
}

const MAX_PLAYER_LOG_BYTES: usize = 8 * 1024;
const MAX_PLAYER_LOG_LINES: usize = 40;

type ResolveRx = std::sync::mpsc::Receiver<Result<ResolvedStream, String>>;
type SharedResolveRx = std::sync::Arc<Mutex<Option<ResolveRx>>>;

struct PlayerState {
    child: Option<std::process::Child>,
    exit: Option<std::process::ExitStatus>,
    stopped_by_app: bool,
    log: std::collections::VecDeque<String>,
    log_bytes: usize,
    log_done: bool,
}

/// Shared handle to a running `mpv` child so both the UI and the
/// watcher can check exit status, read failure output, and reap it without
/// hanging.
#[derive(Clone)]
pub struct PlayerHandle {
    state: std::sync::Arc<(Mutex<PlayerState>, std::sync::Condvar)>,
    direct_idle: bool,
    initial_resolve: SharedResolveRx,
}

impl PlayerHandle {
    pub fn new(child: std::process::Child) -> Self {
        Self {
            state: std::sync::Arc::new((
                Mutex::new(PlayerState {
                    child: Some(child),
                    exit: None,
                    stopped_by_app: false,
                    log: std::collections::VecDeque::new(),
                    log_bytes: 0,
                    log_done: true,
                }),
                std::sync::Condvar::new(),
            )),
            direct_idle: false,
            initial_resolve: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    fn with_log_pipe(
        child: std::process::Child,
        reader: std::io::PipeReader,
        direct_idle: bool,
        initial_resolve: Option<ResolveRx>,
    ) -> Self {
        let handle = Self {
            state: std::sync::Arc::new((
                Mutex::new(PlayerState {
                    child: Some(child),
                    exit: None,
                    stopped_by_app: false,
                    log: std::collections::VecDeque::new(),
                    log_bytes: 0,
                    log_done: false,
                }),
                std::sync::Condvar::new(),
            )),
            direct_idle,
            initial_resolve: std::sync::Arc::new(Mutex::new(initial_resolve)),
        };
        let state = handle.state.clone();
        let _ = std::thread::Builder::new()
            .name("cattube-mpv-log".into())
            .spawn(move || {
                use std::io::{BufRead, BufReader, Read};
                let mut br = BufReader::new(reader);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    // Bound any single line so pathological output cannot grow memory.
                    let n = match br.by_ref().take(2048).read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let line = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let (lock, _) = &*state;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    guard.log_bytes += line.len();
                    guard.log.push_back(line);
                    while guard.log.len() > MAX_PLAYER_LOG_LINES
                        || guard.log_bytes > MAX_PLAYER_LOG_BYTES
                    {
                        if let Some(old) = guard.log.pop_front() {
                            guard.log_bytes = guard.log_bytes.saturating_sub(old.len());
                        } else {
                            break;
                        }
                    }
                }
                let (lock, cv) = &*state;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                guard.log_done = true;
                cv.notify_all();
            });
        handle
    }

    /// True once the process has exited (reaping it immediately if so).
    pub fn exited(&self) -> bool {
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = guard.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                guard.exit = Some(status);
                guard.child = None;
                true
            }
            Ok(None) => false,
            Err(_) => {
                guard.child = None;
                true
            }
        }
    }

    /// Terminate the player if it is still running and reap it.
    pub fn stop_and_reap(&self) {
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.stopped_by_app = true;
        let Some(mut child) = guard.child.take() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                guard.exit = Some(status);
            }
            _ => {
                let _ = child.kill();
                if let Ok(status) = child.wait() {
                    guard.exit = Some(status);
                }
            }
        }
    }

    /// Wait briefly for an already-closing player, then kill and reap so the
    /// caller can never deadlock on a wedged `mpv`.
    pub fn reap_or_kill(&self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while !self.exited() {
            if Instant::now() >= deadline {
                self.stop_and_reap();
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Return the process exit status, whether CatTube stopped it intentionally,
    /// and the tail of mpv's error output (waiting briefly for EOF on the pipe).
    fn failure_info(&self, wait_log: Duration) -> (Option<std::process::ExitStatus>, bool, String) {
        let _ = self.exited();
        let (lock, cv) = &*self.state;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cv
            .wait_timeout_while(guard, wait_log, |s| !s.log_done)
            .unwrap_or_else(|e| e.into_inner());
        let mut out = String::with_capacity(guard.log_bytes);
        for line in &guard.log {
            out.push_str(line);
        }
        (guard.exit, guard.stopped_by_app, out)
    }

    fn take_initial_resolve(&self) -> Option<ResolveRx> {
        self.initial_resolve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

/// How long a player from another CatTube process gets to close.
const PLAYER_CLOSE_GRACE: Duration = Duration::from_millis(1500);

fn resident_socket_up() -> bool {
    !std::env::var("CATTUBE_YTDL_RESIDENT").is_ok_and(|v| v == "0")
        && std::os::unix::net::UnixStream::connect(player::ytdl_server_socket()).is_ok()
}

/// Start mpv for a video (its own process group, stdin closed).
pub fn start_player(
    o: &PlayOptions,
    data: &Path,
    hl: &str,
    gl: &str,
) -> Result<PlayerHandle, String> {
    std::fs::create_dir_all(data.join("positions"))
        .map_err(|e| format!("Could not save playback positions ({e})"))?;
    let direct_idle = can_direct_resolve(o.is_live);
    let initial_resolve = if direct_idle {
        let params = ResolveParams::from_play_options(o, hl, gl);
        Some(spawn_resolve_task(params))
    } else {
        None
    };
    let find = |n: &str| cattube_core::process::find_executable(n);
    let js = player::js_runtime(data, &find);
    let argv = if direct_idle {
        player::mpv_argv_idle(
            o,
            data,
            &cattube_core::env::data_dir(),
            &player::player_socket(),
            js.as_deref(),
        )
    } else {
        player::mpv_argv(
            o,
            data,
            &cattube_core::env::data_dir(),
            &player::player_socket(),
            js.as_deref(),
        )
    };
    // One screen, one player: another CatTube (`--play`, a second window)
    // shares this socket, so whichever starts a video closes the other's
    // first (keeping its place).
    checkpoint_player(data);
    if !mpv::quit_and_wait(&player::player_socket(), PLAYER_CLOSE_GRACE) {
        eprintln!("cattube: the previous player did not close in time");
    }
    let _ = std::fs::remove_file(player::player_socket());
    let pipe = std::io::pipe().ok().and_then(|(reader, writer)| {
        writer
            .try_clone()
            .ok()
            .map(|writer2| (reader, writer, writer2))
    });
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(std::process::Stdio::null());
    // mpv's yt-dlp launcher asks the resident yt-dlp when its socket is up.
    if let Ok(exe) = std::env::current_exe() {
        cmd.env(player::YTDL_BIN_ENV, exe);
    }
    cmd.env(
        player::YTDL_SERVER_ENV,
        player::ytdl_server_script(&cattube_core::env::data_dir()),
    )
    .env(player::YTDL_SOCKET_ENV, player::ytdl_server_socket());
    let reader = if let Some((reader, out_w, err_w)) = pipe {
        cmd.stdout(std::process::Stdio::from(out_w))
            .stderr(std::process::Stdio::from(err_w));
        Some(reader)
    } else {
        None
    };
    // In CatTube's own process group: a TV shell that closes CatTube
    // (signalling the group) closes the player with it.
    let child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "mpv is not installed".to_string(),
        _ => format!("Could not start the player ({e})"),
    })?;
    Ok(match reader {
        Some(r) => PlayerHandle::with_log_pipe(child, r, direct_idle, initial_resolve),
        None => {
            let mut h = PlayerHandle::new(child);
            h.direct_idle = direct_idle;
            h.initial_resolve = std::sync::Arc::new(Mutex::new(initial_resolve));
            h
        }
    })
}

/// CatTube's own window (its Wayland app id) and the player's.
pub const APP_WINDOW: &str = "io.github.coderastic.CatTube";
pub const PLAYER_WINDOW: &str = "cattube-player";

/// Bring a window to the front through CatosTV (`catostv-ctl raise`).
pub fn raise_window(window: &str) -> bool {
    std::process::Command::new("catostv-ctl")
        .args(["raise", window])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// What the player loop needs from the app.
pub struct Session {
    pub low_power: bool,
    pub ctx: String,
    pub cache: PathBuf,
    pub autoplay: crate::prefs::Autoplay,
    pub sponsorblock: Option<Vec<String>>,
    pub max_height: u32,
    pub codec: cattube_core::player::Codec,
    pub hdr: bool,
    pub sub_langs: String,
    pub subs_on: bool,
    pub hl: String,
    pub gl: String,
    pub start: f64,
    /// Videos after this one (a playlist or a row), in order.
    pub queue: Vec<yt::Tile>,
    /// Back in the player hid the video (`hide_on_back`): told the title
    /// of what plays on behind CatTube's list.
    pub on_hide: Option<Box<dyn Fn(yt::Tile) + Send>>,
    pub on_video: Option<Box<dyn Fn(yt::Tile) + Send>>,
}

/// How a playback ended, for the app.
#[derive(Debug, Default)]
pub struct Ended {
    /// (video, position, duration) for every video that played.
    pub positions: Vec<(String, f64, Option<f64>)>,
    /// Friendly message when playback failed to start (absent on normal exit).
    pub error: Option<String>,
}

fn osd(conn: &mut mpv::IpcConn, text: &str) {
    let _ = conn.command(&[Arg::Str("show-text"), Arg::Str(text), Arg::Num(2500.0)]);
}

fn card(conn: &mut mpv::IpcConn, args: &[&str]) {
    let mut v = vec![
        Arg::Str("script-message-to"),
        Arg::Str("cattube_osd"),
        Arg::Str("cattube-card"),
    ];
    v.extend(args.iter().map(|a| Arg::Str(a)));
    let _ = conn.command(&v);
}

fn thumbnail_size(osd_width: f64, width: f64) -> (u32, u32) {
    let scale = (osd_width / 1920.0).clamp(0.5, 4.0);
    ((width * scale) as u32, (width * 9.0 / 16.0 * scale) as u32)
}

/// Decode and scale raw image bytes directly into BGRA pixels in memory.
fn bgra_from_bytes(bytes: &[u8], w: u32, h: u32) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?;
    let mut px = img
        .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
        .to_rgba8()
        .into_raw();
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some((px, w, h))
}

/// Decode and scale a thumbnail directly into BGRA bytes in memory.
/// Uses `mqdefault` (320×180, no black bars) whenever it already covers the
/// target slot or in `low_power` mode.
fn bgra_thumbnail_pixels(
    cache: &Path,
    id: &str,
    osd_width: f64,
    width: f64,
    low_power: bool,
) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h) = thumbnail_size(osd_width, width);
    let url = if low_power || w <= 320 {
        yt::video_thumb_mq(id)
    } else {
        yt::video_thumb_hq(id)
    };
    let bytes = fetch_image_bytes(cache, &url)?;
    bgra_from_bytes(&bytes, w, h)
}

/// Raw thumbnail pixels written once for a player overlay.
fn bgra_thumbnail(
    cache: &Path,
    id: &str,
    osd_width: f64,
    width: f64,
    low_power: bool,
    name: &str,
) -> Option<(String, u32, u32)> {
    let (px, w, h) = bgra_thumbnail_pixels(cache, id, osd_width, width, low_power)?;
    let path = player::player_socket().with_file_name(name);
    std::fs::write(&path, px).ok()?;
    Some((path.to_string_lossy().into_owned(), w, h))
}

/// The related browser shows up to six rows (three on low-power devices),
/// loading pictures in row batches without per-thumbnail temp files.
const RELATED: usize = 24;
const RELATED_LOW_POWER: usize = 12;
const RELATED_THUMB_W: f64 = 390.0;
const RELATED_STEP_X: usize = 430;
const RELATED_STEP_Y: usize = 320;
const RELATED_ATLAS_W: usize = 1680;
const RELATED_FLUSH_BATCH: usize = 4;
const RELATED_FLUSH_INTERVAL: Duration = Duration::from_millis(400);

fn related_atlas_geometry(low_power: bool) -> (usize, usize, usize, f64, f64) {
    let div = if low_power { 2usize } else { 1usize };
    (
        RELATED_ATLAS_W / div,
        RELATED_STEP_X / div,
        RELATED_STEP_Y / div,
        RELATED_THUMB_W / div as f64,
        1.0 / div as f64,
    )
}

fn related_json(tiles: &[yt::Tile], atlas: Option<(&str, usize, usize, usize, f64)>) -> String {
    let list: Vec<_> = tiles
        .iter()
        .map(|t| {
            format!(
                "{{\"id\":{},\"t\":{},\"c\":{}}}",
                mpv::json_string(&t.id),
                mpv::json_string(&t.title),
                mpv::json_string(&t.byline),
            )
        })
        .collect();
    let atlas = atlas.map_or_else(
        || "null".to_string(),
        |(p, w, h, v, s)| {
            format!(
                "{{\"p\":{},\"w\":{w},\"h\":{h},\"v\":{v},\"s\":{s}}}",
                mpv::json_string(p)
            )
        },
    );
    format!("{{\"list\":[{}],\"atlas\":{atlas}}}", list.join(","))
}

#[derive(Default)]
struct RelatedRequests {
    generation: std::sync::atomic::AtomicU64,
    paths: std::sync::Mutex<Vec<String>>,
}

impl RelatedRequests {
    fn begin(&self) -> u64 {
        let next = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        for path in self
            .paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            let _ = std::fs::remove_file(path);
        }
        next
    }

    fn current(&self, expected: u64) -> bool {
        self.generation.load(std::sync::atomic::Ordering::Relaxed) == expected
    }

    fn keep(&self, path: &str, expected: u64) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        if self.current(expected) {
            paths.push(path.to_string());
            true
        } else {
            let _ = std::fs::remove_file(path);
            false
        }
    }
}

fn send_related(
    session: &Session,
    id: &str,
    request: &str,
    requests: &RelatedRequests,
    expected: u64,
) {
    let current = || requests.current(expected);
    let send = |json: &str| {
        if current() {
            let _ = mpv::ipc_request(
                &player::player_socket(),
                &[
                    Arg::Str("script-message"),
                    Arg::Str("cattube-related-data"),
                    Arg::Str(id),
                    Arg::Str(json),
                    Arg::Str(request),
                ],
            );
        }
    };
    let details = match details(&session.ctx, id) {
        Ok(d) => d,
        Err(e) => {
            send(&format!(
                "{{\"error\":{}}}",
                mpv::json_string(&crate::i18n::tr_msg(&e))
            ));
            return;
        }
    };
    let limit = if session.low_power {
        RELATED_LOW_POWER
    } else {
        RELATED
    };
    let tiles: Vec<_> = details
        .related
        .into_iter()
        .filter(|t| t.playable())
        .take(limit)
        .collect();
    if tiles.is_empty() {
        send(&format!(
            "{{\"error\":{}}}",
            mpv::json_string(crate::i18n::tr("No related videos"))
        ));
        return;
    }
    send(&related_json(&tiles, None));
    // One transparent image plane keeps every thumbnail in the same frame.
    // On low-power devices (1 GiB RAM TV boxes), build the atlas at half scale
    // (840x480 = 1.54 MiB instead of 6.15 MiB) and source from mqdefault.
    let (atlas_w, step_x, step_y, thumb_w, atlas_scale) = related_atlas_geometry(session.low_power);
    let (tw, th) = thumbnail_size(1920.0, thumb_w);
    let height = tiles.len().div_ceil(4) * step_y;
    let mut pixels = vec![0u8; atlas_w * height * 4];
    let safe_id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let path =
        player::player_socket().with_file_name(format!("cattube-related-{safe_id}-{request}.bgra"));
    let tmp = path.with_extension("part");
    let name = path.to_string_lossy().into_owned();
    let mut tracked = false;
    let mut revision = 0;
    let mut pending = 0usize;
    let mut sent_at = Instant::now();
    for (chunk_idx, chunk) in tiles.chunks(RELATED_FLUSH_BATCH).enumerate() {
        if !current() {
            return;
        }
        let urls: Vec<String> = chunk
            .iter()
            .map(|t| {
                if session.low_power {
                    yt::video_thumb_mq(&t.id)
                } else {
                    yt::video_thumb_hq(&t.id)
                }
            })
            .collect();
        let fetched = fetch_missing_image_bytes(&session.cache, &urls, session.low_power);
        for (offset, (_, raw)) in fetched.into_iter().enumerate() {
            if !current() {
                return;
            }
            let i = chunk_idx * RELATED_FLUSH_BATCH + offset;
            if let Some(raw) = raw
                && let Some((bytes, w, h)) = bgra_from_bytes(&raw, tw, th)
                && bytes.len() == w as usize * h as usize * 4
            {
                for row in 0..h as usize {
                    let dest = ((i / 4 * step_y + row) * atlas_w + i % 4 * step_x) * 4;
                    let source = row * w as usize * 4;
                    pixels[dest..dest + w as usize * 4]
                        .copy_from_slice(&bytes[source..source + w as usize * 4]);
                }
                pending += 1;
            }
            let flush = pending > 0
                && (pending >= RELATED_FLUSH_BATCH
                    || sent_at.elapsed() >= RELATED_FLUSH_INTERVAL
                    || i + 1 == tiles.len());
            if flush {
                if !current() {
                    return;
                }
                if std::fs::write(&tmp, &pixels).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                    if !current() {
                        let _ = std::fs::remove_file(&path);
                        return;
                    }
                    if !tracked {
                        if !requests.keep(&name, expected) {
                            return;
                        }
                        tracked = true;
                    }
                    revision += 1;
                    send(&related_json(
                        &tiles,
                        Some((&name, atlas_w, height, revision, atlas_scale)),
                    ));
                    sent_at = Instant::now();
                    pending = 0;
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
    }
}

fn episode_controls(conn: &mut mpv::IpcConn, previous: bool, next: bool) {
    let _ = conn.command(&[
        Arg::Str("script-message-to"),
        Arg::Str("cattube_osd"),
        Arg::Str("cattube-episodes"),
        Arg::Str(if previous { "yes" } else { "no" }),
        Arg::Str(if next { "yes" } else { "no" }),
    ]);
}

struct CardThumbnail((String, u32, u32));
impl Drop for CardThumbnail {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0.0);
    }
}

/// Design-canvas width of the Up Next card thumbnail (`TW` in `cattube-osd.lua`).
const CARD_THUMB_W: f64 = 256.0;

fn fetch_card_thumbnail(
    cache: PathBuf,
    id: String,
    width: f64,
    low_power: bool,
) -> std::sync::mpsc::Receiver<Option<CardThumbnail>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pic = if yt::is_video_id(&id) {
            bgra_thumbnail(
                &cache,
                &id,
                width,
                CARD_THUMB_W,
                low_power,
                &format!("cattube-next-{}-{serial}.bgra", std::process::id()),
            )
            .map(CardThumbnail)
        } else {
            None
        };
        let _ = tx.send(pic);
    });
    rx
}

/// Replace the active file with per-file options; falls back to the 3-argument
/// `loadfile` signature used by mpv < 0.38 if mpv rejects the 4-argument form.
fn loadfile_replace(conn: &mut mpv::IpcConn, url: &str, opts: &str) {
    let r = conn.command(&[
        Arg::Str("loadfile"),
        Arg::Str(url),
        Arg::Str("replace"),
        Arg::Num(-1.0),
        Arg::Str(opts),
    ]);
    if r.is_err() && !conn.closed() {
        let _ = conn.command(&[
            Arg::Str("loadfile"),
            Arg::Str(url),
            Arg::Str("replace"),
            Arg::Str(opts),
        ]);
    }
}

fn safe_media_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectError {
    Exited,
    TimedOut,
}

/// Wait for mpv to answer (either actively playing or idle when booted for
/// parallel direct-stream loading). Up to a minute.
fn connect_to_player(
    player: &PlayerHandle,
    socket: &Path,
    wait_playback: bool,
) -> Result<mpv::IpcConn, ConnectError> {
    let started = Instant::now();
    loop {
        if player.exited() {
            return Err(ConnectError::Exited);
        }
        if let Ok(mut c) = mpv::IpcConn::connect(socket) {
            let ready = if wait_playback {
                c.get_f64("time-pos").is_some()
            } else {
                c.command(&[Arg::Str("get_property"), Arg::Str("idle-active")])
                    .is_ok()
            };
            if ready {
                return Ok(c);
            }
        }
        if started.elapsed() > Duration::from_secs(60) {
            player.stop_and_reap();
            return Err(ConnectError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(if wait_playback { 250 } else { 50 }));
    }
}

/// Turn an early mpv exit (before playback started) into a friendly toast
/// key, or `None` when the user closed mpv cleanly or CatTube replaced it.
fn classify_player_error(
    status: Option<std::process::ExitStatus>,
    stopped_by_app: bool,
    output: &str,
    timed_out: bool,
) -> Option<&'static str> {
    if timed_out {
        return Some("The video took too long to start");
    }
    if stopped_by_app || status.is_some_and(|s| s.success()) {
        return None;
    }
    let lower = output.to_ascii_lowercase();
    if [
        "video unavailable",
        "this video is not available",
        "private video",
        "has been removed",
        "members-only",
        "join this channel",
        "sign in to confirm your age",
        "age-restricted",
        "live event will begin",
        "premieres in",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Some("This video is not available");
    }
    if [
        "not a bot",
        "http error 403",
        "403 forbidden",
        "unable to extract",
        "signature extraction",
        "n challenge",
        "youtube-dl failed: not found",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Some("YouTube blocked playback; try updating the player in Settings");
    }
    if [
        "requested format is not available",
        "no video formats found",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Some("This quality or codec is not available for this video");
    }
    if [
        "connection refused",
        "connection timed out",
        "timed out",
        "temporary failure in name resolution",
        "could not resolve",
        "failed to resolve",
        "network is unreachable",
        "no route to host",
        "http error 5",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Some("Could not reach YouTube");
    }
    if [
        "hwdec",
        "v4l2m2m",
        "vaapi",
        "vdpau",
        "error initializing",
        "could not initialize video",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Some("Could not start video playback; check quality or codec in Settings");
    }
    Some("Could not play this video")
}

/// YouTube's pick for what follows `id`, delivered on `tx`.
fn spawn_next_lookup(s: &Session, id: String, tx: std::sync::mpsc::Sender<Option<yt::Tile>>) {
    let ctx = s.ctx.clone();
    std::thread::spawn(move || {
        let next = details(&ctx, &id).ok().and_then(|d| {
            let id = d.autoplay?;
            Some(
                d.related
                    .into_iter()
                    .find(|t| t.id == id)
                    .unwrap_or(yt::Tile {
                        thumb: yt::video_thumb(&id),
                        id,
                        title: crate::i18n::tr("Next video").into(),
                        ..Default::default()
                    }),
            )
        });
        let _ = tx.send(next);
    });
}

fn spawn_segments_lookup(url: String, tx: std::sync::mpsc::Sender<Vec<community::Segment>>) {
    std::thread::spawn(move || {
        let segments = get_plain(&url)
            .ok()
            .map(|b| community::parse_segments(&b))
            .unwrap_or_default();
        let _ = tx.send(segments);
    });
}

/// SponsorBlock: jump over the segment at `p`, once. True when the skip runs
/// to the end of the video, which then ends here: seeking past the real end
/// can leave mpv paused without reporting it.
fn skip_segment(
    conn: &mut mpv::IpcConn,
    segments: &[community::Segment],
    skipped: &mut Vec<f64>,
    p: f64,
    dur: Option<f64>,
    looping: bool,
) -> bool {
    let Some((to, cat)) = community::skip_at(segments, p, dur, skipped) else {
        return false;
    };
    if let Some(seg) = segments.iter().find(|x| p >= x.start && p < x.end) {
        skipped.push(seg.start);
    }
    let to_end = dur.is_some_and(|d| to >= d - 1.0);
    if looping && to_end {
        skipped.clear();
        let _ = conn.command(&[Arg::Str("seek"), Arg::Num(0.0), Arg::Str("absolute")]);
    } else if to_end {
        let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("pause"), Arg::Str("yes")]);
    } else {
        let _ = conn.command(&[Arg::Str("seek"), Arg::Num(to), Arg::Str("absolute")]);
    }
    osd(
        conn,
        &format!(
            "{}: {}",
            crate::i18n::tr("Skipped"),
            crate::i18n::tr(community::category_label(&cat))
        ),
    );
    to_end && !looping
}

/// Quality from the control bar: same video, same place (live streams omit
/// `start=` so mpv rejoins at the live edge).
fn change_quality(
    conn: &mut mpv::IpcConn,
    s: &Session,
    cur: &yt::Tile,
    height: u32,
    at: f64,
    live: bool,
) {
    let fmt = player::format_string(height, s.codec, s.hdr, s.low_power);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("ytdl-format"),
        Arg::Str(&fmt),
    ]);
    let title = safe_media_title(&cur.title);
    let opts = match (live, title.trim().is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!("force-media-title={}", mpv::option_value(&title)),
        (false, true) => format!("start={at:.3}"),
        (false, false) => format!(
            "start={at:.3},force-media-title={}",
            mpv::option_value(&title)
        ),
    };
    loadfile_replace(conn, &cur.watch_url(), &opts);
    osd(
        conn,
        &format!(
            "{}: {}",
            crate::i18n::tr("Quality"),
            crate::i18n::tr(&player::resolution_label(height))
        ),
    );
}

fn change_quality_direct(
    conn: &mut mpv::IpcConn,
    s: &Session,
    title: &str,
    sel: &stream::SelectedPlayback,
    height: u32,
    at: f64,
    chapters_path: Option<&str>,
) {
    let fmt = player::format_string(height, s.codec, s.hdr, s.low_power);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("ytdl-format"),
        Arg::Str(&fmt),
    ]);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("user-data/cattube/loaded"),
        Arg::Str(""),
    ]);
    conn.clear_observed("eof-reached");
    conn.clear_observed("user-data/cattube/loaded");
    let media_title = safe_media_title(title);
    let uri = stream::edl_uri(&sel.video_url, sel.audio_url.as_deref());
    let opts = stream::loadfile_options(
        at,
        sel.is_live,
        &media_title,
        &sel.user_agent,
        chapters_path,
        &sel.headers,
    );
    loadfile_replace(conn, &uri, &opts);
    osd(
        conn,
        &format!(
            "{}: {}",
            crate::i18n::tr("Quality"),
            crate::i18n::tr(&player::resolution_label(height))
        ),
    );
}

struct ChapterFile(Option<PathBuf>);
impl ChapterFile {
    fn path(&self) -> Option<&str> {
        self.0.as_deref().and_then(|p| p.to_str())
    }
    fn replace(&mut self, next: Option<PathBuf>) {
        if let Some(old) = self.0.take() {
            let _ = std::fs::remove_file(old);
        }
        self.0 = next;
    }
}
impl Drop for ChapterFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn write_chapters_file(chapters: &[stream::Chapter], duration: Option<f64>) -> Option<PathBuf> {
    if chapters.is_empty() {
        return None;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = player::player_socket()
        .with_file_name(format!("cattube-ch-{}-{seq}.ffmeta", std::process::id()));
    let content = stream::ffmetadata_chapters(chapters, duration);
    cattube_core::util::write_atomic(&path, &content).ok()?;
    Some(path)
}

fn attach_external_tracks(
    conn: &mut mpv::IpcConn,
    sel: &stream::SelectedPlayback,
    resolved: &ResolvedStream,
    subs_on: bool,
) {
    for a in &sel.extra_audios {
        let _ = conn.command(&[
            Arg::Str("audio-add"),
            Arg::Str(&a.url),
            Arg::Str("auto"),
            Arg::Str(&a.title),
            Arg::Str(&a.language),
        ]);
    }
    if !subs_on {
        let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("sid"), Arg::Str("no")]);
    }
    let label = |sub: &stream::SubtitleTrack| {
        let name = sub.name.trim().trim_end_matches(" (Original)");
        let name = if name.is_empty() { &sub.lang } else { name };
        if sub.auto && !name.to_lowercase().contains("auto") {
            format!("{name} ({})", crate::i18n::tr("auto-generated"))
        } else {
            name.to_string()
        }
    };
    let (auto, uploaded): (Vec<_>, Vec<_>) = resolved.subtitles.iter().partition(|sub| sub.auto);
    let mut names = Vec::with_capacity(resolved.subtitles.len());
    for (i, sub) in uploaded.iter().enumerate() {
        let name = label(sub);
        add_subtitle(conn, &sub.url, subs_on && i == 0, &name, &sub.lang);
        names.push(name);
    }
    // The automatic ones come after a download and a conversion, off the
    // watcher's thread: the order here is the one they are added in.
    let auto: Vec<_> = auto
        .into_iter()
        .map(|sub| stream::SubtitleTrack {
            name: label(sub),
            ..sub.clone()
        })
        .collect();
    names.extend(auto.iter().map(|sub| sub.name.clone()));
    let names: Vec<String> = names.iter().map(|n| n.replace(';', ",")).collect();
    let _ = conn.command(&[
        Arg::Str("script-message"),
        Arg::Str("cattube-subs"),
        Arg::Str(&names.join(";")),
    ]);
    let generation = CAPTIONS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    if !auto.is_empty() {
        let job = CaptionsJob {
            generation,
            video_id: resolved.video_id.clone(),
            user_agent: resolved.user_agent.clone(),
            select: subs_on && uploaded.is_empty(),
            tracks: auto,
        };
        let _ = std::thread::Builder::new()
            .name("cattube-captions".into())
            .spawn(move || add_auto_captions(&job, &player::player_socket()));
    }
}

fn add_subtitle(conn: &mut mpv::IpcConn, file: &str, select: bool, name: &str, lang: &str) {
    let _ = conn.command(&[
        Arg::Str("sub-add"),
        Arg::Str(file),
        Arg::Str(if select { "select" } else { "auto" }),
        Arg::Str(name),
        Arg::Str(lang),
    ]);
}

/// The newest [`CaptionsJob`]: another video, quality or reload replaces it.
static CAPTIONS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct CaptionsJob {
    generation: u64,
    video_id: String,
    user_agent: String,
    /// Subtitles are on and the video has no uploaded ones.
    select: bool,
    tracks: Vec<stream::SubtitleTrack>,
}

impl CaptionsJob {
    /// The file these captions were asked for is still the one loaded.
    fn current(&self, conn: &mut mpv::IpcConn) -> bool {
        CAPTIONS_GENERATION.load(std::sync::atomic::Ordering::SeqCst) == self.generation
            && conn.get_str("user-data/cattube/loaded").as_deref() == Some(&self.video_id)
    }
}

/// Download the automatic captions, convert them (see
/// [`stream::captions_vtt`]) and add them to the player. When that fails
/// the player gets YouTube's own VTT.
fn add_auto_captions(job: &CaptionsJob, socket: &Path) {
    for (i, sub) in job.tracks.iter().enumerate() {
        let mut req = PLAIN_AGENT.get(&stream::json3_url(&sub.url));
        if !job.user_agent.is_empty() {
            req = req.set("User-Agent", &job.user_agent);
        }
        // A file, not `memory://`: the whole text would be in `track-list`.
        let file = read_response_text(req.call())
            .ok()
            .and_then(|json| stream::captions_vtt(&json))
            .and_then(|vtt| {
                let path = socket.with_file_name(format!(
                    "cattube-sub-{}-{}-{i}.vtt",
                    std::process::id(),
                    job.generation
                ));
                std::fs::write(&path, vtt).ok().map(|()| path)
            });
        let url = file.as_deref().and_then(Path::to_str).unwrap_or(&sub.url);
        let added = mpv::IpcConn::connect(socket).is_ok_and(|mut conn| {
            job.current(&mut conn) && {
                add_subtitle(&mut conn, url, job.select && i == 0, &sub.name, &sub.lang);
                true
            }
        });
        // mpv has read it whole by now.
        if let Some(path) = &file {
            let _ = std::fs::remove_file(path);
        }
        if !added {
            return;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectLoadCheck {
    Loaded,
    Failed,
    PlayerGone,
}

fn wait_available_at(player: &PlayerHandle, available_at: Option<u64>) -> bool {
    let Some(target) = available_at else {
        return true;
    };
    let current = now();
    if target <= current {
        return true;
    }
    let deadline = Instant::now() + Duration::from_secs((target - current).min(4));
    while Instant::now() < deadline {
        if player.exited() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !player.exited()
}

fn wait_resolve(
    player: &PlayerHandle,
    rx: &std::sync::mpsc::Receiver<Result<ResolvedStream, String>>,
) -> Option<Result<ResolvedStream, String>> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if player.exited() {
            return None;
        }
        match rx.try_recv() {
            Ok(res) => return Some(res),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                return Some(Err("Stream resolver stopped".into()));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if Instant::now() >= deadline {
            return Some(Err("Stream resolution timed out".into()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_direct_load(
    conn: &mut mpv::IpcConn,
    player: &PlayerHandle,
    id: &str,
) -> DirectLoadCheck {
    let started = Instant::now();
    let mut saw_loading = false;
    while started.elapsed() < Duration::from_secs(20) {
        if conn.closed() || player.exited() {
            return DirectLoadCheck::PlayerGone;
        }
        let loaded = conn.get_str("user-data/cattube/loaded").as_deref() == Some(id)
            || conn.get_str("path").is_some_and(|p| p.contains(id));
        let has_pos = conn.get_f64("time-pos").is_some();
        let eof = conn.get_bool("eof-reached").unwrap_or(false);
        if loaded && has_pos && !eof {
            return DirectLoadCheck::Loaded;
        }
        match conn.get_bool("idle-active") {
            Some(false) => saw_loading = true,
            Some(true)
                if (saw_loading || started.elapsed() >= Duration::from_millis(1500))
                    && !has_pos =>
            {
                return DirectLoadCheck::Failed;
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    DirectLoadCheck::Failed
}

fn spawn_resolve_task(params: ResolveParams) -> ResolveRx {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("cattube-resolve".into())
        .spawn(move || {
            let _ = tx.send(resolve_stream(&params));
        });
    rx
}

struct LoadTarget<'a> {
    tile: &'a yt::Tile,
    height: u32,
    start: f64,
}

fn try_load_resolved(
    conn: &mut mpv::IpcConn,
    player: &PlayerHandle,
    s: &Session,
    target: &LoadTarget<'_>,
    resolved: &ResolvedStream,
    chapter_file: &mut ChapterFile,
) -> Result<Option<stream::SelectedPlayback>, ()> {
    let cur = target.tile;
    let fmt = player::format_string(target.height, s.codec, s.hdr, s.low_power);
    let Some(sel) = stream::select_stream(resolved, target.height, s.codec, s.hdr, s.low_power)
    else {
        return Ok(None);
    };
    if !wait_available_at(player, sel.available_at) {
        return Err(());
    }
    let ch_path = write_chapters_file(&resolved.chapters, resolved.duration);
    chapter_file.replace(ch_path);
    let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("idle"), Arg::Str("yes")]);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("ytdl-format"),
        Arg::Str(&fmt),
    ]);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("user-data/cattube/loaded"),
        Arg::Str(""),
    ]);
    conn.clear_observed("eof-reached");
    conn.clear_observed("duration");
    conn.clear_observed("metadata/by-key/ytdl_is_live");
    conn.clear_observed("user-data/cattube/loaded");
    let _ = conn.command(&[
        Arg::Str("script-message"),
        Arg::Str("cattube-video"),
        Arg::Str(&cur.id),
        Arg::Str(if sel.is_live { "yes" } else { "no" }),
    ]);
    let title = safe_media_title(if cur.title.trim().is_empty() {
        &resolved.title
    } else {
        &cur.title
    });
    let uri = stream::edl_uri(&sel.video_url, sel.audio_url.as_deref());
    let opts = stream::loadfile_options(
        target.start,
        sel.is_live,
        &title,
        &sel.user_agent,
        chapter_file.path(),
        &sel.headers,
    );
    loadfile_replace(conn, &uri, &opts);
    let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("pause"), Arg::Str("no")]);
    match wait_for_direct_load(conn, player, &cur.id) {
        DirectLoadCheck::Loaded => {
            let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("idle"), Arg::Str("no")]);
            attach_external_tracks(conn, &sel, resolved, s.subs_on);
            Ok(Some(sel))
        }
        DirectLoadCheck::PlayerGone => Err(()),
        DirectLoadCheck::Failed => Ok(None),
    }
}

fn load_resolved_or_fallback(
    conn: &mut mpv::IpcConn,
    player: &PlayerHandle,
    s: &Session,
    target: LoadTarget<'_>,
    resolved_res: Option<Result<ResolvedStream, String>>,
    chapter_file: &mut ChapterFile,
) -> Result<Option<(ResolvedStream, stream::SelectedPlayback)>, ()> {
    let cur = target.tile;
    let height = target.height;
    let start = target.start;
    let fmt = player::format_string(height, s.codec, s.hdr, s.low_power);
    if let Some(Ok(resolved)) = resolved_res {
        if let Some(sel) = try_load_resolved(conn, player, s, &target, &resolved, chapter_file)? {
            return Ok(Some((resolved, sel)));
        }
        if resolved.source == stream::StreamSource::Innertube {
            record_fastpath_failure();
            if resident_socket_up()
                && let Ok(srv_resolved) =
                    resolve_via_server(&cur.id, &s.sub_langs, cur.kind == yt::Kind::Live)
                && let Some(sel) =
                    try_load_resolved(conn, player, s, &target, &srv_resolved, chapter_file)?
            {
                return Ok(Some((srv_resolved, sel)));
            }
        }
    }

    // Fallback: let mpv's ytdl_hook resolve watch_url directly. The hook is
    // loaded with the player (ytdl stays on), so it is ready for this load.
    chapter_file.replace(None);
    let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("ytdl"), Arg::Str("yes")]);
    let _ = conn.command(&[
        Arg::Str("set_property"),
        Arg::Str("ytdl-format"),
        Arg::Str(&fmt),
    ]);
    let _ = conn.command(&[
        Arg::Str("script-message"),
        Arg::Str("cattube-video"),
        Arg::Str(&cur.id),
    ]);
    let live = cur.kind == yt::Kind::Live;
    let title = safe_media_title(&cur.title);
    let opts = match (
        live,
        start.is_finite() && start > 0.0,
        title.trim().is_empty(),
    ) {
        (true, _, true) | (false, false, true) => String::new(),
        (true, _, false) | (false, false, false) => {
            format!("force-media-title={}", mpv::option_value(&title))
        }
        (false, true, true) => format!("start={start:.3}"),
        (false, true, false) => format!(
            "start={start:.3},force-media-title={}",
            mpv::option_value(&title)
        ),
    };
    conn.clear_observed("eof-reached");
    conn.clear_observed("duration");
    conn.clear_observed("metadata/by-key/ytdl_is_live");
    conn.clear_observed("user-data/cattube/loaded");
    loadfile_replace(conn, &cur.watch_url(), &opts);
    // Only now, with a file queued: an idle mpv (the direct load failed)
    // told idle=no with nothing to play quits on the spot, and the fallback
    // never ran. From here mpv closes when this video ends or fails, as the
    // app expects.
    let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("idle"), Arg::Str("no")]);
    let _ = conn.command(&[Arg::Str("set_property"), Arg::Str("pause"), Arg::Str("no")]);
    if !wait_for_video(conn, player, &cur.id) {
        return Err(());
    }
    Ok(None)
}

/// How long playback may wait for data with nothing arriving before the video
/// is loaded again from the same place.
const STALL: Duration = Duration::from_secs(30);

/// Playback waiting for data: since when neither the position nor the cache
/// has moved.
#[derive(Default)]
struct Stall(Option<(Instant, f64, f64)>);

impl Stall {
    /// True once nothing has arrived for [`STALL`].
    fn waiting(&mut self, now: Instant, position: f64, cached: f64) -> bool {
        match self.0 {
            Some((since, p, c)) if (p - position).abs() < 0.01 && (c - cached).abs() < 0.01 => {
                now.duration_since(since) >= STALL
            }
            _ => {
                self.0 = Some((now, position, cached));
                false
            }
        }
    }
}

/// Load the current video again, with fresh stream addresses, after it cut
/// out. `source`: where its streams came from (`None`: mpv's ytdl_hook);
/// `early`: it broke right after starting. `Err`: the player is gone.
fn reload_streams(
    conn: &mut mpv::IpcConn,
    player: &PlayerHandle,
    s: &Session,
    target: LoadTarget<'_>,
    source: Option<stream::StreamSource>,
    early: bool,
    chapter_file: &mut ChapterFile,
) -> Result<Option<ResolvedStream>, ()> {
    let _ = conn.command(&[
        Arg::Str("script-message-to"),
        Arg::Str("cattube_osd"),
        Arg::Str("cattube-loading"),
    ]);
    let resolved = match source {
        // The fast path's streams were refused: ask yt-dlp instead.
        Some(stream::StreamSource::Innertube) if early => {
            record_fastpath_failure();
            resident_socket_up().then(|| {
                let live = target.tile.kind == yt::Kind::Live;
                resolve_via_server(&target.tile.id, &s.sub_langs, live)
            })
        }
        Some(_) if can_direct_resolve(false) => {
            let params = ResolveParams::from_session(s, target.tile, target.height);
            Some(wait_resolve(player, &spawn_resolve_task(params)).ok_or(())?)
        }
        _ => None,
    };
    load_resolved_or_fallback(conn, player, s, target, resolved, chapter_file)
        .map(|r| r.map(|(resolved, _)| resolved))
}

/// The newest valid request for the related-videos browser.
fn related_request(msgs: &[Vec<String>]) -> Option<String> {
    msgs.iter()
        .rev()
        .find(|m| m.first().map(String::as_str) == Some("cattube-related"))
        .and_then(|m| m.get(1))
        .filter(|s| s.len() <= 20 && !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .cloned()
}

/// A new request supersedes prior work, including replies from the previous
/// video. The Lua browser preserves its focus as each thumbnail arrives.
fn spawn_related(
    s: &Session,
    id: String,
    request: String,
    requests: std::sync::Arc<RelatedRequests>,
) {
    let rs = Session {
        low_power: s.low_power,
        ctx: s.ctx.clone(),
        cache: s.cache.clone(),
        autoplay: s.autoplay,
        sponsorblock: None,
        max_height: s.max_height,
        codec: s.codec,
        hdr: s.hdr,
        sub_langs: String::new(),
        subs_on: false,
        hl: String::new(),
        gl: String::new(),
        start: 0.0,
        queue: Vec::new(),
        on_hide: None,
        on_video: None,
    };
    let expected = requests.begin();
    std::thread::spawn(move || send_related(&rs, &id, &request, &requests, expected));
}

/// The last related video picked in the player, if a valid one.
fn picked_related(msgs: &[Vec<String>]) -> Option<yt::Tile> {
    msgs.iter()
        .filter(|m| m.first().map(String::as_str) == Some("cattube-related-pick"))
        .filter_map(|m| {
            let id = m.get(1)?;
            yt::is_video_id(id).then(|| yt::Tile {
                id: id.clone(),
                title: m.get(2).cloned().unwrap_or_default(),
                byline: m.get(3).cloned().unwrap_or_default(),
                thumb: yt::video_thumb(id),
                ..yt::Tile::default()
            })
        })
        .next_back()
}

/// The "Up next" card, counting down from five.
fn show_up_next(conn: &mut mpv::IpcConn, next: &yt::Tile, thumb: Option<&CardThumbnail>) {
    let mut args: Vec<String> = vec!["next".into(), next.title.clone(), "5".into()];
    if let Some(pic) = thumb {
        let (p, w, h) = &pic.0;
        args.extend([p.clone(), w.to_string(), h.to_string()]);
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    card(conn, &a);
}

/// Wait for the replacement video itself to load (not the previous video's
/// leftover `time-pos` or `eof-reached`). False: the player is gone.
fn wait_for_video(conn: &mut mpv::IpcConn, player: &PlayerHandle, id: &str) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(45) {
        if conn.closed() || player.exited() {
            return false;
        }
        let switched = conn.get_str("user-data/cattube/loaded").as_deref() == Some(id)
            || conn.get_str("path").is_some_and(|p| p.contains(id));
        if switched
            && conn.get_f64("time-pos").is_some()
            && !conn.get_bool("eof-reached").unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    true
}

/// Watch the player until it goes away: SponsorBlock skips, quality
/// changes from the control bar, and what plays
/// next (an "Up next" card counting down, a loop, or nothing). Runs on
/// its own thread; `done` is called when the player has gone.
pub fn spawn_watcher(
    first: yt::Tile,
    player: PlayerHandle,
    s: Session,
    done: impl FnOnce(Ended) + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("cattube-player".into())
        .spawn(move || {
            let socket = player::player_socket();
            let mut ended = Ended::default();
            let initial_rx = player.take_initial_resolve();
            let mut conn = match connect_to_player(&player, &socket, !player.direct_idle) {
                Ok(conn) => conn,
                Err(why) => {
                    let (status, stopped_by_app, log) =
                        player.failure_info(Duration::from_millis(200));
                    if let Some(msg) = classify_player_error(
                        status,
                        stopped_by_app,
                        &log,
                        why == ConnectError::TimedOut,
                    ) {
                        if !log.trim().is_empty() {
                            eprintln!("cattube: playback failed:\n{}", log.trim());
                        }
                        ended.error = Some(msg.to_string());
                    }
                    done(ended);
                    return;
                }
            };
            // Subscribe to mpv property changes so the watcher stays idle
            // without polling IPC multiple times per second when SponsorBlock
            // has nothing to skip.
            let observed = conn.observe_property(1, "eof-reached").is_ok()
                && conn.observe_property(2, "duration").is_ok()
                && conn.observe_property(3, "pause").is_ok()
                && conn
                    .observe_property(4, "metadata/by-key/ytdl_is_live")
                    .is_ok();
            let _ = conn.observe_property(5, "user-data/cattube/loaded");
            let _ = conn.observe_property(6, "paused-for-cache");
            let mut queue = s.queue.clone();
            let mut history: Vec<yt::Tile> = Vec::new();
            let mut cur = first;
            let mut cur_height = s.max_height;
            let mut cur_start = s.start;
            let mut pending_rx = initial_rx;
            let mut need_load = player.direct_idle;
            let mut prefetched: Option<(String, ResolvedStream)> = None;
            let mut cur_chapter_file = ChapterFile(None);
            let mut started_any_playback = false;
            let mut initial_load_failed = false;
            let related_requests = std::sync::Arc::new(RelatedRequests::default());
            'videos: loop {
                cattube_core::watched::record(&player::data_home(), &cur);
                if let Some(on_video) = &s.on_video {
                    on_video(cur.clone());
                }
                related_requests.begin();
                // Network jobs never block Back, stop or the control bar.
                let mut next_id = if s.autoplay == crate::prefs::Autoplay::Next {
                    queue.first().cloned()
                } else {
                    None
                };
                let mut next_pending =
                    s.autoplay == crate::prefs::Autoplay::Next && next_id.is_none();
                let (next_tx, next_rx) = std::sync::mpsc::channel();
                if next_pending {
                    spawn_next_lookup(&s, cur.id.clone(), next_tx);
                }
                episode_controls(&mut conn, !history.is_empty(), next_id.is_some());
                // Looping is done here, not by mpv's loop-file, which would
                // also start over when the stream cuts out. Without the pause
                // at the end, the controls do not flash on every round.
                let looping = s.autoplay == crate::prefs::Autoplay::Loop;
                let _ = conn.command(&[
                    Arg::Str("set_property"),
                    Arg::Str("keep-open-pause"),
                    Arg::Str(if looping { "no" } else { "yes" }),
                ]);
                let (segments_tx, segments_rx) = std::sync::mpsc::channel();
                let mut segments_pending = false;
                if let Some(url) = s
                    .sponsorblock
                    .as_ref()
                    .and_then(|cats| community::segments_url(&cur.id, cats))
                {
                    segments_pending = true;
                    spawn_segments_lookup(url, segments_tx);
                }
                let mut segments: Vec<community::Segment> = Vec::new();
                let _ = conn.command(&[
                    Arg::Str("script-message"),
                    Arg::Str("cattube-segments"),
                    Arg::Str(""),
                ]);

                let mut cur_resolved: Option<ResolvedStream> = None;
                if need_load {
                    let resolved_res = if prefetched.as_ref().is_some_and(|(id, _)| id == &cur.id) {
                        prefetched.take().map(|(_, r)| Ok(r))
                    } else if let Some(rx) = pending_rx.take() {
                        match wait_resolve(&player, &rx) {
                            Some(res) => Some(res),
                            None => {
                                initial_load_failed = !started_any_playback;
                                break 'videos;
                            }
                        }
                    } else {
                        None
                    };
                    match load_resolved_or_fallback(
                        &mut conn,
                        &player,
                        &s,
                        LoadTarget {
                            tile: &cur,
                            height: cur_height,
                            start: cur_start,
                        },
                        resolved_res,
                        &mut cur_chapter_file,
                    ) {
                        Ok(Some((resolved, _sel))) => {
                            cur_resolved = Some(resolved);
                        }
                        Ok(None) => {}
                        Err(()) => {
                            initial_load_failed = !started_any_playback;
                            break 'videos;
                        }
                    }
                } else {
                    let _ = conn.command(&[
                        Arg::Str("script-message"),
                        Arg::Str("cattube-video"),
                        Arg::Str(&cur.id),
                    ]);
                }
                started_any_playback = true;

                let mut skipped: Vec<f64> = Vec::new();
                let mut last = (0.0f64, None::<f64>);
                // A live stream has no place to come back to (its time is
                // the stream's, and mpv cannot seek a start into it): it is
                // never saved. Known from the card, resolver, else observed from mpv.
                let mut live =
                    cur.kind == yt::Kind::Live || cur_resolved.as_ref().is_some_and(|r| r.is_live);
                let mut live_asked = live;
                let mut card_until: Option<Instant> = None;
                let mut last_count: Option<u64> = None;
                let mut quit_sent = false;
                // A skip that runs to the end (end cards, outros) ends the
                // video here: seeking past the real end can leave mpv
                // paused without reporting it.
                let mut skipped_to_end = false;
                let mut thumb: Option<CardThumbnail> = None;
                let width = conn.get_f64("osd-width").unwrap_or(1920.0);
                let mut thumb_job = next_id.as_ref().map(|n| {
                    fetch_card_thumbnail(s.cache.clone(), n.id.clone(), width, s.low_power)
                });
                let mut pending_reattach: Option<stream::SelectedPlayback> = None;
                // Where this video was last reloaded after a cut-out or a stall.
                let mut reloaded_at: Option<f64> = None;
                let mut stall = Stall::default();
                let mut prefetch_for: Option<String> = None;
                let mut prefetch_rx: Option<ResolveRx> = None;
                let mut last_prefetch_probe = Instant::now();
                let mut video_started_at = Instant::now();
                loop {
                    match next_rx.try_recv() {
                        Ok(next) => {
                            next_id = next;
                            next_pending = false;
                            thumb_job = next_id.as_ref().map(|n| {
                                fetch_card_thumbnail(
                                    s.cache.clone(),
                                    n.id.clone(),
                                    width,
                                    s.low_power,
                                )
                            });
                            episode_controls(&mut conn, !history.is_empty(), next_id.is_some());
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) if next_pending => {
                            next_pending = false;
                            episode_controls(&mut conn, !history.is_empty(), next_id.is_some());
                        }
                        Err(_) => {}
                    }
                    match segments_rx.try_recv() {
                        Ok(found) => {
                            segments_pending = false;
                            segments = found;
                            let marks = segments
                                .iter()
                                .map(|x| format!("{:.1}-{:.1}", x.start, x.end))
                                .collect::<Vec<_>>()
                                .join(",");
                            let _ = conn.command(&[
                                Arg::Str("script-message"),
                                Arg::Str("cattube-segments"),
                                Arg::Str(&marks),
                            ]);
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            segments_pending = false;
                        }
                        Err(_) => {}
                    }
                    if let Some(job) = &thumb_job {
                        match job.try_recv() {
                            Ok(pic) => {
                                thumb = pic;
                                thumb_job = None;
                                if card_until.is_some()
                                    && let Some(pic) = &thumb
                                {
                                    let (p, w, h) = &pic.0;
                                    card(&mut conn, &["thumb", p, &w.to_string(), &h.to_string()]);
                                }
                            }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                thumb_job = None;
                            }
                            Err(_) => {}
                        }
                    }
                    if let Some(rx) = &prefetch_rx {
                        match rx.try_recv() {
                            Ok(Ok(resolved)) => {
                                if let Some(id) = prefetch_for.as_ref() {
                                    prefetched = Some((id.clone(), resolved));
                                }
                                prefetch_rx = None;
                            }
                            Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                prefetch_rx = None;
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        }
                    }
                    let paused = observed && conn.observed_bool("pause").unwrap_or(false);
                    let poll_pos = !segments.is_empty() && !paused;
                    let wait = if card_until.is_some()
                        || next_pending
                        || segments_pending
                        || thumb_job.is_some()
                        || pending_reattach.is_some()
                    {
                        Duration::from_millis(250)
                    } else if poll_pos || !observed {
                        Duration::from_millis(400)
                    } else {
                        Duration::from_millis(1000)
                    };
                    let msgs = conn.messages(wait);
                    if conn.closed() || player.exited() {
                        if !live {
                            ended.positions.push((cur.id.clone(), last.0, last.1));
                        }
                        break 'videos;
                    }
                    if pending_reattach.is_some()
                        && let Some(resolved) = &cur_resolved
                    {
                        let loaded = (observed
                            && conn.observed_str("user-data/cattube/loaded") == Some(&cur.id))
                            || conn.get_str("user-data/cattube/loaded").as_deref() == Some(&cur.id);
                        if loaded && let Some(sel) = pending_reattach.take() {
                            attach_external_tracks(&mut conn, &sel, resolved, s.subs_on);
                        }
                    }
                    let dur = if observed {
                        conn.observed_f64("duration").filter(|d| *d > 0.0)
                    } else {
                        conn.get_f64("duration").filter(|d| *d > 0.0)
                    };
                    if !live {
                        if observed {
                            live =
                                conn.observed_str("metadata/by-key/ytdl_is_live") == Some("true");
                        } else if !live_asked {
                            live_asked = true;
                            live = conn.get_str("metadata/by-key/ytdl_is_live").as_deref()
                                == Some("true");
                        }
                    }
                    // Poll time-pos only while SponsorBlock has segments to
                    // skip during active playback (or if property observation
                    // is unavailable); cattube-osd.lua owns disk checkpoints.
                    if poll_pos || !observed {
                        if let Some(p) = conn.get_f64("time-pos") {
                            last = (p, dur);
                            if !segments.is_empty() {
                                skipped_to_end |= skip_segment(
                                    &mut conn,
                                    &segments,
                                    &mut skipped,
                                    p,
                                    dur,
                                    looping,
                                );
                            }
                        }
                    } else if dur.is_some() {
                        last.1 = dur;
                    }
                    // Pre-resolve the upcoming video near the end of playback so
                    // switching to Up Next avoids waiting on extraction.
                    if direct_extract_enabled()
                        && let Some(next) = &next_id
                        && prefetch_rx.is_none()
                        && prefetch_for.as_deref() != Some(next.id.as_str())
                        && prefetched.as_ref().is_none_or(|(id, _)| id != &next.id)
                    {
                        if !poll_pos && last_prefetch_probe.elapsed() >= Duration::from_secs(5) {
                            last_prefetch_probe = Instant::now();
                            if let Some(p) = conn.get_f64("time-pos") {
                                last = (p, dur);
                            }
                        }
                        let should_prefetch = dur
                            .is_some_and(|d| d >= 60.0 && last.0 > 0.0 && (d - last.0) <= 45.0)
                            || (dur.is_none_or(|d| d < 60.0)
                                && video_started_at.elapsed() >= Duration::from_secs(15));
                        if should_prefetch && can_direct_resolve(next.kind == yt::Kind::Live) {
                            prefetch_for = Some(next.id.clone());
                            prefetch_rx = Some(spawn_resolve_task(ResolveParams::from_session(
                                &s, next, cur_height,
                            )));
                        }
                    }
                    let want = |name: &str| {
                        msgs.iter()
                            .filter(|m| m.first().map(String::as_str) == Some(name))
                            .filter_map(|m| m.get(1).cloned())
                            .next_back()
                    };
                    // Back with the controls hidden: CatTube's list comes
                    // over the video, which plays on. Raised from here: the
                    // list's window, hidden behind the video, handles
                    // nothing until it shows. Stop it if that fails.
                    if msgs
                        .iter()
                        .any(|m| m.first().map(String::as_str) == Some("cattube-hide"))
                    {
                        if raise_window(APP_WINDOW) {
                            if let Some(f) = &s.on_hide {
                                f(cur.clone());
                            }
                        } else {
                            quit_sent = true;
                            let _ = conn.command(&[Arg::Str("quit")]);
                        }
                    }
                    // Quality from the control bar: same video, same place.
                    if let Some(h) = want("cattube-quality").and_then(|h| h.parse::<u32>().ok()) {
                        let h = player::LIMITS.clamp_height(h);
                        cur_height = h;
                        if !live && let Some(p) = conn.get_f64("time-pos") {
                            last = (p, dur);
                        }
                        conn.clear_observed("eof-reached");
                        if let Some(resolved) = &cur_resolved
                            && let Some(sel) =
                                stream::select_stream(resolved, h, s.codec, s.hdr, s.low_power)
                        {
                            let title = if cur.title.trim().is_empty() {
                                resolved.title.as_str()
                            } else {
                                cur.title.as_str()
                            };
                            change_quality_direct(
                                &mut conn,
                                &s,
                                title,
                                &sel,
                                h,
                                last.0,
                                cur_chapter_file.path(),
                            );
                            pending_reattach = Some(sel);
                        } else {
                            if cur_resolved.is_some() {
                                let _ = conn.command(&[
                                    Arg::Str("set_property"),
                                    Arg::Str("ytdl"),
                                    Arg::Str("yes"),
                                ]);
                                cur_resolved = None;
                            }
                            change_quality(&mut conn, &s, &cur, h, last.0, live);
                        }
                    }
                    // A new request supersedes prior work, including replies from
                    // the previous video. The Lua browser preserves its focus as
                    // each thumbnail arrives.
                    if let Some(request) = related_request(&msgs) {
                        spawn_related(&s, cur.id.clone(), request, related_requests.clone());
                    }
                    // A related video picked: it plays next, right away.
                    let picked = picked_related(&msgs);
                    let jump = match want("cattube-episode").as_deref() {
                        Some("next") => next_id.clone(),
                        Some("prev") => history.pop(),
                        _ => None,
                    }
                    .or(picked);
                    let eof = if observed {
                        conn.observed_bool("eof-reached").unwrap_or(false)
                    } else {
                        conn.get_bool("eof-reached").unwrap_or(false)
                    } || skipped_to_end;
                    // A stream that cut out ends like a finished video, or
                    // waits for data that never comes: get fresh streams and
                    // go on from the same place.
                    let recoverable = !live
                        && !skipped_to_end
                        && !quit_sent
                        && card_until.is_none()
                        && jump.is_none();
                    let interrupted = recoverable
                        && eof
                        && conn.get_f64("time-pos").is_some_and(|p| {
                            last = (p, dur);
                            player::premature_eof(p, dur)
                        });
                    let waiting = recoverable
                        && !eof
                        && conn.observed_bool("paused-for-cache") == Some(true)
                        && conn.get_bool("pause") == Some(false);
                    let stalled = if waiting {
                        if let Some(p) = conn.get_f64("time-pos") {
                            last = (p, dur);
                        }
                        let cached = conn.get_f64("demuxer-cache-time").unwrap_or(-1.0);
                        stall.waiting(Instant::now(), last.0, cached)
                    } else {
                        stall = Stall::default();
                        false
                    };
                    if interrupted || stalled {
                        let mut gone = false;
                        if player::may_recover(last.0, reloaded_at) {
                            reloaded_at = Some(last.0);
                            stall = Stall::default();
                            pending_reattach = None;
                            match reload_streams(
                                &mut conn,
                                &player,
                                &s,
                                LoadTarget {
                                    tile: &cur,
                                    height: cur_height,
                                    start: last.0,
                                },
                                cur_resolved.as_ref().map(|r| r.source),
                                video_started_at.elapsed() < Duration::from_secs(30),
                                &mut cur_chapter_file,
                            ) {
                                Ok(next_res) => {
                                    cur_resolved = next_res;
                                    video_started_at = Instant::now();
                                    continue;
                                }
                                Err(()) => gone = true,
                            }
                        }
                        ended.positions.push((cur.id.clone(), last.0, last.1));
                        if !gone {
                            let _ = conn.command(&[Arg::Str("quit")]);
                        }
                        player.reap_or_kill(Duration::from_secs(1));
                        if gone {
                            let (status, stopped_by_app, _) = player.failure_info(Duration::ZERO);
                            // Closed by the viewer meanwhile: nothing to say.
                            if stopped_by_app || status.is_some_and(|s| s.success()) {
                                break 'videos;
                            }
                        }
                        ended.error = Some("Stream interrupted. Your place is saved.".into());
                        break 'videos;
                    }
                    if eof && looping && !skipped_to_end {
                        skipped.clear();
                        reloaded_at = None;
                        conn.clear_observed("eof-reached");
                        let _ =
                            conn.command(&[Arg::Str("seek"), Arg::Num(0.0), Arg::Str("absolute")]);
                        continue;
                    }
                    // The end: "Up next" counts down five seconds.
                    if eof && !quit_sent && !next_pending && card_until.is_none() && jump.is_none()
                    {
                        match &next_id {
                            Some(n) => {
                                show_up_next(&mut conn, n, thumb.as_ref());
                                card_until = Some(Instant::now() + Duration::from_secs(5));
                                last_count = Some(5);
                            }
                            None => {
                                quit_sent = true;
                                let _ = conn.command(&[Arg::Str("quit")]);
                            }
                        }
                    }
                    let result = want("cattube-card-result");
                    if let Some(until) = card_until {
                        let ms = until.saturating_duration_since(Instant::now()).as_millis();
                        let left = (ms as u64).div_ceil(1000);
                        if last_count != Some(left) {
                            card(&mut conn, &["count", &left.to_string()]);
                            last_count = Some(left);
                        }
                        if result.as_deref() == Some("cancel") || result.as_deref() == Some("stop")
                        {
                            card(&mut conn, &["hide"]);
                            quit_sent = true;
                            let _ = conn.command(&[Arg::Str("quit")]);
                            card_until = None;
                            last_count = None;
                        }
                    }
                    let go_next = jump.clone().or_else(|| {
                        card_until
                            .filter(|u| Instant::now() >= *u || result.as_deref() == Some("play"))
                            .and(next_id.clone())
                    });
                    if let Some(n) = go_next {
                        card(&mut conn, &["hide"]);
                        if !live {
                            if let Some(p) = conn.get_f64("time-pos") {
                                last = (p, dur);
                            }
                            ended.positions.push((cur.id.clone(), last.0, last.1));
                        }
                        let backwards = want("cattube-episode").as_deref() == Some("prev");
                        if !backwards {
                            history.push(cur.clone());
                            if queue.first().is_some_and(|q| q.id == n.id) {
                                queue.remove(0);
                            }
                        }
                        cur = n;
                        cur_start = 0.0;
                        if direct_extract_enabled() {
                            if prefetched.as_ref().is_some_and(|(id, _)| id == &cur.id) {
                                pending_rx = None;
                                need_load = true;
                            } else if prefetch_for.as_deref() == Some(cur.id.as_str())
                                && prefetch_rx.is_some()
                            {
                                pending_rx = prefetch_rx.take();
                                need_load = true;
                            } else if can_direct_resolve(cur.kind == yt::Kind::Live) {
                                pending_rx = Some(spawn_resolve_task(ResolveParams::from_session(
                                    &s, &cur, cur_height,
                                )));
                                need_load = true;
                            } else {
                                need_load = false;
                            }
                        } else {
                            need_load = false;
                        }
                        if !need_load {
                            let _ = conn.command(&[
                                Arg::Str("set_property"),
                                Arg::Str("ytdl"),
                                Arg::Str("yes"),
                            ]);
                            let title = safe_media_title(&cur.title);
                            let opts = format!("force-media-title={}", mpv::option_value(&title));
                            conn.clear_observed("eof-reached");
                            conn.clear_observed("duration");
                            conn.clear_observed("metadata/by-key/ytdl_is_live");
                            loadfile_replace(&mut conn, &cur.watch_url(), &opts);
                            // The end left it paused on the last frame (for the card).
                            let _ = conn.command(&[
                                Arg::Str("set_property"),
                                Arg::Str("pause"),
                                Arg::Str("no"),
                            ]);
                            // Wait for the replacement video itself to load (not the previous
                            // video's leftover `time-pos` or `eof-reached`).
                            if !wait_for_video(&mut conn, &player, &cur.id) {
                                break 'videos;
                            }
                        }
                        continue 'videos;
                    }
                }
            }
            drop(cur_chapter_file);
            if initial_load_failed {
                let (status, stopped_by_app, log) = player.failure_info(Duration::from_millis(200));
                if let Some(msg) = classify_player_error(status, stopped_by_app, &log, false) {
                    if !log.trim().is_empty() {
                        eprintln!("cattube: playback failed:\n{}", log.trim());
                    }
                    ended.error = Some(msg.to_string());
                }
            }
            related_requests.begin();
            done(ended);
        });
}

#[cfg(test)]
mod player_tests {
    use super::*;

    #[test]
    fn player_messages_keep_the_newest_valid_request_and_pick() {
        let m = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let msgs = vec![
            m(&["cattube-related", "1"]),
            m(&["cattube-related-pick", "aaaaaaaaaaa", "First", "Channel"]),
            m(&["cattube-related", "22"]),
            m(&["cattube-related-pick", "bbbbbbbbbbb", "Second"]),
            m(&["cattube-related-pick", "not a video id"]),
        ];
        assert_eq!(related_request(&msgs).as_deref(), Some("22"));
        let pick = picked_related(&msgs).unwrap();
        assert_eq!(
            (pick.id.as_str(), pick.title.as_str()),
            ("bbbbbbbbbbb", "Second")
        );
        assert_eq!(related_request(&[m(&["cattube-related", "1; rm"])]), None);
        assert!(picked_related(&[]).is_none());
    }

    #[test]
    fn downloads_must_match_their_published_checksum() {
        let root = std::env::temp_dir().join(format!("cattube-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tool = root.join("tool");
        let sums = root.join("sums");
        let out = root.join("out");
        std::fs::write(&tool, b"abc").unwrap();
        let url = format!("file://{}", tool.display());
        let sums_url = format!("file://{}", sums.display());
        std::fs::write(
            &sums,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  tool\n",
        )
        .unwrap();
        assert!(download_verified(&url, &sums_url, "tool", &out).is_ok());
        std::fs::write(&tool, b"tampered").unwrap();
        assert!(download_verified(&url, &sums_url, "tool", &out).is_err());
        assert!(download_verified(&url, &sums_url, "absent", &out).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn card_thumbnail_matches_osd_slot_dimensions() {
        assert_eq!(thumbnail_size(1920.0, CARD_THUMB_W), (256, 144));
        assert_eq!(thumbnail_size(1280.0, CARD_THUMB_W), (170, 96));
        assert_eq!(thumbnail_size(3840.0, CARD_THUMB_W), (512, 288));
        // Low-power related atlas is half scale (4x less RAM/I/O) and tiles fit cleanly.
        let (aw, sx, sy, tw, scale) = related_atlas_geometry(true);
        assert_eq!((aw, sx, sy, scale), (840, 215, 160, 0.5));
        let (w, h) = thumbnail_size(1920.0, tw);
        assert_eq!(3 * sx + w as usize, aw);
        assert!((h as usize) < sy);
    }

    #[test]
    fn player_handle_detects_early_exit_and_kills_stuck_child() {
        let fast = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let handle = PlayerHandle::new(fast);
        let t0 = Instant::now();
        while !handle.exited() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.exited());

        let stuck = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let stuck_handle = PlayerHandle::new(stuck);
        assert!(!stuck_handle.exited());
        let at = Instant::now();
        stuck_handle.reap_or_kill(Duration::from_millis(40));
        assert!(stuck_handle.exited());
        assert!(at.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn player_handle_captures_error_output_and_classifies_failures() {
        let (reader, writer) = std::io::pipe().unwrap();
        let writer2 = writer.try_clone().unwrap();
        let child = std::process::Command::new("sh")
            .args([
                "-c",
                "echo '[ytdl_hook] ERROR: [youtube] xyz: Video unavailable'; exit 2",
            ])
            .stdout(std::process::Stdio::from(writer))
            .stderr(std::process::Stdio::from(writer2))
            .spawn()
            .unwrap();
        let handle = PlayerHandle::with_log_pipe(child, reader, false, None);
        let t0 = Instant::now();
        while !handle.exited() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (status, stopped, log) = handle.failure_info(Duration::from_millis(200));
        assert!(!stopped);
        assert_eq!(status.and_then(|s| s.code()), Some(2));
        assert!(log.contains("Video unavailable"), "{log:?}");
        assert_eq!(
            classify_player_error(status, stopped, &log, false),
            Some("This video is not available")
        );
        // Clean user quit (exit 0) or app-initiated stop must not show an error.
        let ok_status = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .status()
            .unwrap();
        assert_eq!(
            classify_player_error(Some(ok_status), false, "anything", false),
            None
        );
        assert_eq!(classify_player_error(status, true, &log, false), None);
        // Timeout always reports a timeout even though connect_to_player stopped mpv.
        assert_eq!(
            classify_player_error(status, true, "", true),
            Some("The video took too long to start")
        );
        assert_eq!(
            classify_player_error(
                status,
                false,
                "[ytdl_hook] ERROR: Sign in to confirm you're not a bot",
                false
            ),
            Some("YouTube blocked playback; try updating the player in Settings")
        );
        assert_eq!(
            classify_player_error(
                status,
                false,
                "[ytdl_hook] ERROR: Requested format is not available",
                false
            ),
            Some("This quality or codec is not available for this video")
        );
        assert_eq!(
            classify_player_error(status, false, "[ffmpeg] tcp: Connection refused", false),
            Some("Could not reach YouTube")
        );
        assert_eq!(
            classify_player_error(status, false, "[vd] Failed to open hwdec v4l2m2m", false),
            Some("Could not start video playback; check quality or codec in Settings")
        );
        assert_eq!(
            classify_player_error(status, false, "unknown failure", false),
            Some("Could not play this video")
        );
    }

    #[test]
    fn a_stall_counts_only_while_nothing_arrives() {
        let t0 = Instant::now();
        let after = |s: u64| t0 + Duration::from_secs(s);
        let mut stall = Stall::default();
        assert!(!stall.waiting(t0, 24.0, 24.5));
        assert!(!stall.waiting(after(29), 24.0, 24.5));
        // A slow connection still fills the cache: it is not stalled.
        assert!(!stall.waiting(after(31), 24.0, 25.0));
        assert!(!stall.waiting(after(60), 24.0, 25.0));
        assert!(stall.waiting(after(61), 24.0, 25.0));
    }

    #[test]
    fn loadfile_replace_falls_back_to_three_arg_signature_for_older_mpv() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        let (a, mut b) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut reader = BufReader::new(b.try_clone().unwrap());
            let mut seen = Vec::new();
            for reply_err in ["invalid parameter", "success"] {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req = mpv::parse_json(line.trim()).unwrap();
                let id = req.get("request_id").unwrap().as_f64().unwrap() as u64;
                let cmd = req.get("command").unwrap().as_arr().unwrap().len();
                seen.push(cmd);
                writeln!(
                    b,
                    r#"{{"error":"{reply_err}","data":null,"request_id":{id}}}"#
                )
                .unwrap();
            }
            seen
        });
        let mut conn = mpv::IpcConn::from_stream(a).unwrap();
        loadfile_replace(
            &mut conn,
            "https://www.youtube.com/watch?v=WhWc3b3KhnY",
            "start=1.000",
        );
        drop(conn);
        // 5 elements: ["loadfile", url, "replace", -1, opts] -> fallback to 4 elements without -1.
        assert_eq!(server.join().unwrap(), vec![5, 4]);
    }

    #[test]
    fn auto_captions_are_converted_and_added_only_to_their_video() {
        use std::io::{BufRead, BufReader, Read, Write};
        let dir = std::env::temp_dir().join(format!("cattube-captions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("mpv.sock");
        let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", web.local_addr().unwrap());
        // "/ok" has json3 captions; anything else is refused.
        std::thread::spawn(move || {
            for c in web.incoming() {
                let mut c = c.unwrap();
                let mut head = [0u8; 2048];
                let n = c.read(&mut head).unwrap();
                let ok = head[..n].starts_with(b"GET /ok?lang=en&fmt=json3 ");
                let (status, body) = if ok {
                    let cue = r#"{"tStartMs":0,"dDurationMs":900,"segs":[{"utf8":"hi"}]}"#;
                    ("200 OK", format!(r#"{{"events":[{cue}]}}"#))
                } else {
                    ("404 Not Found", String::new())
                };
                let _ = write!(
                    c,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        // A player with WhWc3b3KhnY loaded; reports each sub-add and the
        // text of its file at that moment.
        let (tx, added) = std::sync::mpsc::channel::<(Vec<String>, Option<String>)>();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for c in listener.incoming() {
                let mut c = c.unwrap();
                for line in BufReader::new(c.try_clone().unwrap()).lines() {
                    let req = mpv::parse_json(&line.unwrap()).unwrap();
                    let id = req.get("request_id").unwrap().as_f64().unwrap();
                    let args: Vec<String> = (req.get("command").unwrap().as_arr().unwrap())
                        .iter()
                        .map(|a| a.as_str().unwrap_or("").to_string())
                        .collect();
                    if args[0] == "sub-add" {
                        let text = std::fs::read_to_string(&args[1]).ok();
                        tx.send((args, text)).unwrap();
                    }
                    let reply =
                        format!(r#"{{"error":"success","data":"WhWc3b3KhnY","request_id":{id}}}"#);
                    let _ = writeln!(c, "{reply}");
                }
            }
        });
        let track = |path: &str| stream::SubtitleTrack {
            lang: "en".into(),
            name: "English (auto)".into(),
            url: format!("{base}/{path}?lang=en&fmt=vtt"),
            auto: true,
        };
        let mut job = CaptionsJob {
            generation: CAPTIONS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
            video_id: "WhWc3b3KhnY".into(),
            user_agent: "UA".into(),
            select: true,
            tracks: vec![track("ok"), track("gone")],
        };
        add_auto_captions(&job, &socket);
        let (args, text) = added.try_recv().unwrap();
        assert_eq!(args[2..], ["select", "English (auto)", "en"]);
        assert_eq!(
            text.unwrap(),
            "WEBVTT\n\n00:00:00.000 --> 00:00:00.900\nhi\n\n"
        );
        assert!(!Path::new(&args[1]).exists());
        // No json3: YouTube's own VTT.
        let (args, _) = added.try_recv().unwrap();
        assert_eq!(args[1], format!("{base}/gone?lang=en&fmt=vtt"));
        assert_eq!(args[2], "auto");
        // Another video by now, or the same one loaded again: nothing is added.
        job.video_id = "B4EPW7JUMTM".into();
        add_auto_captions(&job, &socket);
        job.video_id = "WhWc3b3KhnY".into();
        job.generation -= 1;
        add_auto_captions(&job, &socket);
        assert!(added.try_recv().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn change_quality_omits_start_option_on_live_streams() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        let run_case = |live: bool| -> String {
            let (a, mut b) = UnixStream::pair().unwrap();
            let server = std::thread::spawn(move || {
                let mut reader = BufReader::new(b.try_clone().unwrap());
                let mut loadfile_opts = String::new();
                for _ in 0..3 {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let req = mpv::parse_json(line.trim()).unwrap();
                    let id = req.get("request_id").unwrap().as_f64().unwrap() as u64;
                    let cmd = req.get("command").unwrap().as_arr().unwrap();
                    if cmd.first().and_then(mpv::Json::as_str) == Some("loadfile") {
                        loadfile_opts = cmd
                            .last()
                            .and_then(mpv::Json::as_str)
                            .unwrap_or("")
                            .to_string();
                    }
                    writeln!(b, r#"{{"error":"success","data":null,"request_id":{id}}}"#).unwrap();
                }
                loadfile_opts
            });
            let mut conn = mpv::IpcConn::from_stream(a).unwrap();
            let s = Session {
                low_power: true,
                ctx: String::new(),
                cache: PathBuf::new(),
                autoplay: crate::prefs::Autoplay::Off,
                sponsorblock: None,
                max_height: 720,
                codec: cattube_core::player::Codec::Avc,
                hdr: false,
                sub_langs: String::new(),
                subs_on: false,
                hl: "en".into(),
                gl: "US".into(),
                start: 0.0,
                queue: Vec::new(),
                on_hide: None,
                on_video: None,
            };
            let cur = yt::Tile {
                id: "WhWc3b3KhnY".into(),
                title: "Live Stream".into(),
                ..Default::default()
            };
            change_quality(&mut conn, &s, &cur, 720, 125.5, live);
            drop(conn);
            server.join().unwrap()
        };
        assert!(run_case(false).starts_with("start=125.500,force-media-title="));
        let live_opts = run_case(true);
        assert!(!live_opts.contains("start="), "{live_opts}");
        assert!(live_opts.starts_with("force-media-title="), "{live_opts}");
    }

    #[test]
    fn ureq_image_fetch_downloads_caches_and_decodes_in_memory() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let root = std::env::temp_dir().join(format!(
            "cattube-img-http-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut jpeg = Vec::new();
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([12, 34, 56]));
        img.write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = jpeg.clone();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(&body).unwrap();
        });
        let url = format!("http://{addr}/thumb.jpg");
        let got = fetch_missing_image_bytes(&root, std::slice::from_ref(&url), true);
        server.join().unwrap();
        assert_eq!(got.len(), 1);
        let bytes = got[0].1.as_ref().expect("downloaded bytes");
        assert_eq!(bytes, &jpeg);
        assert!(cached_image_path(&root, &url).is_some());
        assert!(crate::images::decode_bytes(bytes, 320).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_image_cache_evicts_oldest_files_and_stale_parts() {
        let root = std::env::temp_dir().join(format!(
            "cattube-cache-prune-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let img = root.join("images");
        std::fs::create_dir_all(&img).unwrap();
        let write_sleep = |name: &str, size: usize| {
            let p = img.join(name);
            std::fs::write(&p, vec![b'x'; size]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
            p
        };
        let old1 = write_sleep("01.jpg", 100);
        let old2 = write_sleep("02.jpg", 100);
        let new1 = write_sleep("03.jpg", 100);
        let new2 = write_sleep("04.jpg", 100);
        let stale_part = write_sleep("abandoned.part", 50);

        // Max 2 files and 250 bytes, and prune any .part immediately.
        prune_image_cache_with_age(&root, 250, 2, Duration::ZERO);
        assert!(!old1.exists());
        assert!(!old2.exists());
        assert!(!stale_part.exists());
        assert!(new1.exists());
        assert!(new2.exists());

        // Byte cap below 200 evicts the next oldest image too.
        prune_image_cache_with_age(&root, 150, 10, Duration::from_secs(3600));
        assert!(!new1.exists());
        assert!(new2.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fetch_missing_image_bytes_uses_cached_entries_and_rejects_bad_urls() {
        let root = std::env::temp_dir().join(format!(
            "cattube-img-batch-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let url = "https://i.ytimg.com/vi/WhWc3b3KhnY/hqdefault.jpg";
        let cached = image_path(&root, url);
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        let img = image::RgbImage::from_pixel(16, 9, image::Rgb([30, 60, 90]));
        img.save_with_format(&cached, image::ImageFormat::Jpeg)
            .unwrap();

        let res = fetch_missing_image_bytes(
            &root,
            &[url.to_string(), "javascript:alert(1)".to_string()],
            true,
        );
        assert_eq!(res.len(), 2);
        assert!(res[0].1.as_ref().is_some_and(|b| !b.is_empty()));
        assert!(res[1].1.is_none());
        // No leftover .part files.
        let parts: Vec<_> = std::fs::read_dir(root.join("images"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "part"))
            .collect();
        assert!(parts.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ytdl_stream_protocol_reads_frames_and_falls_back_on_early_eof() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let req = build_ytdl_stream_request(&["-J".into(), "a\"b".into()], "/tmp/w");
        assert_eq!(
            req,
            "{\"mode\":\"stream\",\"args\":[\"-J\",\"a\\\"b\"],\"cwd\":\"/tmp/w\"}\n"
        );

        let (mut a, mut b) = UnixStream::pair().unwrap();
        let frame = |tag: u8, payload: &[u8]| -> Vec<u8> {
            let mut v = Vec::with_capacity(5 + payload.len());
            v.push(tag);
            v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            v.extend_from_slice(payload);
            v
        };
        let writer = std::thread::spawn(move || {
            b.write_all(&frame(1, b"hello ")).unwrap();
            b.write_all(&frame(2, b"warn\n")).unwrap();
            b.write_all(&frame(1, b"world")).unwrap();
            b.write_all(&frame(3, &42i32.to_be_bytes())).unwrap();
        });
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_ytdl_stream(&mut a, &mut out, &mut err).unwrap();
        writer.join().unwrap();
        assert_eq!(code, 42);
        assert_eq!(out, b"hello world");
        assert_eq!(err, b"warn\n");

        // Closing immediately before any frame asks caller to fall back.
        let (mut a2, b2) = UnixStream::pair().unwrap();
        drop(b2);
        let (mut out2, mut err2) = (Vec::new(), Vec::new());
        assert_eq!(
            run_ytdl_stream(&mut a2, &mut out2, &mut err2),
            Err(StreamEarlyError::Fallback)
        );

        // Closing mid-stream after receiving a frame is an error, not fallback.
        let (mut a3, mut b3) = UnixStream::pair().unwrap();
        b3.write_all(&frame(1, b"partial")).unwrap();
        drop(b3);
        assert_eq!(
            run_ytdl_stream(&mut a3, &mut out2, &mut err2),
            Err(StreamEarlyError::BrokenPipe)
        );
    }

    #[test]
    fn ytdl_server_stops_cleanly_on_stdin_eof_and_cleans_socket() {
        let root = PathBuf::from(format!("/tmp/ct-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let sock = root.join("srv.sock");
        let marker = root.join("clean");
        let py = concat!(
            "import os,select,socket,sys\n",
            "s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)\n",
            "s.bind(sys.argv[1]); s.listen(1)\n",
            "while True:\n",
            "  r,_,_=select.select([0,s],[],[],5)\n",
            "  if 0 in r and not os.read(0,64): break\n",
            "open(sys.argv[2],'w').write('ok')\n",
            "os.unlink(sys.argv[1])\n",
        );
        let mut child = std::process::Command::new("python3")
            .args(["-c", py, &sock.to_string_lossy(), &marker.to_string_lossy()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let srv = YtdlServer {
            child: Some(child),
            stdin,
            socket: sock.clone(),
        };
        let t0 = Instant::now();
        while !sock.exists() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sock.exists());
        srv.stop();
        assert!(marker.is_file());
        assert!(!sock.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resolve_via_socket_parses_stream_and_reports_errors() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let sock = PathBuf::from(format!("/tmp/ct-res-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let server = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req = mpv::parse_json(line.trim()).unwrap();
                assert_eq!(req.get("mode").and_then(mpv::Json::as_str), Some("resolve"));
                if i == 0 {
                    assert_eq!(
                        req.get("video_id").and_then(mpv::Json::as_str),
                        Some("WhWc3b3KhnY")
                    );
                    assert_eq!(req.get("sub_langs").and_then(mpv::Json::as_str), Some("en"));
                    writeln!(
                        conn,
                        r#"{{"ok":true,"stream":{{"video_id":"WhWc3b3KhnY","title":"Spring","is_live":false,"duration":120.0,"user_agent":"UA","headers":{{}},"videos":[{{"url":"https://cdn.example/v.mp4","height":720,"fps":30,"vcodec":"avc1.64001f","acodec":"none","hdr":false,"protocol":"https","tbr":1800,"format_id":"136"}}],"audios":[{{"url":"https://cdn.example/a.webm","acodec":"opus","abr":128,"language":"en","title":"English","is_default":true,"protocol":"https"}}],"subtitles":[],"chapters":[]}}}}"#
                    )
                    .unwrap();
                } else {
                    writeln!(conn, r#"{{"ok":false,"error":"blocked"}}"#).unwrap();
                }
            }
        });

        let ok = resolve_via_socket(&sock, "WhWc3b3KhnY", "en", false).unwrap();
        assert_eq!(ok.video_id, "WhWc3b3KhnY");
        assert_eq!(ok.videos.len(), 1);
        assert_eq!(ok.audios.len(), 1);

        let err = resolve_via_socket(&sock, "bad", "en", false).unwrap_err();
        assert_eq!(err, "blocked");

        server.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }

    #[test]
    fn change_quality_direct_sends_edl_and_ytdl_no() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let (a, mut b) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut reader = BufReader::new(b.try_clone().unwrap());
            let mut cmds = Vec::new();
            while {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap_or(0) > 0 && {
                    let req = mpv::parse_json(line.trim()).unwrap();
                    let id = req.get("request_id").unwrap().as_f64().unwrap() as u64;
                    let cmd: Vec<String> = req
                        .get("command")
                        .unwrap()
                        .as_arr()
                        .unwrap()
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    cmds.push(cmd);
                    writeln!(b, r#"{{"error":"success","data":null,"request_id":{id}}}"#).is_ok()
                }
            } {}
            cmds
        });

        let mut conn = mpv::IpcConn::from_stream(a).unwrap();
        let s = Session {
            low_power: true,
            ctx: String::new(),
            cache: PathBuf::new(),
            autoplay: crate::prefs::Autoplay::Off,
            sponsorblock: None,
            max_height: 720,
            codec: cattube_core::player::Codec::Avc,
            hdr: false,
            sub_langs: String::new(),
            subs_on: false,
            hl: "en".into(),
            gl: "US".into(),
            start: 0.0,
            queue: Vec::new(),
            on_hide: None,
            on_video: None,
        };
        let sel = stream::SelectedPlayback {
            video_url: "https://cdn.example/v.mp4".into(),
            audio_url: Some("https://cdn.example/a.webm".into()),
            extra_audios: Vec::new(),
            is_live: false,
            height: 720,
            available_at: None,
            user_agent: "UA/1.0".into(),
            headers: Vec::new(),
        };

        change_quality_direct(&mut conn, &s, "Direct Quality", &sel, 720, 42.5, None);
        drop(conn);
        let cmds = server.join().unwrap();

        assert!(
            cmds.iter()
                .any(|c| c.first().map(String::as_str) == Some("set_property")
                    && c.get(1).map(String::as_str) == Some("ytdl-format"))
        );
        assert!(
            cmds.iter()
                .any(|c| c.first().map(String::as_str) == Some("set_property")
                    && c.get(1).map(String::as_str) == Some("user-data/cattube/loaded")
                    && c.get(2).map(String::as_str) == Some(""))
        );
        let load = cmds
            .iter()
            .find(|c| c.first().map(String::as_str) == Some("loadfile"))
            .unwrap();
        assert!(load[1].starts_with("edl://"));
        assert!(load[1].contains("https://cdn.example/v.mp4"));
        assert!(load[1].contains("https://cdn.example/a.webm"));
        let opts = load.last().unwrap();
        assert!(!opts.contains("ytdl"));
        assert!(opts.contains("start=42.500"));
        assert!(
            cmds.iter()
                .any(|c| c.first().map(String::as_str) == Some("show-text")
                    && c.get(1).is_some_and(|t| t == "Quality: 720p"))
        );
    }

    #[test]
    fn load_resolved_or_fallback_reverts_to_ytdl_hook_when_resolve_fails() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let (a, mut b) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut reader = BufReader::new(b.try_clone().unwrap());
            let mut cmds = Vec::new();
            while {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap_or(0) > 0
                    && {
                        let req = mpv::parse_json(line.trim()).unwrap();
                        let id = req.get("request_id").unwrap().as_f64().unwrap() as u64;
                        let cmd: Vec<String> = req
                            .get("command")
                            .unwrap()
                            .as_arr()
                            .unwrap()
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                        let reply = if cmd.first().map(String::as_str) == Some("get_property") {
                            match cmd.get(1).map(String::as_str) {
                                Some("user-data/cattube/loaded") => {
                                    format!(
                                        r#"{{"error":"success","data":"WhWc3b3KhnY","request_id":{id}}}"#
                                    )
                                }
                                Some("time-pos") => {
                                    format!(r#"{{"error":"success","data":1.5,"request_id":{id}}}"#)
                                }
                                Some("eof-reached") => {
                                    format!(
                                        r#"{{"error":"success","data":false,"request_id":{id}}}"#
                                    )
                                }
                                _ => format!(
                                    r#"{{"error":"success","data":null,"request_id":{id}}}"#
                                ),
                            }
                        } else {
                            format!(r#"{{"error":"success","data":null,"request_id":{id}}}"#)
                        };
                        cmds.push(cmd);
                        writeln!(b, "{reply}").is_ok()
                    }
            } {}
            cmds
        });

        let child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let player = PlayerHandle::new(child);
        let mut conn = mpv::IpcConn::from_stream(a).unwrap();
        let s = Session {
            low_power: false,
            ctx: String::new(),
            cache: PathBuf::new(),
            autoplay: crate::prefs::Autoplay::Off,
            sponsorblock: None,
            max_height: 1080,
            codec: cattube_core::player::Codec::Vp9,
            hdr: false,
            sub_langs: "en".into(),
            subs_on: true,
            hl: "en".into(),
            gl: "US".into(),
            start: 10.0,
            queue: Vec::new(),
            on_hide: None,
            on_video: None,
        };
        let cur = yt::Tile {
            id: "WhWc3b3KhnY".into(),
            title: "Fallback Test".into(),
            ..Default::default()
        };
        let mut cf = ChapterFile(None);

        let res = load_resolved_or_fallback(
            &mut conn,
            &player,
            &s,
            LoadTarget {
                tile: &cur,
                height: 1080,
                start: 10.0,
            },
            Some(Err("boom".into())),
            &mut cf,
        );
        drop(conn);
        player.stop_and_reap();
        let cmds = server.join().unwrap();

        assert!(matches!(res, Ok(None)));
        assert!(
            cmds.iter()
                .any(|c| c.as_slice() == ["set_property", "ytdl", "yes"])
        );
        let idle_no = cmds
            .iter()
            .position(|c| c.as_slice() == ["set_property", "idle", "no"])
            .unwrap();
        let load_at = cmds
            .iter()
            .position(|c| c.first().map(String::as_str) == Some("loadfile"))
            .unwrap();
        assert_eq!(
            cmds[load_at][1],
            "https://www.youtube.com/watch?v=WhWc3b3KhnY"
        );
        // idle=no before the loadfile made the idle mpv quit at once
        assert!(load_at < idle_no, "{cmds:?}");
    }

    #[test]
    fn probe_offset_is_the_middle_of_the_stream() {
        assert_eq!(
            probe_offset(
                "https://r1.googlevideo.com/videoplayback?expire=1&itag=136&clen=15458041&dur=220.8"
            ),
            7729020
        );
        assert_eq!(
            probe_offset("https://r1.googlevideo.com/videoplayback?clen=9"),
            4
        );
        assert_eq!(
            probe_offset("https://r1.googlevideo.com/videoplayback?itag=136"),
            0
        );
        assert_eq!(
            probe_offset("https://r1.googlevideo.com/videoplayback?clen=x"),
            0
        );
        assert_eq!(
            probe_offset("https://r1.googlevideo.com/videoplayback?xclen=8"),
            0
        );
    }

    #[test]
    fn fastpath_circuit_opens_after_threshold_and_resets_after_cooldown_or_success() {
        let mut c = FastPathCircuit::default();
        let t0 = Instant::now();
        assert!(c.allow_at(t0));
        c.record_failure_at(t0);
        assert!(c.allow_at(t0));
        c.record_failure_at(t0);
        assert!(c.allow_at(t0));
        // 3rd consecutive failure opens the circuit for FASTPATH_COOLDOWN (30 min).
        c.record_failure_at(t0);
        assert!(!c.allow_at(t0 + Duration::from_secs(60)));
        assert!(!c.allow_at(t0 + FASTPATH_COOLDOWN - Duration::from_secs(1)));
        // After cooldown elapses, fast-path is allowed again.
        assert!(c.allow_at(t0 + FASTPATH_COOLDOWN));
        // Success resets failure counter so 1 failure does not immediately re-open.
        c.record_success();
        c.record_failure_at(t0 + FASTPATH_COOLDOWN);
        assert!(c.allow_at(t0 + FASTPATH_COOLDOWN));
    }

    #[test]
    fn probe_stream_url_checks_range_and_status_codes() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for code in ["206 Partial Content", "200 OK", "403 Forbidden"] {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(req.contains("range: bytes=0-0"), "{req}");
                assert!(req.contains("user-agent: custom-probe/1.0"), "{req}");
                let resp =
                    format!("HTTP/1.1 {code}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx");
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout_read(Duration::from_secs(2))
            .build();
        let url = format!("http://{addr}/videoplayback");
        assert!(probe_stream_url_with(&agent, &url, "Custom-Probe/1.0"));
        assert!(probe_stream_url_with(&agent, &url, "Custom-Probe/1.0"));
        assert!(!probe_stream_url_with(&agent, &url, "Custom-Probe/1.0"));
        server.join().unwrap();
    }
}
