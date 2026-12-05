//! CatTube's screens and navigation (a pure state machine, like the
//! shell's): input goes to [`Tube::handle`], which returns [`Effect`]s the
//! app performs (requests, playback) and feeds back with the `on_*`
//! methods. Drawing lives in the app's `ui/tube.rs`.
//!
//! ```text
//! Browse     tabs: Home · Subscriptions · Favorites · History · Search,
//!            rows of tiles under them (Up from the first row: the tabs,
//!            then the Settings button)
//! Page       a channel or a playlist, rows of tiles (Up from a channel's
//!            first row: its Subscribe button)
//! Search     keyboard and suggestions, then result rows
//! Menu       a video's options: Play, Start over, Add to favorites, Go to
//!            channel, Subscribe
//! Settings   quality, playback, SponsorBlock, about
//! ```

use crate::input::Action;
use crate::library::{self, Channel, Library};
use crate::osk::{Edge, Osk, OskEvent};
use crate::scan::Scan;
use crate::youtube::{Details, Kind, Page, Shelf, Tile, feeds};

/// The tabs, in order. CatTubeLite has no YouTube sign-in: Home shows
/// YouTube's signed-out picks; Subscriptions, Favorites and History are
/// kept on this TV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Home,
    Subscriptions,
    Favorites,
    History,
    Search,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Section::Home,
        Section::Subscriptions,
        Section::Favorites,
        Section::History,
        Section::Search,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Subscriptions => "Subscriptions",
            Self::Favorites => "Favorites",
            Self::History => "History",
            Self::Search => "Search",
        }
    }

    pub fn browse_id(self) -> Option<&'static str> {
        match self {
            Self::Home => Some(feeds::HOME),
            Self::Subscriptions => Some(feeds::SUBSCRIPTIONS),
            Self::Favorites => Some(feeds::FAVORITES),
            Self::History => Some(feeds::HISTORY),
            Self::Search => None,
        }
    }
}

/// What the video menu offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Play,
    StartOver,
    /// A channel's or a playlist's page.
    Open,
    /// Add to the favourites (`true`: it is one; take it out).
    Favorite(bool),
    Channel,
    /// Subscribe to the channel (`true`: subscribed; unsubscribe).
    Subscribe(bool),
}

impl MenuItem {
    pub fn label(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::StartOver => "Start over",
            Self::Open => "Open",
            Self::Favorite(false) => "Add to favorites",
            Self::Favorite(true) => "Remove from favorites",
            Self::Channel => "Go to channel",
            Self::Subscribe(false) => "Subscribe",
            Self::Subscribe(true) => "Unsubscribe",
        }
    }
}

/// The menu's entries for a tile: a video (resumable or not, a favourite
/// or not), a channel or a playlist. `subscribed`: to the tile's channel.
pub fn menu_items(tile: &Tile, resumable: bool, favorite: bool, subscribed: bool) -> Vec<MenuItem> {
    match tile.kind {
        Kind::Channel => vec![MenuItem::Open, MenuItem::Subscribe(subscribed)],
        Kind::Playlist => vec![MenuItem::Open, MenuItem::Channel],
        _ => {
            let mut v = vec![MenuItem::Play];
            if resumable {
                v.push(MenuItem::StartOver);
            }
            v.extend([
                MenuItem::Favorite(favorite),
                MenuItem::Channel,
                MenuItem::Subscribe(subscribed),
            ]);
            v
        }
    }
}

/// The channel a menu is about: the tile itself, or the video's channel
/// (from its details once they come, else from the tile).
pub fn menu_channel(tile: &Tile, details: &Scan<Details>) -> Channel {
    if tile.kind == Kind::Channel {
        return Channel {
            id: tile.id.clone(),
            name: tile.title.clone(),
            avatar: tile.thumb.clone(),
        };
    }
    let d = details.items().first();
    let pick =
        |from: Option<&String>, or: &String| from.filter(|s| !s.is_empty()).unwrap_or(or).clone();
    Channel {
        id: pick(d.map(|d| &d.channel_id), &tile.channel_id),
        name: pick(d.map(|d| &d.channel), &tile.byline),
        avatar: d.map(|d| d.channel_thumb.clone()).unwrap_or_default(),
    }
}

/// Settings rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingRow {
    Quality,
    Codec,
    Hdr,
    Subtitles,
    SubtitleLanguage,
    Language,
    Autoplay,
    Buffer,
    /// The country recommendations are for.
    Region,
    SponsorBlock,
    /// One SponsorBlock category (index into `community::CATEGORIES`).
    Category(usize),
    /// Decoder, dropped frames and memory over the video.
    PlayerStats,
    UpdateYtDlp,
}

/// Settings are shown by group: the groups in a list on the left, the
/// focused group's rows on the right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingGroup {
    Video,
    Playback,
    SponsorBlock,
    About,
}

impl SettingGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Playback => "Playback",
            Self::SponsorBlock => "SponsorBlock",
            Self::About => "About",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Video => "display",
            Self::Playback => "play",
            Self::SponsorBlock => "check",
            Self::About => "download",
        }
    }
}

pub fn group_of(row: SettingRow) -> SettingGroup {
    match row {
        SettingRow::Quality | SettingRow::Codec | SettingRow::Hdr => SettingGroup::Video,
        SettingRow::Subtitles
        | SettingRow::SubtitleLanguage
        | SettingRow::Language
        | SettingRow::Autoplay
        | SettingRow::Buffer
        | SettingRow::Region => SettingGroup::Playback,
        SettingRow::SponsorBlock | SettingRow::Category(_) => SettingGroup::SponsorBlock,
        SettingRow::PlayerStats | SettingRow::UpdateYtDlp => SettingGroup::About,
    }
}

/// The groups in order, each with the range of its rows in `rows`.
pub fn setting_groups(rows: &[SettingRow]) -> Vec<(SettingGroup, std::ops::Range<usize>)> {
    let mut out: Vec<(SettingGroup, std::ops::Range<usize>)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let g = group_of(*r);
        match out.last_mut() {
            Some((last, range)) if *last == g => range.end = i + 1,
            _ => out.push((g, i..i + 1)),
        }
    }
    out
}

pub fn setting_rows(sponsorblock: bool) -> Vec<SettingRow> {
    let mut v = vec![
        SettingRow::Quality,
        SettingRow::Codec,
        SettingRow::Hdr,
        SettingRow::Subtitles,
        SettingRow::SubtitleLanguage,
        SettingRow::Autoplay,
        SettingRow::Buffer,
        SettingRow::Region,
        SettingRow::Language,
        SettingRow::SponsorBlock,
    ];
    if sponsorblock {
        v.extend((0..crate::community::CATEGORIES.len()).map(SettingRow::Category));
    }
    v.push(SettingRow::PlayerStats);
    v.push(SettingRow::UpdateYtDlp);
    v
}

#[derive(Debug, Clone)]
pub enum Screen {
    Browse,
    /// A channel or playlist (browse id `UC…` / `VL…`).
    Page {
        browse_id: String,
        page: Scan<Page>,
        row: usize,
        cols: Vec<usize>,
        /// A channel's Subscribe button has focus (above the rows).
        top: bool,
    },
    Search {
        osk: Box<Osk>,
        suggestions: Vec<String>,
        /// Focus in the suggestion list (`None`: the keyboard).
        suggestion: Option<usize>,
        /// The results as they are shown ([`search_layout`]).
        results: Scan<Page>,
        /// Every result so far, in YouTube's order (more are added as
        /// you scroll down), and the token for the next ones.
        found: Vec<Tile>,
        more: Option<String>,
        /// More results are on their way.
        loading_more: bool,
        /// Results have focus (the keyboard is put away).
        in_results: bool,
        row: usize,
        cols: Vec<usize>,
    },
    Menu {
        tile: Tile,
        details: Scan<Details>,
        index: usize,
    },
    Settings {
        /// The focused row (in `setting_rows`); its group is the one shown.
        index: usize,
        /// Focus is on the list of groups (else on the group's rows).
        groups: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Load(String),
    /// More rows of a page.
    LoadMore {
        browse_id: String,
        token: String,
    },
    Search(String),
    /// The next results of the search on screen.
    SearchMore(String),
    Suggest(String),
    Details(String),
    Play {
        tile: Box<Tile>,
        from_start: bool,
    },
    /// A setting row changed by `delta` (−1, +1; OK = +1).
    Setting(SettingRow, i32),
    Close,
    Toast(String),
    /// Back to the video playing behind (the Now playing bar).
    ShowPlayer,
    /// The favourites changed: write `Tube::library`'s list.
    SaveFavorites,
    /// The subscriptions changed: write `Tube::library`'s list.
    SaveSubscriptions,
}

/// What the app knows that the screens need.
#[derive(Debug, Clone, Copy, Default)]
pub struct Ctx {
    pub sponsorblock: bool,
    /// A video plays behind CatTube's list (Back in the player hid it).
    pub playing: bool,
}

#[derive(Debug, Clone)]
pub struct Tube {
    pub stack: Vec<Screen>,
    pub section: Section,
    /// Each tab's page (by browse id).
    pub pages: std::collections::HashMap<String, Scan<Page>>,
    /// Browse focus: row and each row's column; or the tab bar.
    pub row: usize,
    pub cols: Vec<usize>,
    pub header: bool,
    /// Which pill has focus in the header: a tab, or `ALL.len()` = Settings.
    pub header_index: usize,
    /// The Now playing bar has focus (only while `Ctx::playing`).
    pub now_playing: bool,
    pub error: Option<String>,
    /// What was searched lately, newest first: shown in Search while the
    /// box is empty.
    pub recent: Vec<String>,
    /// Favourite videos and channels subscribed to (kept on this TV).
    pub library: Library,
}

/// How many recent searches are kept.
pub const RECENT_SEARCHES: usize = 20;

impl Tube {
    /// A search was made: it goes to the top of the recent ones.
    pub fn remember_search(&mut self, q: &str) {
        let q = q.trim();
        if q.is_empty() {
            return;
        }
        self.recent.retain(|r| !r.eq_ignore_ascii_case(q));
        self.recent.insert(0, q.to_string());
        self.recent.truncate(RECENT_SEARCHES);
    }

    pub fn open() -> (Self, Vec<Effect>) {
        let mut t = Tube {
            stack: vec![Screen::Browse],
            section: Section::Home,
            pages: Default::default(),
            row: 0,
            cols: Vec::new(),
            header: false,
            header_index: 0,
            now_playing: false,
            error: None,
            recent: Vec::new(),
            library: Library::default(),
        };
        let eff = t.select(Section::Home);
        (t, eff)
    }

    pub fn screen(&self) -> Option<&Screen> {
        self.stack.last()
    }

    /// Typing goes to a keyboard.
    pub fn text_mode(&self) -> bool {
        !self.now_playing
            && matches!(
                self.stack.last(),
                Some(Screen::Search {
                    in_results: false,
                    suggestion: None,
                    ..
                })
            )
    }

    /// The page the Browse screen shows.
    pub fn current(&self) -> Option<&Scan<Page>> {
        self.section.browse_id().and_then(|b| self.pages.get(b))
    }

    fn select(&mut self, s: Section) -> Vec<Effect> {
        self.section = s;
        self.row = 0;
        self.cols.clear();
        self.error = None;
        if s == Section::Search {
            // The keyboard has focus, not the top bar.
            self.header = false;
            self.stack.push(search_screen());
            if let Some(Screen::Search { suggestions, .. }) = self.stack.last_mut() {
                *suggestions = self.recent.clone();
            }
            return vec![];
        }
        let id = s.browse_id().unwrap_or_default().to_string();
        // Favorites are all here; Subscriptions without channels too.
        if s == Section::Favorites {
            let page = library::favorites_page(&self.library.favorites);
            self.pages.insert(id, Scan::Done(vec![page]));
            return vec![];
        }
        if s == Section::Subscriptions && self.library.channels.is_empty() {
            let page = library::subscriptions_page(&[], &Default::default(), 0, &NO_WORDS);
            self.pages.insert(id, Scan::Done(vec![page]));
            return vec![];
        }
        match self.pages.get(&id) {
            Some(Scan::Done(_)) | Some(Scan::Busy) => vec![],
            _ => {
                self.pages.insert(id.clone(), Scan::Busy);
                vec![Effect::Load(id)]
            }
        }
    }

    /// Reload the current tab (after playback, after a setting changed).
    pub fn reload(&mut self) -> Vec<Effect> {
        if let Some(id) = self.section.browse_id() {
            self.pages.remove(id);
        }
        let s = self.section;
        if s == Section::Search {
            return vec![];
        }
        self.select(s)
    }

    /// Forget every tab (the language or the region changed).
    pub fn reset(&mut self) -> Vec<Effect> {
        self.pages.clear();
        self.stack.truncate(1);
        let s = self.section;
        self.select(if s == Section::Search {
            Section::Home
        } else {
            s
        })
    }

    /// The Browse tab on screen has rows of videos.
    fn has_rows(&self) -> bool {
        self.current()
            .and_then(|p| p.items().first())
            .is_some_and(|p| !p.shelves.is_empty())
    }

    fn back(&mut self) -> Vec<Effect> {
        if self.stack.len() > 1 {
            self.stack.pop();
            self.error = None;
            if matches!(self.stack.last(), Some(Screen::Browse)) && self.section == Section::Search
            {
                self.section = Section::Home;
            }
            // Back on a tab left without videos (emptied meanwhile): the tabs.
            if matches!(self.stack.last(), Some(Screen::Browse))
                && !self.now_playing
                && matches!(self.current(), Some(Scan::Done(_)))
                && !self.has_rows()
            {
                self.header = true;
            }
            return vec![];
        }
        if self.header {
            return vec![Effect::Close];
        }
        // Back on a row: up to the tabs first, then out.
        self.header = true;
        self.header_index = Section::ALL
            .iter()
            .position(|s| *s == self.section)
            .unwrap_or(0);
        vec![]
    }

    /// Open a tile: videos play, channels and playlists open their page.
    fn open_tile(&mut self, tile: Tile) -> Vec<Effect> {
        if tile.playable() {
            return vec![Effect::Play {
                tile: Box::new(tile),
                from_start: false,
            }];
        }
        match tile.browse_id() {
            Some(id) => self.open_page(id),
            None => vec![],
        }
    }

    pub fn open_page(&mut self, browse_id: String) -> Vec<Effect> {
        self.stack.push(Screen::Page {
            browse_id: browse_id.clone(),
            page: Scan::Busy,
            row: 0,
            cols: Vec::new(),
            top: false,
        });
        vec![Effect::Load(browse_id)]
    }

    /// The Favorites tab again (a favourite was added or taken out),
    /// keeping the selected video.
    pub fn refresh_favorites(&mut self) {
        if self.pages.contains_key(feeds::FAVORITES) {
            let page = library::favorites_page(&self.library.favorites);
            self.replace_page(feeds::FAVORITES, Ok(page));
        }
    }

    /// Subscribe to a channel, or unsubscribe.
    fn toggle_subscription(&mut self, channel: Channel) -> Vec<Effect> {
        if !library::is_channel_id(&channel.id) {
            return vec![Effect::Toast("No channel for this one".into())];
        }
        let on = self.library.toggle_subscription(&channel);
        let mut v = vec![
            Effect::Toast(
                if on {
                    "Subscribed to the channel"
                } else {
                    "Unsubscribed from the channel"
                }
                .into(),
            ),
            Effect::SaveSubscriptions,
        ];
        v.extend(self.subscriptions_changed());
        v
    }

    /// The channels changed: the Subscriptions tab, once loaded, is built
    /// again (it stays on screen meanwhile, unless it was empty).
    pub fn subscriptions_changed(&mut self) -> Vec<Effect> {
        let id = feeds::SUBSCRIPTIONS;
        let Some(scan) = self.pages.get(id) else {
            return vec![];
        };
        if self.library.channels.is_empty() {
            let page = library::subscriptions_page(&[], &Default::default(), 0, &NO_WORDS);
            self.replace_page(id, Ok(page));
            return vec![];
        }
        let shown = scan.items().first().is_some_and(|p| !p.shelves.is_empty());
        if !shown {
            self.pages.insert(id.to_string(), Scan::Busy);
        }
        vec![Effect::Load(id.to_string())]
    }

    fn open_menu(&mut self, tile: Tile) -> Vec<Effect> {
        let id = tile.id.clone();
        let playable = tile.playable();
        self.stack.push(Screen::Menu {
            tile,
            details: if playable { Scan::Busy } else { Scan::Idle },
            index: 0,
        });
        if playable {
            vec![Effect::Details(id)]
        } else {
            vec![]
        }
    }

    pub fn handle(
        &mut self,
        action: Action,
        ctx: Ctx,
        resumable: &dyn Fn(&str) -> bool,
    ) -> Vec<Effect> {
        // The pinned player strip owns focus until Up returns to browsing.
        if self.now_playing {
            if !ctx.playing {
                self.now_playing = false;
            } else {
                match action {
                    Action::Ok | Action::OkLong | Action::Back => return vec![Effect::ShowPlayer],
                    Action::Up => {
                        self.now_playing = false;
                        self.header =
                            matches!(self.screen(), Some(Screen::Browse)) && !self.has_rows();
                    }
                    _ => {}
                }
                return vec![];
            }
        }
        if ctx.playing {
            let bottom = match self.screen() {
                Some(Screen::Browse) if !self.header => self
                    .current()
                    .and_then(|p| p.items().first())
                    .map(|p| (p, self.row)),
                Some(Screen::Page {
                    page,
                    row,
                    top: false,
                    ..
                }) => page.items().first().map(|p| (p, *row)),
                Some(Screen::Search {
                    results,
                    row,
                    in_results: true,
                    ..
                }) if !self.header => results.items().first().map(|p| (p, *row)),
                _ => None,
            }
            .is_some_and(|(p, row)| row + 1 >= p.shelves.len() && p.continuation.is_none());
            if (action == Action::Down && bottom)
                || (action == Action::Back && self.stack.len() == 1)
            {
                self.now_playing = true;
                self.header = false;
                return vec![];
            }
        }
        // The top bar over Search (Up from the search field).
        if self.header && matches!(self.stack.last(), Some(Screen::Search { .. })) {
            return self.handle_search_header(action, ctx);
        }
        let Some(screen) = self.stack.last_mut() else {
            return vec![Effect::Close];
        };
        match screen {
            Screen::Browse => self.handle_browse(action, ctx),
            Screen::Page {
                page,
                row,
                cols,
                browse_id,
                top,
            } => {
                let id = browse_id.clone();
                // A channel's Subscribe button: OK subscribes or
                // unsubscribes, Down goes back to the rows.
                if *top {
                    let loaded = page.items().first().cloned();
                    match action {
                        Action::Back => return self.back(),
                        Action::Down if loaded.as_ref().is_some_and(|p| !p.shelves.is_empty()) => {
                            *top = false
                        }
                        Action::Ok | Action::OkLong => {
                            if let Some(p) = loaded {
                                return self.toggle_subscription(Channel {
                                    id,
                                    name: p.title,
                                    avatar: p.avatar,
                                });
                            }
                        }
                        _ => {}
                    }
                    return vec![];
                }
                match action {
                    Action::Back => self.back(),
                    Action::Ok if matches!(page, Scan::Failed(_)) => {
                        *page = Scan::Busy;
                        vec![Effect::Load(id)]
                    }
                    a => {
                        let Some(p) = page.items().first() else {
                            return vec![];
                        };
                        match rows_move(p, row, cols, a) {
                            RowMove::Open(t) => self.open_tile(t),
                            RowMove::Menu(t) => self.open_menu(t),
                            RowMove::More(tok) => vec![Effect::LoadMore {
                                browse_id: id,
                                token: tok,
                            }],
                            RowMove::Up if library::is_channel_id(&id) => {
                                *top = true;
                                vec![]
                            }
                            RowMove::Up | RowMove::None => vec![],
                        }
                    }
                }
            }
            Screen::Search {
                osk,
                suggestions,
                suggestion,
                results,
                loading_more,
                in_results,
                row,
                cols,
                ..
            } => {
                if *in_results {
                    let Some(p) = results.items().first() else {
                        *in_results = false;
                        return vec![];
                    };
                    if action == Action::Back {
                        *in_results = false;
                        return vec![];
                    }
                    // Up and down the grid of videos, the column stays.
                    let from = (*row, cols.get(*row).copied().unwrap_or(0));
                    let mv = rows_move(p, row, cols, action);
                    let grid =
                        |r: usize| p.shelves.get(r).is_some_and(|sh| sh.title != CHANNELS_ROW);
                    if *row != from.0 && grid(*row) && grid(from.0) {
                        let len = p.shelves[*row].tiles.len();
                        cols[*row] = from.1.min(len.saturating_sub(1));
                    }
                    return match mv {
                        RowMove::Open(t) => self.open_tile(t),
                        RowMove::Menu(t) => self.open_menu(t),
                        RowMove::Up => {
                            if let Some(Screen::Search { in_results, .. }) = self.stack.last_mut() {
                                *in_results = false;
                            }
                            vec![]
                        }
                        RowMove::More(t) if !*loading_more => {
                            *loading_more = true;
                            vec![Effect::SearchMore(t)]
                        }
                        RowMove::More(_) | RowMove::None => vec![],
                    };
                }
                if let Some(i) = *suggestion {
                    match action {
                        Action::Up if i == 0 => *suggestion = None,
                        Action::Up => *suggestion = Some(i - 1),
                        Action::Down if i + 1 < suggestions.len() => *suggestion = Some(i + 1),
                        Action::Down
                            if results
                                .items()
                                .first()
                                .is_some_and(|p| !p.shelves.is_empty()) =>
                        {
                            *suggestion = None;
                            *in_results = true;
                        }
                        Action::Left | Action::Back => *suggestion = None,
                        Action::Ok | Action::OkLong => {
                            let Some(q) = suggestions.get(i).cloned() else {
                                *suggestion = None;
                                return vec![];
                            };
                            osk.set_text(&q);
                            *suggestion = None;
                            *results = Scan::Busy;
                            *row = 0;
                            cols.clear();
                            *loading_more = false;
                            return vec![Effect::Search(q)];
                        }
                        _ => {}
                    }
                    return vec![];
                }
                let before = osk.text().to_string();
                let edge = osk.handle(action);
                // Up from the search field: the top bar.
                if edge == OskEvent::Edge(Edge::Up) {
                    self.header = true;
                    self.header_index = search_tab();
                    return vec![];
                }
                // Right off the keyboard: the suggestions; Down off it:
                // the results.
                match edge {
                    OskEvent::Edge(Edge::Right) if !suggestions.is_empty() => {
                        *suggestion = Some(0);
                        return vec![];
                    }
                    OskEvent::Edge(Edge::Down)
                        if results
                            .items()
                            .first()
                            .is_some_and(|p| !p.shelves.is_empty()) =>
                    {
                        *in_results = true;
                        return vec![];
                    }
                    _ => {}
                }
                match edge {
                    OskEvent::Submitted => {
                        let q = osk.text().trim().to_string();
                        if q.is_empty() {
                            return vec![];
                        }
                        *results = Scan::Busy;
                        *row = 0;
                        cols.clear();
                        *loading_more = false;
                        vec![Effect::Search(q)]
                    }
                    OskEvent::Unhandled if action == Action::Back => self.back(),
                    _ => {
                        let now = osk.text().to_string();
                        if now != before && now.trim().len() >= 2 {
                            vec![Effect::Suggest(now)]
                        } else {
                            if now.trim().is_empty() {
                                *suggestions = self.recent.clone();
                            } else if now.trim().len() < 2 {
                                suggestions.clear();
                            }
                            vec![]
                        }
                    }
                }
            }
            Screen::Menu {
                tile,
                details,
                index,
            } => {
                let channel = menu_channel(tile, details);
                let items = menu_items(
                    tile,
                    resumable(&tile.id),
                    self.library.is_favorite(&tile.id),
                    self.library.is_subscribed(&channel.id),
                );
                match action {
                    Action::Back => self.back(),
                    Action::Up => {
                        *index = index.saturating_sub(1);
                        vec![]
                    }
                    Action::Down => {
                        *index = (*index + 1).min(items.len().saturating_sub(1));
                        vec![]
                    }
                    Action::Ok | Action::OkLong => {
                        let tile = tile.clone();
                        let item = items.get(*index).copied();
                        self.stack.pop();
                        match item {
                            Some(MenuItem::Play) => vec![Effect::Play {
                                tile: Box::new(tile),
                                from_start: false,
                            }],
                            Some(MenuItem::StartOver) => vec![Effect::Play {
                                tile: Box::new(tile),
                                from_start: true,
                            }],
                            Some(MenuItem::Open) => self.open_tile(tile),
                            Some(MenuItem::Favorite(_)) => {
                                // The channel's own name, not the card's
                                // line ("Chan • 72K watching").
                                let mut tile = tile;
                                if !channel.name.is_empty() {
                                    tile.byline = channel.name.clone();
                                }
                                if tile.channel_id.is_empty() {
                                    tile.channel_id = channel.id.clone();
                                }
                                let on = self.library.toggle_favorite(&tile);
                                self.refresh_favorites();
                                vec![
                                    Effect::Toast(
                                        if on {
                                            "Added to favorites"
                                        } else {
                                            "Removed from favorites"
                                        }
                                        .into(),
                                    ),
                                    Effect::SaveFavorites,
                                ]
                            }
                            Some(MenuItem::Channel) if !channel.id.is_empty() => {
                                self.open_page(channel.id)
                            }
                            Some(MenuItem::Channel) => {
                                vec![Effect::Toast("No channel for this one".into())]
                            }
                            Some(MenuItem::Subscribe(_)) => self.toggle_subscription(channel),
                            None => vec![],
                        }
                    }
                    _ => vec![],
                }
            }
            Screen::Settings { index, groups } => {
                let rows = setting_rows(ctx.sponsorblock);
                let row = rows.get(*index).copied();
                let all = setting_groups(&rows);
                let gi = all.iter().position(|(_, r)| r.contains(index)).unwrap_or(0);
                let range = all.get(gi).map_or(0..0, |(_, r)| r.clone());
                if *groups {
                    // The groups: Up / Down pick one (its first row),
                    // Right or OK go into it, Back leaves Settings.
                    match action {
                        Action::Up if gi > 0 => *index = all[gi - 1].1.start,
                        Action::Down if gi + 1 < all.len() => *index = all[gi + 1].1.start,
                        Action::Right | Action::Ok => *groups = false,
                        Action::Back => return self.back(),
                        _ => {}
                    }
                    return vec![];
                }
                // Back, or Left on a row that has no value to change: the
                // groups again.
                let to_groups = matches!(
                    (action, row),
                    (Action::Back, _)
                        | (
                            Action::Left,
                            Some(SettingRow::PlayerStats)
                                | Some(SettingRow::UpdateYtDlp)
                                | Some(SettingRow::Hdr)
                                | Some(SettingRow::Subtitles)
                                | Some(SettingRow::SponsorBlock)
                                | Some(SettingRow::Category(_))
                                | None,
                        )
                );
                if to_groups {
                    *groups = true;
                    return vec![];
                }
                match (action, row) {
                    (Action::Up, _) => {
                        if *index > range.start {
                            *index -= 1;
                        }
                        vec![]
                    }
                    (Action::Down, _) => {
                        if *index + 1 < range.end {
                            *index += 1;
                        }
                        vec![]
                    }
                    (Action::Ok, Some(r)) => vec![Effect::Setting(r, 1)],
                    (
                        Action::Right,
                        Some(
                            r @ (SettingRow::Quality
                            | SettingRow::Codec
                            | SettingRow::SubtitleLanguage
                            | SettingRow::Language
                            | SettingRow::Autoplay
                            | SettingRow::Buffer
                            | SettingRow::Region),
                        ),
                    ) => vec![Effect::Setting(r, 1)],
                    (Action::Left, Some(r)) => vec![Effect::Setting(r, -1)],
                    _ => vec![],
                }
            }
        }
    }

    /// The top bar while Search is open: Left / Right along it, Down (or
    /// Back) back to the search, OK on another tab leaves Search for it.
    fn handle_search_header(&mut self, action: Action, ctx: Ctx) -> Vec<Effect> {
        let n_tabs = Section::ALL.len();
        match action {
            Action::Left => self.header_index = self.header_index.saturating_sub(1),
            Action::Right => self.header_index = (self.header_index + 1).min(n_tabs),
            Action::Down | Action::Back => self.header = false,
            Action::Ok | Action::OkLong => {
                if self.header_index == search_tab() {
                    self.header = false;
                    return vec![];
                }
                // Leave Search; the Browse screen's top bar takes the OK.
                self.stack.pop();
                self.section = Section::Home;
                return self.handle_browse(Action::Ok, ctx);
            }
            _ => {}
        }
        vec![]
    }

    fn handle_browse(&mut self, action: Action, ctx: Ctx) -> Vec<Effect> {
        let n_tabs = Section::ALL.len();
        if self.header {
            match action {
                Action::Left => self.header_index = self.header_index.saturating_sub(1),
                Action::Right => self.header_index = (self.header_index + 1).min(n_tabs),
                Action::Down => {
                    if self.has_rows() {
                        self.header = false;
                    } else if ctx.playing {
                        self.header = false;
                        self.now_playing = true;
                    }
                }
                Action::Ok | Action::OkLong => {
                    if self.header_index == n_tabs {
                        self.stack.push(Screen::Settings {
                            index: 0,
                            groups: true,
                        });
                        return vec![];
                    }
                    let s = Section::ALL[self.header_index];
                    let eff = self.select(s);
                    if s != Section::Search {
                        self.header = !self
                            .current()
                            .and_then(|p| p.items().first())
                            .is_some_and(|p| !p.shelves.is_empty());
                    }
                    return eff;
                }
                // Back past the tabs: to the bar, not out of CatTube.
                Action::Back if ctx.playing && self.stack.len() == 1 => {
                    self.header = false;
                    self.now_playing = true;
                }
                Action::Back => return self.back(),
                _ => {}
            }
            return vec![];
        }
        let has_page = self.current().and_then(|p| p.items().first()).is_some();
        if !has_page {
            match action {
                Action::Up | Action::Back => self.header = true,
                Action::Ok if matches!(self.current(), Some(Scan::Failed(_))) => {
                    return self.reload();
                }
                _ => {}
            }
            return vec![];
        }
        if action == Action::Back {
            return self.back();
        }
        let id = self.section.browse_id().unwrap_or_default().to_string();
        let (mut row, mut cols) = (self.row, std::mem::take(&mut self.cols));
        let m = {
            let page = self
                .pages
                .get(&id)
                .and_then(|p| p.items().first())
                .expect("checked above");
            rows_move(page, &mut row, &mut cols, action)
        };
        self.row = row;
        self.cols = cols;
        match m {
            RowMove::Up => {
                self.header = true;
                self.header_index = Section::ALL
                    .iter()
                    .position(|s| *s == self.section)
                    .unwrap_or(0);
                vec![]
            }
            RowMove::Open(t) => self.open_tile(t),
            RowMove::Menu(t) => self.open_menu(t),
            RowMove::More(tok) => vec![Effect::LoadMore {
                browse_id: id,
                token: tok,
            }],
            RowMove::None => vec![],
        }
    }

    /// The tile with focus on the current screen.
    pub fn focused(&self) -> Option<Tile> {
        match self.stack.last()? {
            Screen::Browse if !self.header => {
                let p = self.current()?.items().first()?;
                tile_at(p, self.row, &self.cols)
            }
            Screen::Page {
                page, row, cols, ..
            } => tile_at(page.items().first()?, *row, cols),
            Screen::Search {
                results,
                in_results: true,
                row,
                cols,
                ..
            } => tile_at(results.items().first()?, *row, cols),
            Screen::Menu { tile, .. } => Some(tile.clone()),
            _ => None,
        }
    }

    // ------------------------------------------------------------ results

    /// A page (a tab's, or a channel's / playlist's) arrived.
    pub fn on_page(&mut self, browse_id: &str, result: Result<Page, String>) {
        let scan = match result {
            Ok(p) => Scan::Done(vec![p]),
            Err(e) => Scan::Failed(e),
        };
        let empty = scan.items().first().is_none_or(|p| p.shelves.is_empty());
        for s in &mut self.stack {
            if let Screen::Page {
                browse_id: b,
                page,
                top,
                ..
            } = s
                && b == browse_id
            {
                *page = scan.clone();
                // A channel without videos: its Subscribe button.
                if matches!(page, Scan::Done(_)) && empty && library::is_channel_id(b) {
                    *top = true;
                }
            }
        }
        if Section::ALL
            .iter()
            .any(|s| s.browse_id() == Some(browse_id))
        {
            self.pages.insert(browse_id.to_string(), scan);
            // Nothing to focus on the tab on screen: the tabs. (A tab
            // emptied under a channel's page waits for Back.)
            if self.section.browse_id() == Some(browse_id)
                && empty
                && !self.now_playing
                && matches!(self.stack.last(), Some(Screen::Browse))
            {
                self.header = true;
            }
        }
    }

    /// Background refreshes keep the selected video in place.
    pub fn replace_page(&mut self, browse_id: &str, result: Result<Page, String>) {
        let active = self.section.browse_id() == Some(browse_id);
        let selected = active
            .then(|| {
                self.current()
                    .and_then(|p| p.items().first())
                    .and_then(|p| tile_at(p, self.row, &self.cols))
            })
            .flatten()
            .map(|t| t.id);
        self.on_page(browse_id, result);
        if active && let Some(page) = self.current().and_then(|p| p.items().first()) {
            let found = selected.and_then(|id| {
                page.shelves.iter().enumerate().find_map(|(row, s)| {
                    s.tiles
                        .iter()
                        .position(|t| t.id == id)
                        .map(|col| (row, col))
                })
            });
            let row = found
                .map_or(self.row, |(r, _)| r)
                .min(page.shelves.len().saturating_sub(1));
            let col = found
                .map_or(self.cols.get(row).copied().unwrap_or(0), |(_, c)| c)
                .min(
                    page.shelves
                        .get(row)
                        .map_or(0, |s| s.tiles.len().saturating_sub(1)),
                );
            self.row = row;
            if self.cols.len() <= row {
                self.cols.resize(row + 1, 0);
            }
            self.cols[row] = col;
        }
    }

    /// More rows (or a longer row) for a page.
    pub fn on_more(&mut self, browse_id: &str, token: &str, more: Page) {
        let merge = |p: &mut Page| {
            // A row's own continuation grows that row; a page's adds rows.
            if let Some(sh) = p
                .shelves
                .iter_mut()
                .find(|s| s.continuation.as_deref() == Some(token))
            {
                for t in more.tiles() {
                    if !sh.tiles.iter().any(|x| x.id == t.id) {
                        sh.tiles.push(t);
                    }
                }
                sh.continuation = more
                    .continuation
                    .clone()
                    .or_else(|| more.shelves.first().and_then(|s| s.continuation.clone()));
            } else if p.continuation.as_deref() == Some(token) {
                if p.shelves.len() == 1 && more.shelves.iter().all(|s| s.title.is_empty()) {
                    let sh = &mut p.shelves[0];
                    for t in more.tiles() {
                        if !sh.tiles.iter().any(|x| x.id == t.id) {
                            sh.tiles.push(t);
                        }
                    }
                } else {
                    p.shelves.extend(more.shelves.clone());
                }
                p.continuation = more.continuation.clone();
            }
        };
        if let Some(Scan::Done(v)) = self.pages.get_mut(browse_id)
            && let Some(p) = v.first_mut()
        {
            merge(p);
        }
        for s in &mut self.stack {
            if let Screen::Page {
                browse_id: b,
                page: Scan::Done(v),
                ..
            } = s
                && b == browse_id
                && let Some(p) = v.first_mut()
            {
                merge(p);
            }
        }
    }

    pub fn on_search(&mut self, result: Result<Page, String>) {
        if let Some(Screen::Search {
            results,
            found,
            more,
            loading_more,
            in_results,
            row,
            cols,
            ..
        }) = self.stack.last_mut()
        {
            *loading_more = false;
            *row = 0;
            cols.clear();
            match result {
                Ok(p) => {
                    let (tiles, next) = search_results(&p);
                    *found = tiles;
                    *more = next;
                    let shown = search_layout(found, more.clone());
                    *in_results = !shown.shelves.is_empty();
                    *results = Scan::Done(vec![shown]);
                }
                Err(e) => {
                    found.clear();
                    *more = None;
                    *results = Scan::Failed(e);
                    *in_results = false;
                }
            }
        }
    }

    /// The next results arrived (scrolling down): added at the end.
    pub fn on_search_more(&mut self, result: Result<Page, String>) {
        if let Some(Screen::Search {
            results,
            found,
            more,
            loading_more,
            ..
        }) = self.stack.last_mut()
        {
            *loading_more = false;
            let Ok(p) = result else {
                return;
            };
            let (tiles, next) = search_results(&p);
            for t in tiles {
                if !found.iter().any(|f| f.id == t.id) {
                    found.push(t);
                }
            }
            *more = next;
            *results = Scan::Done(vec![search_layout(found, more.clone())]);
        }
    }

    pub fn on_suggestions(&mut self, query: &str, list: Vec<String>) {
        if let Some(Screen::Search {
            osk,
            suggestions,
            suggestion,
            ..
        }) = self.stack.last_mut()
            && osk.text() == query
        {
            *suggestions = list;
            if let Some(i) = *suggestion {
                *suggestion = if suggestions.is_empty() {
                    None
                } else {
                    Some(i.min(suggestions.len() - 1))
                };
            }
        }
    }

    pub fn on_details(&mut self, video_id: &str, result: Result<Details, String>) {
        for s in &mut self.stack {
            if let Screen::Menu { tile, details, .. } = s
                && tile.id == video_id
            {
                *details = match &result {
                    Ok(d) => Scan::Done(vec![d.clone()]),
                    Err(e) => Scan::Failed(e.clone()),
                };
            }
        }
    }
}

/// No words for the numbers: an empty Subscriptions tab has none.
const NO_WORDS: library::FeedWords<'static> = library::FeedWords {
    views: &|_| String::new(),
    ago: &|_| String::new(),
    latest: "",
};

/// Search's place in the top bar.
fn search_tab() -> usize {
    Section::ALL
        .iter()
        .position(|s| *s == Section::Search)
        .unwrap_or(0)
}

/// Search results show this many videos to a row.
pub const SEARCH_COLS: usize = 4;
/// The title of the channels row above the videos.
pub const CHANNELS_ROW: &str = "Channels";

/// The real results of a search reply, and the token for more: YouTube's
/// own results row only ("Search results for …"); the rows it adds
/// ("People also watched", "Shorts", "For you") and Shorts are left out.
pub fn search_results(p: &Page) -> (Vec<Tile>, Option<String>) {
    let main = p
        .shelves
        .iter()
        .find(|sh| sh.tiles.iter().any(|t| t.kind != Kind::Short))
        .or(p.shelves.first());
    let Some(main) = main else {
        return (Vec::new(), None);
    };
    let tiles = main
        .tiles
        .iter()
        .filter(|t| t.kind != Kind::Short)
        .cloned()
        .collect();
    (tiles, main.continuation.clone().or(p.continuation.clone()))
}

/// Results as rows: the channels first (one row), then the videos and
/// playlists [`SEARCH_COLS`] to a row. `more` is the page's continuation,
/// so scrolling to the last rows asks for the next results.
pub fn search_layout(found: &[Tile], more: Option<String>) -> Page {
    let (channels, videos): (Vec<Tile>, Vec<Tile>) =
        found.iter().cloned().partition(|t| t.kind == Kind::Channel);
    let mut shelves = Vec::new();
    if !channels.is_empty() {
        shelves.push(Shelf {
            title: CHANNELS_ROW.into(),
            tiles: channels,
            ..Shelf::default()
        });
    }
    for (i, chunk) in videos.chunks(SEARCH_COLS).enumerate() {
        shelves.push(Shelf {
            title: if i == 0 {
                "Videos".into()
            } else {
                String::new()
            },
            tiles: chunk.to_vec(),
            ..Shelf::default()
        });
    }
    Page {
        title: String::new(),
        shelves,
        continuation: more,
        ..Page::default()
    }
}

fn search_screen() -> Screen {
    Screen::Search {
        osk: Box::new(Osk::new(false, "Search")),
        suggestions: Vec::new(),
        suggestion: None,
        results: Scan::Idle,
        found: Vec::new(),
        more: None,
        loading_more: false,
        in_results: false,
        row: 0,
        cols: Vec::new(),
    }
}

fn tile_at(p: &Page, row: usize, cols: &[usize]) -> Option<Tile> {
    let r = p.shelves.get(row)?;
    r.tiles.get(cols.get(row).copied().unwrap_or(0)).cloned()
}

enum RowMove {
    None,
    /// Up from the first row.
    Up,
    Open(Tile),
    Menu(Tile),
    /// Near the end of a row (or the last row) with more to fetch.
    More(String),
}

/// Rows of tiles: Up / Down between rows, Left / Right along one, OK opens,
/// holding OK (or Options) opens the menu.
fn rows_move(p: &Page, row: &mut usize, cols: &mut Vec<usize>, a: Action) -> RowMove {
    let n = p.shelves.len();
    if n == 0 {
        return if a == Action::Up {
            RowMove::Up
        } else {
            RowMove::None
        };
    }
    *row = (*row).min(n - 1);
    if cols.len() < n {
        cols.resize(n, 0);
    }
    let len = p.shelves[*row].tiles.len();
    let col = cols[*row].min(len.saturating_sub(1));
    match a {
        Action::Up if *row == 0 => RowMove::Up,
        Action::Up => {
            *row -= 1;
            RowMove::None
        }
        Action::Down if *row + 1 < n => {
            *row += 1;
            // The page's last rows: fetch more rows.
            match (&p.continuation, *row + 2 >= n) {
                (Some(t), true) => RowMove::More(t.clone()),
                _ => RowMove::None,
            }
        }
        Action::Down => p.continuation.clone().map_or(RowMove::None, RowMove::More),
        Action::Left => {
            cols[*row] = col.saturating_sub(1);
            RowMove::None
        }
        Action::Right => {
            cols[*row] = (col + 1).min(len.saturating_sub(1));
            let shelf = &p.shelves[*row];
            match &shelf.continuation {
                Some(t) if cols[*row] + 4 >= len => RowMove::More(t.clone()),
                // One row (a playlist): the page's continuation grows it.
                None if n == 1 && cols[*row] + 4 >= len => {
                    p.continuation.clone().map_or(RowMove::None, RowMove::More)
                }
                _ => RowMove::None,
            }
        }
        Action::Ok => p.shelves[*row]
            .tiles
            .get(col)
            .cloned()
            .map_or(RowMove::None, RowMove::Open),
        Action::OkLong | Action::Options => p.shelves[*row]
            .tiles
            .get(col)
            .cloned()
            .map_or(RowMove::None, RowMove::Menu),
        _ => RowMove::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Action::*;
    use crate::youtube::{Kind, Shelf};

    fn tile(id: &str, kind: Kind) -> Tile {
        Tile {
            kind,
            id: id.into(),
            title: id.into(),
            channel_id: "UCabc".into(),
            ..Tile::default()
        }
    }

    fn page(rows: &[&[&str]]) -> Page {
        Page {
            shelves: rows
                .iter()
                .enumerate()
                .map(|(i, ids)| Shelf {
                    title: format!("Row {i}"),
                    tiles: ids.iter().map(|id| tile(id, Kind::Video)).collect(),
                    ..Shelf::default()
                })
                .collect(),
            ..Page::default()
        }
    }

    const IN: Ctx = Ctx {
        sponsorblock: true,
        playing: false,
    };
    const PLAYING: Ctx = Ctx {
        playing: true,
        ..IN
    };
    fn no(_: &str) -> bool {
        false
    }

    fn ok<T>(v: T) -> Result<T, String> {
        Result::Ok(v)
    }

    #[test]
    fn opens_on_home_and_plays() {
        let (mut t, eff) = Tube::open();
        assert_eq!(eff, vec![Effect::Load("FEwhat_to_watch".into())]);
        t.on_page(
            "FEwhat_to_watch",
            ok(page(&[&["aaaaaaaaaaa", "bbbbbbbbbbb"], &["ccccccccccc"]])),
        );
        assert!(!t.header);
        t.handle(Right, IN, &no);
        assert_eq!(t.focused().unwrap().id, "bbbbbbbbbbb");
        let e = t.handle(Ok, IN, &no);
        assert!(
            matches!(&e[0], Effect::Play { tile, from_start: false } if tile.id == "bbbbbbbbbbb")
        );
        // Down then Up keeps each row's place.
        t.handle(Down, IN, &no);
        t.handle(Up, IN, &no);
        assert_eq!(t.focused().unwrap().id, "bbbbbbbbbbb");
        // Up from the first row: the tabs; Back there closes.
        t.handle(Up, IN, &no);
        assert!(t.header);
        assert_eq!(t.handle(Back, IN, &no), vec![Effect::Close]);
    }

    #[test]
    fn the_now_playing_bar_goes_back_to_the_video() {
        let (mut t, _) = Tube::open();
        t.on_page("FEwhat_to_watch", ok(page(&[&["aaaaaaaaaaa"]])));
        // The video was hidden: the bar has focus, OK goes back to it.
        t.now_playing = true;
        assert_eq!(t.handle(Ok, PLAYING, &no), vec![Effect::ShowPlayer]);
        // Up restores the previous row, Down from the last row returns.
        t.handle(Up, PLAYING, &no);
        assert!(!t.now_playing && !t.header);
        assert_eq!(t.focused().unwrap().id, "aaaaaaaaaaa");
        t.handle(Down, PLAYING, &no);
        assert!(t.now_playing);
        // The header and feed stay next to each other, above the player.
        t.handle(Up, PLAYING, &no);
        t.handle(Up, PLAYING, &no);
        assert!(t.header && !t.now_playing);
        t.handle(Down, PLAYING, &no);
        assert!(!t.now_playing && !t.header);
        assert_eq!(t.handle(Back, PLAYING, &no), vec![]);
        assert!(t.now_playing);
        assert_eq!(t.handle(Back, PLAYING, &no), vec![Effect::ShowPlayer]);
        // The video ended: the bar is gone, keys work as before.
        t.handle(Down, IN, &no);
        assert!(!t.now_playing);
    }

    #[test]
    fn player_strip_preserves_channel_focus_and_search_pagination() {
        let (mut t, _) = Tube::open();
        t.open_page("UCchannel".into());
        t.on_page("UCchannel", ok(page(&[&["a", "b"], &["c", "d"]])));
        t.handle(Down, PLAYING, &no);
        t.handle(Right, PLAYING, &no);
        t.handle(Down, PLAYING, &no);
        assert!(t.now_playing);
        assert_eq!(t.handle(Ok, PLAYING, &no), vec![Effect::ShowPlayer]);
        t.handle(Up, PLAYING, &no);
        assert!(!t.now_playing);
        assert_eq!(t.focused().unwrap().id, "d");
        t.select(Section::Search);
        let mut reply = page(&[&["a", "b"]]);
        reply.continuation = Some("next".into());
        t.on_search(ok(reply));
        if let Some(Screen::Search { in_results, .. }) = t.stack.last_mut() {
            *in_results = true;
        }
        assert_eq!(
            t.handle(Down, PLAYING, &no),
            vec![Effect::SearchMore("next".into())]
        );
        assert!(!t.now_playing);
        if let Some(Screen::Search { in_results, .. }) = t.stack.last_mut() {
            *in_results = false;
        }
        assert!(t.text_mode());
        t.now_playing = true;
        assert!(!t.text_mode());
        assert_eq!(t.handle(Back, PLAYING, &no), vec![Effect::ShowPlayer]);
    }

    #[test]
    fn refreshed_history_preserves_the_selected_video() {
        let (mut t, _) = Tube::open();
        t.on_page("FEwhat_to_watch", ok(page(&[&["a", "b", "c"]])));
        t.handle(Right, IN, &no);
        t.replace_page("FEwhat_to_watch", ok(page(&[&["new", "a", "b", "c"]])));
        assert_eq!(t.focused().unwrap().id, "b");
        t.open_page("UCchannel".into());
        t.replace_page(
            "FEwhat_to_watch",
            ok(page(&[&["newer", "new", "a", "b", "c"]])),
        );
        t.handle(Back, IN, &no);
        assert_eq!(t.focused().unwrap().id, "b");
        t.now_playing = true;
        t.replace_page("FEwhat_to_watch", ok(Page::default()));
        assert!(!t.header && t.now_playing);
    }

    #[test]
    fn tabs_load_once() {
        assert_eq!(
            Section::ALL,
            [
                Section::Home,
                Section::Subscriptions,
                Section::Favorites,
                Section::History,
                Section::Search
            ]
        );
        let (mut t, _) = Tube::open();
        t.on_page("FEwhat_to_watch", ok(Page::default()));
        assert!(t.header);
        // History loads, and only once.
        t.header_index = 3;
        assert_eq!(
            t.handle(Ok, IN, &no),
            vec![Effect::Load("FEhistory".into())]
        );
        t.header = true;
        assert!(t.handle(Ok, IN, &no).is_empty());
        // The last pill is the Settings button.
        t.header = true;
        t.header_index = Section::ALL.len();
        t.handle(Ok, IN, &no);
        assert!(matches!(t.screen(), Some(Screen::Settings { .. })));
    }

    #[test]
    fn channels_and_playlists_open_pages() {
        let (mut t, _) = Tube::open();
        let mut p = page(&[&[]]);
        p.shelves[0].tiles = vec![tile("UCxyz", Kind::Channel), tile("PLabc", Kind::Playlist)];
        t.on_page("FEwhat_to_watch", ok(p));
        assert_eq!(t.handle(Ok, IN, &no), vec![Effect::Load("UCxyz".into())]);
        t.handle(Back, IN, &no);
        t.handle(Right, IN, &no);
        assert_eq!(t.handle(Ok, IN, &no), vec![Effect::Load("VLPLabc".into())]);
        t.on_page("VLPLabc", ok(page(&[&["ddddddddddd"]])));
        assert!(
            matches!(&t.handle(Ok, IN, &no)[0], Effect::Play { tile, .. } if tile.id == "ddddddddddd")
        );
    }

    #[test]
    fn video_menu() {
        let (mut t, _) = Tube::open();
        t.on_page("FEwhat_to_watch", ok(page(&[&["aaaaaaaaaaa"]])));
        let resumable = |id: &str| id == "aaaaaaaaaaa";
        assert_eq!(
            t.handle(OkLong, IN, &resumable),
            vec![Effect::Details("aaaaaaaaaaa".into())]
        );
        // Play, Start over, Go to channel.
        t.handle(Down, IN, &resumable);
        assert!(matches!(
            &t.handle(Ok, IN, &resumable)[0],
            Effect::Play {
                from_start: true,
                ..
            }
        ));
        t.handle(OkLong, IN, &resumable);
        t.on_details(
            "aaaaaaaaaaa",
            ok(Details {
                channel_id: "UCchan".into(),
                ..Details::default()
            }),
        );
        // Play, Start over, Add to favorites, Go to channel, Subscribe.
        for _ in 0..3 {
            t.handle(Down, IN, &resumable);
        }
        assert_eq!(
            t.handle(Ok, IN, &resumable),
            vec![Effect::Load("UCchan".into())]
        );
        let v = tile("aaaaaaaaaaa", Kind::Video);
        assert_eq!(
            menu_items(&v, false, true, false),
            vec![
                MenuItem::Play,
                MenuItem::Favorite(true),
                MenuItem::Channel,
                MenuItem::Subscribe(false)
            ]
        );
        assert_eq!(
            menu_items(&tile("UCxyz", Kind::Channel), false, false, true),
            vec![MenuItem::Open, MenuItem::Subscribe(true)]
        );
        assert_eq!(
            menu_items(&tile("PLabc", Kind::Playlist), true, false, false),
            vec![MenuItem::Open, MenuItem::Channel]
        );
    }

    const CHAN: &str = "UCaaaaaaaaaaaaaaaaaaaaaa";

    /// Hold OK on the focused tile, go down to `item`, press OK.
    fn pick(t: &mut Tube, item: MenuItem) -> Vec<Effect> {
        let mut eff = t.handle(OkLong, IN, &no);
        let Some(Screen::Menu { tile, details, .. }) = t.screen() else {
            panic!("no menu");
        };
        let ch = menu_channel(tile, details);
        let items = menu_items(
            tile,
            false,
            t.library.is_favorite(&tile.id),
            t.library.is_subscribed(&ch.id),
        );
        let at = items.iter().position(|i| *i == item).expect("in the menu");
        for _ in 0..at {
            t.handle(Down, IN, &no);
        }
        eff.extend(t.handle(Ok, IN, &no));
        eff
    }

    fn open_tab(t: &mut Tube, s: Section) -> Vec<Effect> {
        t.header = true;
        t.header_index = Section::ALL.iter().position(|x| *x == s).unwrap();
        t.handle(Ok, IN, &no)
    }

    #[test]
    fn favorites_from_the_menu_and_their_tab() {
        let (mut t, _) = Tube::open();
        t.on_page(
            "FEwhat_to_watch",
            ok(page(&[&["aaaaaaaaaaa", "bbbbbbbbbbb"]])),
        );
        // The tab is built here, without asking anyone.
        assert!(open_tab(&mut t, Section::Favorites).is_empty());
        assert!(t.header, "empty: the tabs keep the focus");
        open_tab(&mut t, Section::Home);
        t.handle(Right, IN, &no);
        let eff = pick(&mut t, MenuItem::Favorite(false));
        assert_eq!(
            eff[1..],
            [
                Effect::Toast("Added to favorites".into()),
                Effect::SaveFavorites
            ]
        );
        assert!(t.library.is_favorite("bbbbbbbbbbb"));
        // Already on the tab's page: it shows at once.
        open_tab(&mut t, Section::Favorites);
        assert!(!t.header);
        assert_eq!(t.focused().unwrap().id, "bbbbbbbbbbb");
        // Out again from the tab: the tab empties.
        let eff = pick(&mut t, MenuItem::Favorite(true));
        assert!(eff.contains(&Effect::SaveFavorites));
        assert!(t.library.favorites.is_empty());
        assert!(t.header);
        assert!(t.current().unwrap().items()[0].shelves.is_empty());
    }

    #[test]
    fn subscriptions_from_the_menu() {
        let (mut t, _) = Tube::open();
        let mut p = page(&[&["aaaaaaaaaaa"]]);
        p.shelves[0].tiles[0].channel_id = CHAN.into();
        p.shelves[0].tiles[0].byline = "From the tile".into();
        t.on_page("FEwhat_to_watch", ok(p));
        // Without channels the tab is empty at once.
        assert!(open_tab(&mut t, Section::Subscriptions).is_empty());
        open_tab(&mut t, Section::Home);
        // The details name the channel better than the tile.
        t.handle(OkLong, IN, &no);
        t.on_details(
            "aaaaaaaaaaa",
            ok(Details {
                channel: "The Channel".into(),
                channel_id: CHAN.into(),
                channel_thumb: "https://yt3/a.jpg".into(),
                ..Details::default()
            }),
        );
        t.handle(Back, IN, &no);
        // (the details are asked again, and come again)
        let eff = t.handle(OkLong, IN, &no);
        assert_eq!(eff, vec![Effect::Details("aaaaaaaaaaa".into())]);
        t.on_details(
            "aaaaaaaaaaa",
            ok(Details {
                channel: "The Channel".into(),
                channel_id: CHAN.into(),
                channel_thumb: "https://yt3/a.jpg".into(),
                ..Details::default()
            }),
        );
        for _ in 0..3 {
            t.handle(Down, IN, &no);
        }
        let eff = t.handle(Ok, IN, &no);
        assert_eq!(
            eff,
            [
                Effect::Toast("Subscribed to the channel".into()),
                Effect::SaveSubscriptions,
                Effect::Load(feeds::SUBSCRIPTIONS.into())
            ],
            "the tab (seen, empty) loads again"
        );
        assert_eq!(
            t.library.channels,
            [Channel {
                id: CHAN.into(),
                name: "The Channel".into(),
                avatar: "https://yt3/a.jpg".into()
            }]
        );
        // Opened while it loads: no second request.
        assert!(matches!(
            t.pages.get(feeds::SUBSCRIPTIONS),
            Some(Scan::Busy)
        ));
        assert!(open_tab(&mut t, Section::Subscriptions).is_empty());
        let mut subs = page(&[&["ccccccccccc"]]);
        subs.shelves.insert(
            0,
            Shelf {
                title: CHANNELS_ROW.into(),
                tiles: vec![t.library.channels[0].tile()],
                ..Shelf::default()
            },
        );
        t.on_page(feeds::SUBSCRIPTIONS, ok(subs));
        // Unsubscribing from the channels row: the tab is emptied here.
        t.handle(Down, IN, &no);
        assert_eq!(t.focused().unwrap().id, CHAN);
        let eff = pick(&mut t, MenuItem::Subscribe(true));
        assert!(eff.contains(&Effect::SaveSubscriptions));
        assert!(t.library.channels.is_empty());
        assert!(t.current().unwrap().items()[0].shelves.is_empty());
        // A video without a known channel: nothing to subscribe to.
        let (mut t, _) = Tube::open();
        t.on_page("FEwhat_to_watch", ok(page(&[&["aaaaaaaaaaa"]])));
        t.library.channels.clear();
        let mut v = tile("bbbbbbbbbbb", Kind::Video);
        v.channel_id.clear();
        t.pages.insert(
            "FEwhat_to_watch".into(),
            Scan::Done(vec![Page {
                shelves: vec![Shelf {
                    tiles: vec![v],
                    ..Shelf::default()
                }],
                ..Page::default()
            }]),
        );
        let eff = pick(&mut t, MenuItem::Subscribe(false));
        assert_eq!(eff[1..], [Effect::Toast("No channel for this one".into())]);
    }

    #[test]
    fn a_channel_page_has_a_subscribe_button_above_its_rows() {
        let (mut t, _) = Tube::open();
        t.open_page(CHAN.into());
        let mut p = page(&[&["aaaaaaaaaaa", "bbbbbbbbbbb"]]);
        p.title = "Alpha".into();
        p.avatar = "https://yt3/alpha.jpg".into();
        t.on_page(CHAN, ok(p));
        let top = |t: &Tube| matches!(t.screen(), Some(Screen::Page { top: true, .. }));
        assert!(!top(&t));
        t.handle(Up, IN, &no);
        assert!(top(&t));
        // Down: the rows again (not the Now playing bar).
        t.handle(Down, PLAYING, &no);
        assert!(!top(&t) && !t.now_playing);
        t.handle(Up, IN, &no);
        let eff = t.handle(Ok, IN, &no);
        assert_eq!(
            eff,
            [
                Effect::Toast("Subscribed to the channel".into()),
                Effect::SaveSubscriptions
            ]
        );
        assert_eq!(t.library.channels[0].name, "Alpha");
        assert_eq!(t.library.channels[0].avatar, "https://yt3/alpha.jpg");
        t.handle(Ok, IN, &no);
        assert!(t.library.channels.is_empty());
        // The Subscriptions tab, emptied under this page, leaves its rows
        // in focus here; Back on the empty tab goes to the tabs.
        t.pages.insert(
            feeds::SUBSCRIPTIONS.into(),
            Scan::Done(vec![page(&[&["eeeeeeeeeee"]])]),
        );
        t.section = Section::Subscriptions;
        t.handle(Up, IN, &no);
        t.handle(Ok, IN, &no);
        t.handle(Ok, IN, &no);
        assert!(t.library.channels.is_empty());
        assert!(!t.header);
        t.handle(Down, IN, &no);
        assert_eq!(t.focused().unwrap().id, "aaaaaaaaaaa");
        t.handle(Back, IN, &no);
        assert!(t.header);
        t.open_page(CHAN.into());
        t.on_page(CHAN, ok(page(&[&["aaaaaaaaaaa"]])));
        // A playlist has no button; a channel without videos starts on it.
        t.handle(Back, IN, &no);
        t.open_page("VLPLabc".into());
        t.on_page("VLPLabc", ok(page(&[&["ddddddddddd"]])));
        t.handle(Up, IN, &no);
        assert!(!top(&t));
        t.open_page("UCbbbbbbbbbbbbbbbbbbbbbb".into());
        t.on_page("UCbbbbbbbbbbbbbbbbbbbbbb", ok(Page::default()));
        assert!(top(&t));
        assert!(t.handle(Down, IN, &no).is_empty());
        assert!(top(&t), "no rows to go to");
    }

    #[test]
    fn search_results_are_a_channel_row_and_a_grid_of_videos() {
        let ids: Vec<String> = (0..10).map(|i| format!("v{i:010}")).collect();
        let mut main: Vec<Tile> = ids.iter().map(|i| tile(i, Kind::Video)).collect();
        main.insert(1, tile("UCchannel01", Kind::Channel));
        main.push(tile("shortshort1", Kind::Short));
        let reply = Page {
            shelves: vec![
                Shelf {
                    title: "Search results for cats".into(),
                    tiles: main,
                    continuation: Some("next".into()),
                    ..Shelf::default()
                },
                // YouTube's own extra rows: left out.
                Shelf {
                    title: "Shorts".into(),
                    tiles: vec![tile("shortshort2", Kind::Short)],
                    ..Shelf::default()
                },
                Shelf {
                    title: "People also watched".into(),
                    tiles: vec![tile("othervideo1", Kind::Video)],
                    ..Shelf::default()
                },
            ],
            ..Page::default()
        };
        let (found, more) = search_results(&reply);
        assert_eq!(found.len(), 11, "no Shorts, no other rows");
        assert_eq!(more.as_deref(), Some("next"));
        let p = search_layout(&found, more);
        let titles: Vec<&str> = p.shelves.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, [CHANNELS_ROW, "Videos", "", ""]);
        assert_eq!(p.shelves[1].tiles.len(), SEARCH_COLS);
        assert_eq!(p.shelves[3].tiles.len(), 2);
        assert_eq!(p.continuation.as_deref(), Some("next"));

        // On screen: Down from a video keeps its column; near the end the
        // next results are asked for, once.
        let (mut t, _) = Tube::open();
        t.stack.push(search_screen());
        t.on_search(ok(reply));
        assert!(matches!(
            t.screen(),
            Some(Screen::Search {
                in_results: true,
                ..
            })
        ));
        t.handle(Down, IN, &no); // channels → videos
        t.handle(Right, IN, &no);
        t.handle(Right, IN, &no);
        assert_eq!(t.focused().unwrap().id, ids[2]);
        assert_eq!(
            t.handle(Down, IN, &no),
            vec![Effect::SearchMore("next".into())]
        );
        assert_eq!(t.focused().unwrap().id, ids[6], "same column");
        assert!(t.handle(Down, IN, &no).is_empty(), "already loading");
        let more: Vec<Tile> = (10..14)
            .map(|i| tile(&format!("v{i:010}"), Kind::Video))
            .collect();
        t.on_search_more(ok(Page {
            shelves: vec![Shelf {
                tiles: more,
                ..Shelf::default()
            }],
            ..Page::default()
        }));
        if let Some(Screen::Search {
            results,
            found,
            more,
            ..
        }) = t.screen()
        {
            assert_eq!(found.len(), 15);
            assert_eq!(*more, None);
            assert_eq!(results.items()[0].shelves.len(), 5);
        } else {
            panic!();
        }
    }

    #[test]
    fn right_and_down_off_the_keyboard_reach_suggestions_and_results() {
        let (mut t, _) = Tube::open();
        t.stack.push(search_screen());
        if let Some(Screen::Search { osk, .. }) = t.stack.last_mut() {
            osk.set_text("mkbh");
        }
        t.on_suggestions("mkbh", vec!["mkbhd".into(), "mkbhd iphone".into()]);
        // Along the top row of keys to its right end, then one more.
        for _ in 0..12 {
            t.handle(Right, IN, &no);
        }
        assert!(matches!(
            t.screen(),
            Some(Screen::Search {
                suggestion: Some(0),
                ..
            })
        ));
        assert_eq!(t.handle(Ok, IN, &no), vec![Effect::Search("mkbhd".into())]);
        t.on_search(ok(page(&[&["eeeeeeeeeee"]])));
        // Up out of the results, then Down off the keyboard's last row.
        t.handle(Up, IN, &no);
        assert!(t.text_mode());
        for _ in 0..6 {
            t.handle(Down, IN, &no);
        }
        assert!(matches!(
            t.screen(),
            Some(Screen::Search {
                in_results: true,
                ..
            })
        ));
    }

    #[test]
    fn search_with_suggestions() {
        let (mut t, _) = Tube::open();
        t.header = true;
        t.header_index = search_tab();
        t.handle(Ok, IN, &no);
        assert!(t.text_mode());
        // Typing "ca" (the keyboard's own keys stand in for typed text).
        if let Some(Screen::Search { osk, .. }) = t.stack.last_mut() {
            osk.set_text("ca");
        }
        t.on_suggestions("ca", vec!["cats".into(), "cars".into()]);
        if let Some(Screen::Search { suggestion, .. }) = t.stack.last_mut() {
            *suggestion = Some(1);
        }
        assert_eq!(t.handle(Ok, IN, &no), vec![Effect::Search("cars".into())]);
        t.on_search(ok(page(&[&["eeeeeeeeeee"]])));
        assert_eq!(t.focused().unwrap().id, "eeeeeeeeeee");
        // Back from results: the keyboard; again: out of Search.
        t.handle(Back, IN, &no);
        assert!(t.text_mode());
        t.handle(Back, IN, &no);
        assert!(matches!(t.screen(), Some(Screen::Browse)));
        assert_eq!(t.section, Section::Home);
    }

    #[test]
    fn recent_searches_show_while_the_box_is_empty() {
        let (mut t, _) = Tube::open();
        t.remember_search("cats");
        t.remember_search("dogs ");
        t.remember_search("Cats");
        assert_eq!(t.recent, ["Cats", "dogs"]);
        t.header = true;
        t.header_index = search_tab();
        t.handle(Ok, IN, &no);
        let sugg = |t: &Tube| match t.screen() {
            Some(Screen::Search { suggestions, .. }) => suggestions.clone(),
            _ => vec![],
        };
        assert_eq!(sugg(&t), ["Cats", "dogs"]);
        // Picking one searches it.
        for _ in 0..12 {
            t.handle(Right, IN, &no);
        }
        assert_eq!(t.handle(Ok, IN, &no), vec![Effect::Search("Cats".into())]);
        for _ in 0..30 {
            t.remember_search(&format!("q{}", t.recent.len()));
        }
        assert_eq!(t.recent.len(), RECENT_SEARCHES);
    }

    #[test]
    fn up_from_search_reaches_the_top_bar() {
        let (mut t, _) = Tube::open();
        t.header = true;
        t.header_index = search_tab();
        t.handle(Ok, IN, &no);
        assert!(!t.header, "the keyboard has focus");
        // Up through the keys, into the field, then the top bar.
        for _ in 0..8 {
            t.handle(Up, IN, &no);
        }
        assert!(t.header);
        assert_eq!(t.header_index, search_tab());
        // Down: back to the search; Up again, Left to History, OK opens it.
        t.handle(Down, IN, &no);
        assert!(!t.header && t.text_mode());
        for _ in 0..8 {
            t.handle(Up, IN, &no);
        }
        t.handle(Left, IN, &no);
        t.handle(Left, IN, &no);
        t.handle(Ok, IN, &no);
        assert!(matches!(t.screen(), Some(Screen::Browse)));
        assert_eq!(t.section, Section::ALL[search_tab() - 2]);
    }

    #[test]
    fn rows_fetch_more_near_the_end() {
        let (mut t, _) = Tube::open();
        let mut p = page(&[&["a0000000000", "a1111111111"]]);
        p.shelves[0].continuation = Some("TOK".into());
        t.on_page("FEwhat_to_watch", ok(p));
        assert_eq!(
            t.handle(Right, IN, &no),
            vec![Effect::LoadMore {
                browse_id: "FEwhat_to_watch".into(),
                token: "TOK".into()
            }]
        );
        let more = page(&[&["a2222222222"]]);
        t.on_more("FEwhat_to_watch", "TOK", more);
        let p = t.current().unwrap().items()[0].clone();
        assert_eq!(p.shelves[0].tiles.len(), 3);
        assert_eq!(p.shelves[0].continuation, None);
    }

    #[test]
    fn settings_rows() {
        assert_eq!(setting_rows(false)[0], SettingRow::Quality);
        let all = setting_rows(true);
        assert!(all.contains(&SettingRow::Category(0)));
        assert_eq!(*all.last().unwrap(), SettingRow::UpdateYtDlp);
        let (mut t, _) = Tube::open();
        t.stack.push(Screen::Settings {
            index: 0,
            groups: false,
        });
        assert_eq!(
            t.handle(Right, IN, &no),
            vec![Effect::Setting(SettingRow::Quality, 1)]
        );
        assert_eq!(
            t.handle(Left, IN, &no),
            vec![Effect::Setting(SettingRow::Quality, -1)]
        );
    }

    #[test]
    fn settings_are_shown_by_group() {
        let rows = setting_rows(true);
        let groups: Vec<SettingGroup> = setting_groups(&rows).iter().map(|(g, _)| *g).collect();
        assert_eq!(
            groups,
            [
                SettingGroup::Video,
                SettingGroup::Playback,
                SettingGroup::SponsorBlock,
                SettingGroup::About
            ]
        );
        // From the top bar's gear: the groups have focus. Down picks the
        // next group, Right goes into it, Down stays inside it, Left on a
        // value changes it, Back returns to the groups, Back again leaves.
        let (mut t, _) = Tube::open();
        t.stack.push(Screen::Settings {
            index: 0,
            groups: true,
        });
        let idx = |t: &Tube| match t.screen() {
            Some(Screen::Settings { index, groups }) => (*index, *groups),
            _ => (usize::MAX, false),
        };
        let rows = setting_rows(IN.sponsorblock);
        let video = rows.iter().position(|r| *r == SettingRow::Quality).unwrap();
        assert_eq!(idx(&t), (video, true));
        t.handle(Right, IN, &no);
        assert_eq!(idx(&t), (video, false));
        for _ in 0..5 {
            t.handle(Down, IN, &no);
        }
        assert_eq!(rows[idx(&t).0], SettingRow::Hdr, "stays in Video");
        t.handle(Up, IN, &no);
        assert_eq!(
            t.handle(Left, IN, &no),
            vec![Effect::Setting(SettingRow::Codec, -1)]
        );
        t.handle(Down, IN, &no);
        // A toggle: Left goes back to the groups (OK switches it).
        assert!(t.handle(Left, IN, &no).is_empty());
        assert!(idx(&t).1);
        t.handle(Right, IN, &no);
        t.handle(Back, IN, &no);
        assert!(idx(&t).1);
        t.handle(Back, IN, &no);
        assert!(!matches!(t.screen(), Some(Screen::Settings { .. })));
    }

    #[test]
    fn shrinking_suggestions_clamps_focus_and_empty_search_stays_on_keyboard() {
        let (mut t, _) = Tube::open();
        t.stack.push(search_screen());
        if let Some(Screen::Search {
            osk,
            suggestions,
            suggestion,
            ..
        }) = t.stack.last_mut()
        {
            osk.set_text("abc");
            *suggestions = vec!["a".into(), "b".into(), "c".into(), "d".into()];
            *suggestion = Some(3);
        }
        // Fewer suggestions arrive while focused on index 3: must clamp instead of panicking.
        t.on_suggestions("abc", vec!["abc one".into()]);
        assert_eq!(
            t.handle(Action::Ok, IN, &no),
            vec![Effect::Search("abc one".into())]
        );
        // Empty search results must not enter `in_results`.
        t.on_search(ok(Page::default()));
        for _ in 0..8 {
            t.handle(Action::Down, IN, &no);
        }
        assert!(matches!(
            t.screen(),
            Some(Screen::Search {
                in_results: false,
                ..
            })
        ));
    }

    #[test]
    fn right_arrow_in_settings_does_not_toggle_or_trigger_actions() {
        let (mut t, _) = Tube::open();
        let rows = setting_rows(IN.sponsorblock);
        let hdr = rows.iter().position(|r| *r == SettingRow::Hdr).unwrap();
        let update = rows
            .iter()
            .position(|r| *r == SettingRow::UpdateYtDlp)
            .unwrap();
        t.stack.push(Screen::Settings {
            index: hdr,
            groups: false,
        });
        assert!(t.handle(Action::Right, IN, &no).is_empty());
        assert_eq!(
            t.handle(Action::Ok, IN, &no),
            vec![Effect::Setting(SettingRow::Hdr, 1)]
        );
        if let Some(Screen::Settings { index, .. }) = t.stack.last_mut() {
            *index = update;
        }
        assert!(t.handle(Action::Right, IN, &no).is_empty());
        assert_eq!(
            t.handle(Action::Ok, IN, &no),
            vec![Effect::Setting(SettingRow::UpdateYtDlp, 1)]
        );
    }
}
