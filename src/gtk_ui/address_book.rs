use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gtk::{glib, prelude::*};
use hbb_common::config::{self, LocalConfig, PeerConfig};
use serde_json::{json, Map, Value};

use super::{
    account::{self, error_label, run_in_background, set_error},
    api::{self, str_field, ApiError},
    format_id, open_file_transfer_window, tr, RemoteWorkspace,
};
use crate::ui_interface;

const PERSONAL_NAME: &str = "My address book";
const LEGACY_NAME: &str = "Legacy address book";
const UNTAGGED: &str = "Untagged";
const OPTION_SYNC_RECENT: &str = "sync-ab-with-recent-sessions";
const OPTION_SORT_TAGS: &str = "sync-ab-tags";
const OPTION_FILTER_INTERSECTION: &str = "filter-ab-by-intersection";
const RULE_READ_WRITE: i64 = 2;
const RULE_FULL_CONTROL: i64 = 3;

// Material colors used by the official client for tags (`str2color2`).
const TAG_PALETTE: &[(&str, i64)] = &[
    ("red", 0xFFF44336),
    ("green", 0xFF4CAF50),
    ("blue", 0xFF2196F3),
    ("orange", 0xFFFF9800),
    ("purple", 0xFF9C27B0),
    ("grey", 0xFF9E9E9E),
    ("cyan", 0xFF00BCD4),
    ("lime", 0xFFCDDC39),
    ("teal", 0xFF009688),
    ("pink", 0xFFF48FB1),
    ("indigo", 0xFF3F51B5),
    ("brown", 0xFF795548),
];
const TAG_YELLOW: i64 = 0xFFFFEB3B;

fn local_bool(key: &str) -> bool {
    LocalConfig::get_option(key) == "Y"
}

fn set_local_bool(key: &str, v: bool) {
    LocalConfig::set_option(key.to_owned(), if v { "Y" } else { "N" }.to_owned());
}

pub(crate) fn tag_color_for(name: &str, existing: &[i64]) -> i64 {
    let lower = name.to_lowercase();
    if let Some((_, c)) = TAG_PALETTE.iter().find(|(n, _)| *n == lower) {
        return *c;
    }
    if lower == "yellow" {
        return TAG_YELLOW;
    }
    let hash: usize = name.encode_utf16().map(|u| u as usize).sum();
    let color = TAG_PALETTE[hash % TAG_PALETTE.len()].1;
    if !existing.contains(&color) {
        return color;
    }
    TAG_PALETTE
        .iter()
        .map(|(_, c)| *c)
        .find(|c| !existing.contains(c))
        .unwrap_or(color)
}

fn css_color(argb: i64) -> String {
    format!("#{:06x}", argb & 0xFF_FFFF)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AbPeer {
    pub id: String,
    pub alias: String,
    pub username: String,
    pub hostname: String,
    pub platform: String,
    pub tags: Vec<String>,
    pub hash: String,
    pub password: String,
    pub note: String,
    pub same_server: bool,
}

impl AbPeer {
    pub(crate) fn from_json(v: &Value) -> Self {
        Self {
            id: str_field(v, "id"),
            alias: str_field(v, "alias"),
            username: str_field(v, "username"),
            hostname: str_field(v, "hostname"),
            platform: str_field(v, "platform"),
            tags: v["tags"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            hash: str_field(v, "hash"),
            password: str_field(v, "password"),
            note: v["note"].as_str().unwrap_or_default().to_owned(),
            same_server: v["same_server"].as_bool().unwrap_or(false),
        }
    }

    fn to_legacy_json(&self) -> Value {
        json!({
            "id": self.id,
            "username": self.username,
            "hostname": self.hostname,
            "platform": self.platform,
            "alias": self.alias,
            "tags": self.tags,
            "hash": self.hash,
        })
    }

    pub(crate) fn title(&self) -> String {
        if !self.alias.is_empty() {
            self.alias.clone()
        } else if !self.hostname.is_empty() {
            self.hostname.clone()
        } else {
            format_id(&self.id)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum AbKind {
    Legacy,
    Personal {
        guid: String,
    },
    Shared {
        guid: String,
        rule: i64,
        default_password: String,
    },
}

#[derive(Clone, Debug)]
struct Book {
    name: String,
    kind: AbKind,
    peers: Vec<AbPeer>,
    tags: Vec<String>,
    tag_colors: HashMap<String, i64>,
    licensed_devices: usize,
    max_peers: usize,
    loaded: bool,
}

impl Book {
    fn new(name: String, kind: AbKind, max_peers: usize) -> Self {
        Self {
            name,
            kind,
            peers: Vec::new(),
            tags: Vec::new(),
            tag_colors: HashMap::new(),
            licensed_devices: 0,
            max_peers,
            loaded: false,
        }
    }

    fn guid(&self) -> &str {
        match &self.kind {
            AbKind::Legacy => "",
            AbKind::Personal { guid } | AbKind::Shared { guid, .. } => guid,
        }
    }

    fn is_legacy(&self) -> bool {
        self.kind == AbKind::Legacy
    }

    fn is_personal(&self) -> bool {
        !matches!(self.kind, AbKind::Shared { .. })
    }

    fn rule(&self) -> Option<i64> {
        match self.kind {
            AbKind::Shared { rule, .. } => Some(rule),
            _ => None,
        }
    }

    fn can_write(&self) -> bool {
        self.rule()
            .map(|r| r == RULE_READ_WRITE || r == RULE_FULL_CONTROL)
            .unwrap_or(true)
    }

    fn is_full(&self) -> bool {
        let limit = if self.is_legacy() {
            self.licensed_devices
        } else {
            self.max_peers
        };
        limit > 0 && self.peers.len() >= limit
    }

    fn color_of(&self, tag: &str) -> i64 {
        self.tag_colors.get(tag).copied().unwrap_or_else(|| {
            let existing: Vec<i64> = self.tag_colors.values().copied().collect();
            tag_color_for(tag, &existing)
        })
    }

    fn display_tags(&self) -> Vec<String> {
        let mut tags = self.tags.clone();
        if !self.is_legacy() || local_bool(OPTION_SORT_TAGS) {
            tags.sort();
        }
        tags
    }

    fn set_data(&mut self, data: BookData) {
        self.peers = data.peers;
        self.tags = data.tags;
        self.tag_colors = data.tag_colors;
        self.licensed_devices = data.licensed_devices;
        self.loaded = true;
    }
}

struct BookData {
    peers: Vec<AbPeer>,
    tags: Vec<String>,
    tag_colors: HashMap<String, i64>,
    licensed_devices: usize,
}

struct BookList {
    books: Vec<(String, AbKind)>,
    max_peers: usize,
}

fn pull_list() -> Result<BookList, ApiError> {
    let personal = match api::request("POST", "/api/ab/personal", None) {
        Err(ApiError::NotFound) => None,
        Err(e) => return Err(e),
        Ok(resp) => Some(str_field(&api::json_response(&resp)?, "guid")),
    };
    let Some(guid) = personal.filter(|g| !g.is_empty()) else {
        return Ok(BookList {
            books: vec![(LEGACY_NAME.to_owned(), AbKind::Legacy)],
            max_peers: 0,
        });
    };
    let max_peers = match api::request("POST", "/api/ab/settings", None) {
        Ok(resp) => api::json_response(&resp)?["max_peer_one_ab"]
            .as_u64()
            .unwrap_or(0) as usize,
        Err(ApiError::NotFound) => 0,
        Err(e) => return Err(e),
    };
    let mut books = vec![(PERSONAL_NAME.to_owned(), AbKind::Personal { guid })];
    match api::paged("POST", "/api/ab/shared/profiles", &[]) {
        Ok(profiles) => {
            for p in profiles {
                let name = str_field(&p, "name");
                let kind = AbKind::Shared {
                    guid: str_field(&p, "guid"),
                    rule: p["rule"].as_i64().unwrap_or(0),
                    default_password: p["info"]["password"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                };
                match books.iter_mut().find(|(n, _)| *n == name) {
                    Some(b) => b.1 = kind,
                    None => books.push((name, kind)),
                }
            }
        }
        Err(ApiError::NotFound) => {}
        Err(e) => return Err(e),
    }
    Ok(BookList { books, max_peers })
}

fn parse_tag_colors(v: &Value) -> HashMap<String, i64> {
    let map: Option<Map<String, Value>> = match v {
        Value::String(s) => serde_json::from_str(s).ok(),
        Value::Object(m) => Some(m.clone()),
        _ => None,
    };
    map.unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| v.as_i64().map(|c| (k, c)))
        .collect()
}

fn pull_book(kind: &AbKind) -> Result<BookData, ApiError> {
    match kind {
        AbKind::Legacy => {
            let resp = api::request("GET", "/api/ab", None)?;
            let mut data = BookData {
                peers: Vec::new(),
                tags: Vec::new(),
                tag_colors: HashMap::new(),
                licensed_devices: 0,
            };
            if resp.body.trim().is_empty() || resp.body.trim().eq_ignore_ascii_case("null") {
                return Ok(data);
            }
            let v = api::json_response(&resp)?;
            data.licensed_devices = v["licensed_devices"].as_u64().unwrap_or(0) as usize;
            let inner: Value = v["data"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            data.tags = inner["tags"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            data.peers = inner["peers"]
                .as_array()
                .map(|a| a.iter().map(AbPeer::from_json).collect())
                .unwrap_or_default();
            if data.licensed_devices > 0 {
                data.peers.truncate(data.licensed_devices);
            }
            data.tag_colors = parse_tag_colors(&inner["tag_colors"]);
            Ok(data)
        }
        AbKind::Personal { guid } | AbKind::Shared { guid, .. } => {
            let mut peers: Vec<AbPeer> = Vec::new();
            for p in api::paged("POST", "/api/ab/peers", &[("ab", guid)])? {
                let p = AbPeer::from_json(&p);
                match peers.iter_mut().find(|e| e.id == p.id) {
                    Some(e) => *e = p,
                    None => peers.push(p),
                }
            }
            let resp = api::request("POST", &format!("/api/ab/tags/{guid}"), None)?;
            let list: Vec<Value> = serde_json::from_str(&resp.body).map_err(|e| {
                ApiError::Other(if resp.status != 200 {
                    format!("HTTP {}, {e}", resp.status)
                } else {
                    e.to_string()
                })
            })?;
            if resp.status != 200 {
                return Err(ApiError::Other(format!("HTTP {}", resp.status)));
            }
            let mut tags = Vec::new();
            let mut tag_colors = HashMap::new();
            for t in list {
                let name = str_field(&t, "name");
                if !tags.contains(&name) {
                    tags.push(name.clone());
                }
                tag_colors.insert(name, t["color"].as_i64().unwrap_or(0));
            }
            Ok(BookData {
                peers,
                tags,
                tag_colors,
                licensed_devices: 0,
            })
        }
    }
}

fn push_legacy(book: &mut Book) -> Result<(), String> {
    for t in book.tags.clone() {
        if !book.tag_colors.contains_key(&t) {
            let c = book.color_of(&t);
            book.tag_colors.insert(t, c);
        }
    }
    let tag_colors = serde_json::to_string(&book.tag_colors).map_err(|e| e.to_string())?;
    let data = json!({
        "tags": book.tags,
        "peers": book.peers.iter().map(AbPeer::to_legacy_json).collect::<Vec<_>>(),
        "tag_colors": tag_colors,
    });
    api::action(
        "POST",
        "/api/ab",
        json!({ "data": data.to_string() }).to_string(),
    )
    .map_err(|e| format!("{}: {}", tr("push_ab_failed_tip"), tr(&e)))
}

#[derive(Clone)]
enum AbOp {
    AddPeer(Map<String, Value>),
    UpdatePeer(Map<String, Value>),
    DeletePeers(Vec<String>),
    AddTags(Vec<String>),
    RenameTag(String, String),
    SetTagColor(String, i64),
    DeleteTag(String),
}

fn merge_legacy(p: &mut AbPeer, r: &AbPeer) -> bool {
    let old = p.clone();
    let pick = |new: &String, cur: &mut String| {
        if !new.is_empty() {
            *cur = new.clone();
        }
    };
    pick(&r.hash, &mut p.hash);
    pick(&r.username, &mut p.username);
    pick(&r.hostname, &mut p.hostname);
    pick(&r.platform, &mut p.platform);
    if p.alias.is_empty() {
        p.alias = r.alias.clone();
    }
    *p != old
}

fn apply_update(p: &mut AbPeer, m: &Map<String, Value>) {
    let get = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
    if let Some(v) = get("alias") {
        p.alias = v;
    }
    if let Some(v) = get("hash") {
        p.hash = v;
    }
    if let Some(v) = get("note") {
        p.note = v;
    }
    if let Some(tags) = m.get("tags").and_then(Value::as_array) {
        p.tags = tags
            .iter()
            .filter_map(|t| t.as_str().map(str::to_owned))
            .collect();
    }
}

/// Applies `op` to `book` on the server. Legacy books are edited locally and pushed whole.
fn apply_op(book: &mut Book, op: AbOp) -> Result<(), String> {
    let guid = book.guid().to_owned();
    match op {
        AbOp::AddPeer(mut p) => {
            let id = p
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some(Value::Array(tags)) = p.remove("tags") {
                let kept: Vec<Value> = tags
                    .into_iter()
                    .filter(|t| {
                        t.as_str()
                            .map_or(false, |t| book.tags.iter().any(|e| e == t))
                    })
                    .collect();
                p.insert("tags".to_owned(), Value::Array(kept));
            }
            if book.is_legacy() {
                p.remove("password");
                let new = AbPeer::from_json(&Value::Object(p));
                let full = book.is_full();
                match book.peers.iter_mut().find(|e| e.id == id) {
                    Some(e) => {
                        merge_legacy(e, &new);
                    }
                    None if full => return Err(tr("exceed_max_devices")),
                    None => book.peers.push(new),
                }
                return push_legacy(book);
            }
            if book.peers.iter().any(|e| e.id == id) {
                return Ok(());
            }
            if book.is_full() {
                return Err(tr("exceed_max_devices"));
            }
            if book.is_personal() {
                p.remove("password");
            } else {
                p.remove("hash");
            }
            api::action(
                "POST",
                &format!("/api/ab/peer/add/{guid}"),
                Value::Object(p).to_string(),
            )
        }
        AbOp::UpdatePeer(m) => {
            if book.is_legacy() {
                let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
                if let Some(p) = book.peers.iter_mut().find(|e| e.id == id) {
                    apply_update(p, &m);
                }
                return push_legacy(book);
            }
            api::action(
                "PUT",
                &format!("/api/ab/peer/update/{guid}"),
                Value::Object(m).to_string(),
            )
        }
        AbOp::DeletePeers(ids) => {
            if book.is_legacy() {
                book.peers.retain(|e| !ids.contains(&e.id));
                return push_legacy(book);
            }
            api::action(
                "DELETE",
                &format!("/api/ab/peer/{guid}"),
                json!(ids).to_string(),
            )
        }
        AbOp::AddTags(tags) => {
            if book.is_legacy() {
                for t in tags {
                    if !book.tags.contains(&t) {
                        book.tags.push(t.clone());
                    }
                    if !book.tag_colors.contains_key(&t) {
                        let c = book.color_of(&t);
                        book.tag_colors.insert(t, c);
                    }
                }
                return push_legacy(book);
            }
            for t in tags {
                let color = book.color_of(&t);
                api::action(
                    "POST",
                    &format!("/api/ab/tag/add/{guid}"),
                    json!({ "name": t, "color": color }).to_string(),
                )?;
                book.tag_colors.insert(t, color);
            }
            Ok(())
        }
        AbOp::RenameTag(old, new) => {
            if book.tags.contains(&new) {
                return Err(format!("Tag {new} already exists"));
            }
            if book.is_legacy() {
                for t in book.tags.iter_mut().filter(|t| **t == old) {
                    *t = new.clone();
                }
                for p in book.peers.iter_mut() {
                    for t in p.tags.iter_mut().filter(|t| **t == old) {
                        *t = new.clone();
                    }
                }
                if let Some(c) = book.tag_colors.remove(&old) {
                    book.tag_colors.insert(new, c);
                }
                return push_legacy(book);
            }
            api::action(
                "PUT",
                &format!("/api/ab/tag/rename/{guid}"),
                json!({ "old": old, "new": new }).to_string(),
            )
        }
        AbOp::SetTagColor(tag, color) => {
            if book.is_legacy() {
                if book.tags.contains(&tag) {
                    book.tag_colors.insert(tag, color);
                }
                return push_legacy(book);
            }
            api::action(
                "PUT",
                &format!("/api/ab/tag/update/{guid}"),
                json!({ "name": tag, "color": color }).to_string(),
            )
        }
        AbOp::DeleteTag(tag) => {
            if book.is_legacy() {
                book.tags.retain(|t| *t != tag);
                book.tag_colors.remove(&tag);
                for p in book.peers.iter_mut() {
                    p.tags.retain(|t| *t != tag);
                }
                return push_legacy(book);
            }
            api::action(
                "DELETE",
                &format!("/api/ab/tag/{guid}"),
                json!([tag]).to_string(),
            )
        }
    }
}

fn recent_peers() -> Vec<AbPeer> {
    PeerConfig::peers(None)
        .into_iter()
        .map(|(id, _, p)| {
            use hbb_common::sodiumoxide::base64;
            AbPeer {
                id,
                alias: p.options.get("alias").cloned().unwrap_or_default(),
                hash: base64::encode(&p.password, base64::Variant::Original),
                username: p.info.username,
                hostname: p.info.hostname,
                platform: p.info.platform,
                ..Default::default()
            }
        })
        .collect()
}

/// "Sync with recent sessions": fills in device details (and, for the
/// personal book, the password hash) from recent sessions. Legacy books also
/// gain the recent peers they lack. Returns whether `book` changed.
fn sync_from_recent(book: &mut Book) -> bool {
    if !local_bool(OPTION_SYNC_RECENT) || !book.can_write() || !book.loaded {
        return false;
    }
    let recents = recent_peers();
    if book.is_legacy() {
        let mut changed = false;
        for r in recents {
            let full = book.is_full();
            match book.peers.iter_mut().find(|p| p.id == r.id) {
                Some(p) => changed |= merge_legacy(p, &r),
                None if !full => {
                    book.peers.push(r);
                    changed = true;
                }
                None => {}
            }
        }
        return changed && push_legacy(book).is_ok();
    }
    let personal = book.is_personal();
    let guid = book.guid().to_owned();
    let mut changed = false;
    for p in book.peers.iter_mut() {
        let Some(r) = recents.iter().find(|r| r.id == p.id) else {
            continue;
        };
        let mut m = Map::new();
        let mut set = |key: &str, new: &String, cur: &mut String, allowed: bool| {
            if allowed && !new.is_empty() && cur != new {
                *cur = new.clone();
                m.insert(key.to_owned(), json!(new));
            }
        };
        set("username", &r.username, &mut p.username, !p.same_server);
        set("hostname", &r.hostname, &mut p.hostname, !p.same_server);
        set("platform", &r.platform, &mut p.platform, !p.same_server);
        set("hash", &r.hash, &mut p.hash, personal);
        if m.is_empty() {
            continue;
        }
        m.insert("id".to_owned(), json!(p.id));
        match api::action(
            "PUT",
            &format!("/api/ab/peer/update/{guid}"),
            Value::Object(m).to_string(),
        ) {
            Ok(()) => changed = true,
            Err(e) => hbb_common::log::debug!("ab sync from recent failed: {e}"),
        }
    }
    changed
}

#[derive(Default)]
struct AbState {
    books: Vec<Book>,
    current: String,
    selected_tags: Vec<String>,
    list_error: String,
    book_error: String,
    loading: bool,
    initialized: bool,
    onlines: HashSet<String>,
}

impl AbState {
    fn current(&self) -> Option<&Book> {
        self.books.iter().find(|b| b.name == self.current)
    }

    fn writable_others(&self) -> Vec<String> {
        self.books
            .iter()
            .filter(|b| b.can_write() && b.name != self.current)
            .map(|b| b.name.clone())
            .collect()
    }
}

fn book_label(name: &str) -> String {
    if name == PERSONAL_NAME || name == LEGACY_NAME {
        tr(name)
    } else {
        name.to_owned()
    }
}

fn peer_matches(p: &AbPeer, selected: &[String], intersection: bool, search: &str) -> bool {
    if !selected.is_empty() {
        let has = |t: &String| {
            if t == UNTAGGED {
                p.tags.is_empty()
            } else {
                p.tags.contains(t)
            }
        };
        let ok = if intersection {
            selected.iter().all(has)
        } else {
            selected.iter().any(has)
        };
        if !ok {
            return false;
        }
    }
    if search.is_empty() {
        return true;
    }
    let s = search.to_lowercase();
    [&p.id, &p.alias, &p.hostname, &p.username]
        .iter()
        .any(|f| f.to_lowercase().contains(&s))
}

struct AbUi {
    parent: gtk::Window,
    workspace: RemoteWorkspace,
    open_windows: Rc<Cell<usize>>,
    state: RefCell<AbState>,
    generation: Cell<u64>,
    root: gtk::Box,
    login_box: gtk::Box,
    main_box: gtk::Box,
    book_combo: gtk::ComboBoxText,
    combo_updating: Cell<bool>,
    perm_label: gtk::Label,
    search: gtk::Entry,
    add_btn: gtk::Button,
    menu_box: gtk::Box,
    error: gtk::Label,
    spinner: gtk::Spinner,
    tags_box: gtk::Box,
    peers_fb: gtk::FlowBox,
}

pub(crate) fn build_tab(
    parent: &gtk::Window,
    workspace: RemoteWorkspace,
    open_windows: Rc<Cell<usize>>,
) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.set_margin_top(8);
    root.set_margin_start(10);
    root.set_margin_end(10);

    let login_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    login_box.set_valign(gtk::Align::Center);
    login_box.set_vexpand(true);
    let login_btn = gtk::Button::with_label(&tr("Login"));
    login_btn.style_context().add_class("rd-primary-btn");
    login_btn.set_halign(gtk::Align::Center);
    login_box.pack_start(&login_btn, false, false, 0);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let book_combo = gtk::ComboBoxText::new();
    let perm_label = gtk::Label::new(None);
    perm_label.style_context().add_class("rd-section-title");
    let search = gtk::Entry::new();
    search.set_placeholder_text(Some(&tr("Search")));
    let refresh_btn = gtk::Button::with_label(&tr("Refresh"));
    let add_btn = gtk::Button::with_label(&tr("Add ID"));
    let menu_btn = gtk::MenuButton::new();
    menu_btn.set_label("⋮");
    let popover = gtk::Popover::new(Some(&menu_btn));
    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    popover.add(&menu_box);
    menu_btn.set_popover(Some(&popover));
    toolbar.pack_start(&book_combo, false, false, 0);
    toolbar.pack_start(&perm_label, false, false, 0);
    toolbar.pack_start(&search, true, true, 0);
    toolbar.pack_start(&refresh_btn, false, false, 0);
    toolbar.pack_start(&add_btn, false, false, 0);
    toolbar.pack_start(&menu_btn, false, false, 0);
    main_box.pack_start(&toolbar, false, false, 0);

    let error = error_label();
    let spinner = gtk::Spinner::new();
    spinner.set_no_show_all(true);
    main_box.pack_start(&error, false, false, 0);
    main_box.pack_start(&spinner, false, false, 0);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    let tags_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    tags_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    tags_scroll.set_size_request(170, -1);
    let tags_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    tags_box.set_margin_end(6);
    tags_scroll.add(&tags_box);
    let peers_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    peers_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let peers_fb = gtk::FlowBox::new();
    peers_fb.set_valign(gtk::Align::Start);
    peers_fb.set_selection_mode(gtk::SelectionMode::None);
    peers_fb.set_row_spacing(10);
    peers_fb.set_column_spacing(10);
    peers_fb.set_max_children_per_line(4);
    peers_fb.set_margin_start(6);
    peers_scroll.add(&peers_fb);
    paned.pack1(&tags_scroll, false, false);
    paned.pack2(&peers_scroll, true, false);
    main_box.pack_start(&paned, true, true, 0);

    root.pack_start(&login_box, true, true, 0);
    root.pack_start(&main_box, true, true, 0);
    login_box.set_no_show_all(true);
    main_box.set_no_show_all(true);

    let ui = Rc::new(AbUi {
        parent: parent.clone(),
        workspace,
        open_windows,
        state: RefCell::new(AbState::default()),
        generation: Cell::new(0),
        root: root.clone(),
        login_box: login_box.clone(),
        main_box: main_box.clone(),
        book_combo: book_combo.clone(),
        combo_updating: Cell::new(false),
        perm_label,
        search: search.clone(),
        add_btn: add_btn.clone(),
        menu_box,
        error,
        spinner,
        tags_box,
        peers_fb,
    });

    {
        let ui = ui.clone();
        login_btn.connect_clicked(move |_| {
            let ui2 = ui.clone();
            account::show_login_dialog(&ui.parent, Rc::new(move || on_account_changed(&ui2)));
        });
    }
    {
        let ui = ui.clone();
        refresh_btn.connect_clicked(move |_| pull_all(&ui));
    }
    {
        let ui = ui.clone();
        add_btn.connect_clicked(move |_| show_add_id_dialog(&ui));
    }
    {
        let ui = ui.clone();
        search.connect_changed(move |_| render_peers(&ui));
    }
    {
        let ui = ui.clone();
        book_combo.connect_changed(move |c| {
            if ui.combo_updating.get() {
                return;
            }
            let Some(name) = c.active_id() else {
                return;
            };
            let loaded = {
                let mut st = ui.state.borrow_mut();
                st.current = name.to_string();
                st.selected_tags.clear();
                st.book_error.clear();
                st.current().map(|b| b.loaded).unwrap_or(false)
            };
            if loaded {
                render(&ui);
                query_onlines(&ui);
            } else {
                pull_current(&ui);
            }
        });
    }
    {
        let ui = ui.clone();
        root.connect_map(move |_| {
            if account::is_logged_in() && !ui.state.borrow().initialized {
                pull_all(&ui);
            }
        });
    }
    {
        let ui = ui.clone();
        account::add_account_listener(Rc::new(move || on_account_changed(&ui)));
    }
    render(&ui);
    root
}

fn on_account_changed(ui: &Rc<AbUi>) {
    let logged_in = account::is_logged_in();
    if !logged_in {
        ui.generation.set(ui.generation.get().wrapping_add(1));
        *ui.state.borrow_mut() = AbState::default();
        render(ui);
        return;
    }
    if !ui.state.borrow().initialized && !ui.state.borrow().loading {
        render(ui);
        if ui.root.is_mapped() {
            pull_all(ui);
        }
    }
}

fn pull_all(ui: &Rc<AbUi>) {
    if config::is_disable_ab() || !account::is_logged_in() {
        return;
    }
    let gen = ui.generation.get().wrapping_add(1);
    ui.generation.set(gen);
    let preferred = {
        let mut st = ui.state.borrow_mut();
        st.loading = true;
        st.list_error.clear();
        st.book_error.clear();
        st.current.clone()
    };
    render(ui);
    let ui = ui.clone();
    run_in_background(
        move || -> Result<(Vec<Book>, String, String), ApiError> {
            let list = pull_list()?;
            let mut books: Vec<Book> = list
                .books
                .into_iter()
                .map(|(n, k)| Book::new(n, k, list.max_peers))
                .collect();
            let current = if books.iter().any(|b| b.name == preferred) {
                preferred
            } else {
                books.first().map(|b| b.name.clone()).unwrap_or_default()
            };
            let mut book_error = String::new();
            if let Some(b) = books.iter_mut().find(|b| b.name == current) {
                match pull_book(&b.kind) {
                    Ok(d) => {
                        b.set_data(d);
                        sync_from_recent(b);
                    }
                    Err(e) => book_error = api::pull_error("pull_ab_failed_tip", &e),
                }
            }
            Ok((books, current, book_error))
        },
        move |res| {
            if ui.generation.get() != gen {
                return;
            }
            {
                let mut st = ui.state.borrow_mut();
                st.loading = false;
                st.initialized = true;
                match res {
                    Ok((books, current, book_error)) => {
                        st.books = books;
                        st.current = current;
                        st.book_error = book_error;
                        let tags: Vec<String> =
                            st.current().map(|b| b.tags.clone()).unwrap_or_default();
                        st.selected_tags
                            .retain(|t| t == UNTAGGED || tags.contains(t));
                    }
                    Err(e) => st.list_error = api::pull_error("pull_ab_failed_tip", &e),
                }
            }
            render(&ui);
            query_onlines(&ui);
        },
    );
}

fn pull_current(ui: &Rc<AbUi>) {
    let Some(mut book) = ui.state.borrow().current().cloned() else {
        return;
    };
    let gen = ui.generation.get();
    ui.state.borrow_mut().loading = true;
    render(ui);
    let ui = ui.clone();
    run_in_background(
        move || match pull_book(&book.kind) {
            Ok(d) => {
                book.set_data(d);
                sync_from_recent(&mut book);
                Ok(book)
            }
            Err(e) => Err((book.name.clone(), api::pull_error("pull_ab_failed_tip", &e))),
        },
        move |res| {
            if ui.generation.get() != gen {
                return;
            }
            {
                let mut st = ui.state.borrow_mut();
                st.loading = false;
                match res {
                    Ok(book) => {
                        if let Some(b) = st.books.iter_mut().find(|b| b.name == book.name) {
                            *b = book;
                        }
                    }
                    Err((name, e)) if name == st.current => st.book_error = e,
                    Err(_) => {}
                }
            }
            render(&ui);
            query_onlines(&ui);
        },
    );
}

fn query_onlines(ui: &Rc<AbUi>) {
    let ids: Vec<String> = ui
        .state
        .borrow()
        .current()
        .map(|b| b.peers.iter().map(|p| p.id.clone()).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    let gen = ui.generation.get();
    let ui = ui.clone();
    run_in_background(
        move || api::query_onlines(ids),
        move |onlines| {
            if ui.generation.get() == gen {
                ui.state.borrow_mut().onlines.extend(onlines);
                render_peers(&ui);
            }
        },
    );
}

/// Runs `op` on the named book, then reloads that book from the server.
fn run_op(
    ui: &Rc<AbUi>,
    book_name: &str,
    op: AbOp,
    on_done: Option<Rc<dyn Fn(Result<(), String>)>>,
) {
    let Some(mut book) = ui
        .state
        .borrow()
        .books
        .iter()
        .find(|b| b.name == book_name)
        .cloned()
    else {
        return;
    };
    let gen = ui.generation.get();
    ui.state.borrow_mut().loading = true;
    render(ui);
    let ui = ui.clone();
    run_in_background(
        move || {
            let res = apply_op(&mut book, op);
            if let Ok(d) = pull_book(&book.kind) {
                book.set_data(d);
            }
            (res, book)
        },
        move |(res, book)| {
            if ui.generation.get() != gen {
                return;
            }
            {
                let mut st = ui.state.borrow_mut();
                st.loading = false;
                if let Some(b) = st.books.iter_mut().find(|b| b.name == book.name) {
                    *b = book;
                }
                let tags: Vec<String> = st.current().map(|b| b.tags.clone()).unwrap_or_default();
                st.selected_tags
                    .retain(|t| t == UNTAGGED || tags.contains(t));
                if let Err(e) = &res {
                    st.book_error = e.clone();
                }
            }
            render(&ui);
            if let Some(f) = on_done {
                f(res);
            }
        },
    );
}

fn render(ui: &Rc<AbUi>) {
    let logged_in = account::is_logged_in();
    show_only(&ui.login_box, !logged_in);
    show_only(&ui.main_box, logged_in);
    if !logged_in {
        return;
    }
    let st = ui.state.borrow();
    if st.loading {
        ui.spinner.show();
        ui.spinner.start();
    } else {
        ui.spinner.stop();
        ui.spinner.hide();
    }
    let err = if !st.list_error.is_empty() {
        st.list_error.clone()
    } else {
        st.book_error.clone()
    };
    set_error(&ui.error, &err);

    ui.combo_updating.set(true);
    ui.book_combo.remove_all();
    for b in &st.books {
        ui.book_combo.append(Some(&b.name), &book_label(&b.name));
    }
    ui.book_combo.set_active_id(Some(&st.current));
    ui.book_combo.set_visible(st.books.len() > 1);
    ui.combo_updating.set(false);

    let book = st.current();
    let can_write = book.map(Book::can_write).unwrap_or(false);
    ui.add_btn.set_visible(can_write);
    ui.perm_label.set_text(&match book.and_then(Book::rule) {
        _ if book.map(Book::is_legacy).unwrap_or(true) => String::new(),
        None => tr("Personal"),
        Some(RULE_READ_WRITE) => tr("Read/Write"),
        Some(RULE_FULL_CONTROL) => tr("Full Control"),
        Some(_) => tr("Read-only"),
    });
    drop(st);
    render_menu(ui);
    render_tags(ui);
    render_peers(ui);
}

/// `show_all` skips widgets marked `no_show_all`, so reveal the box and its children explicitly.
pub(crate) fn show_only(b: &gtk::Box, visible: bool) {
    if visible {
        b.show();
        for c in b.children() {
            c.show_all();
        }
    } else {
        b.hide();
    }
}

fn menu_item(menu: &gtk::Box, label: &str, f: impl Fn() + 'static) {
    let btn = gtk::Button::with_label(label);
    btn.set_relief(gtk::ReliefStyle::None);
    if let Some(lbl) = btn.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
        lbl.set_xalign(0.0);
    }
    btn.connect_clicked(move |b| {
        if let Some(p) = b.ancestor(gtk::Popover::static_type()) {
            if let Ok(p) = p.downcast::<gtk::Popover>() {
                p.popdown();
            }
        }
        f();
    });
    menu.pack_start(&btn, false, false, 0);
}

fn menu_check(menu: &gtk::Box, label: &str, key: &'static str, f: impl Fn() + 'static) {
    let chk = gtk::CheckButton::with_label(label);
    chk.set_active(local_bool(key));
    chk.connect_toggled(move |c| {
        set_local_bool(key, c.is_active());
        f();
    });
    menu.pack_start(&chk, false, false, 0);
}

fn render_menu(ui: &Rc<AbUi>) {
    for c in ui.menu_box.children() {
        ui.menu_box.remove(&c);
    }
    let (can_write, legacy) = {
        let st = ui.state.borrow();
        let b = st.current();
        (
            b.map(Book::can_write).unwrap_or(false),
            b.map(Book::is_legacy).unwrap_or(true),
        )
    };
    let menu = &ui.menu_box;
    if can_write {
        let u = ui.clone();
        menu_item(menu, &tr("Add ID"), move || show_add_id_dialog(&u));
        let u = ui.clone();
        menu_item(menu, &tr("Add Tag"), move || show_add_tag_dialog(&u));
    }
    {
        let u = ui.clone();
        menu_item(menu, &tr("Unselect all tags"), move || {
            u.state.borrow_mut().selected_tags.clear();
            render_tags(&u);
            render_peers(&u);
        });
    }
    if legacy {
        let u = ui.clone();
        menu_check(menu, &tr("Sort tags"), OPTION_SORT_TAGS, move || {
            render_tags(&u)
        });
    }
    if can_write {
        let u = ui.clone();
        menu_check(
            menu,
            &tr("Sync with recent sessions"),
            OPTION_SYNC_RECENT,
            move || {
                if local_bool(OPTION_SYNC_RECENT) {
                    pull_current(&u);
                }
            },
        );
    }
    {
        let u = ui.clone();
        menu_check(
            menu,
            &tr("Filter by intersection"),
            OPTION_FILTER_INTERSECTION,
            move || render_peers(&u),
        );
    }
    if !legacy && can_write {
        menu.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            2,
        );
        let u = ui.clone();
        menu_item(menu, &tr("ab_web_console_tip"), move || {
            account::open_url(&u.parent, &ui_interface::get_api_server());
        });
    }
    menu.show_all();
}

fn tag_dot(color: i64) -> gtk::Label {
    let dot = gtk::Label::new(None);
    dot.set_markup(&format!(
        "<span foreground=\"{}\">●</span>",
        css_color(color)
    ));
    dot
}

fn render_tags(ui: &Rc<AbUi>) {
    for c in ui.tags_box.children() {
        ui.tags_box.remove(&c);
    }
    let st = ui.state.borrow();
    let Some(book) = st.current() else {
        return;
    };
    let can_write = book.can_write();
    let mut names = vec![UNTAGGED.to_owned()];
    names.extend(book.display_tags());
    for name in names {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let btn = gtk::ToggleButton::new();
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        if name != UNTAGGED {
            inner.pack_start(&tag_dot(book.color_of(&name)), false, false, 0);
        }
        let lbl = gtk::Label::new(Some(&if name == UNTAGGED {
            tr(UNTAGGED)
        } else {
            name.clone()
        }));
        lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        lbl.set_xalign(0.0);
        inner.pack_start(&lbl, true, true, 0);
        btn.add(&inner);
        btn.set_active(st.selected_tags.contains(&name));
        {
            let (ui, name) = (ui.clone(), name.clone());
            btn.connect_toggled(move |b| {
                {
                    let mut st = ui.state.borrow_mut();
                    st.selected_tags.retain(|t| *t != name);
                    if b.is_active() {
                        st.selected_tags.push(name.clone());
                    }
                }
                render_peers(&ui);
            });
        }
        row.pack_start(&btn, true, true, 0);
        if can_write && name != UNTAGGED {
            row.pack_start(&tag_menu_button(ui, &name), false, false, 0);
        }
        ui.tags_box.pack_start(&row, false, false, 0);
    }
    ui.tags_box.show_all();
}

fn tag_menu_button(ui: &Rc<AbUi>, tag: &str) -> gtk::MenuButton {
    let mb = gtk::MenuButton::new();
    mb.set_label("⋮");
    mb.set_relief(gtk::ReliefStyle::None);
    let pop = gtk::Popover::new(Some(&mb));
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    menu.set_margin_top(6);
    menu.set_margin_bottom(6);
    menu.set_margin_start(6);
    menu.set_margin_end(6);
    {
        let (ui, tag) = (ui.clone(), tag.to_owned());
        menu_item(&menu, &tr("Rename"), move || {
            let (ui2, old) = (ui.clone(), tag.clone());
            prompt_text(&ui.parent, &tr("Rename"), &tag, false, move |new| {
                let new = new.trim().to_owned();
                if new.is_empty() || new == old {
                    return;
                }
                let book = ui2.state.borrow().current.clone();
                {
                    let mut st = ui2.state.borrow_mut();
                    for t in st.selected_tags.iter_mut().filter(|t| **t == old) {
                        *t = new.clone();
                    }
                }
                run_op(&ui2, &book, AbOp::RenameTag(old.clone(), new), None);
            });
        });
    }
    {
        let (ui, tag) = (ui.clone(), tag.to_owned());
        menu_item(&menu, &tr("Change Color"), move || {
            let dlg = gtk::ColorChooserDialog::new(Some(&tr("Change Color")), Some(&ui.parent));
            if let Some(c) = ui.state.borrow().current().map(|b| b.color_of(&tag)) {
                dlg.set_rgba(&gtk::gdk::RGBA::new(
                    ((c >> 16) & 0xFF) as f64 / 255.0,
                    ((c >> 8) & 0xFF) as f64 / 255.0,
                    (c & 0xFF) as f64 / 255.0,
                    1.0,
                ));
            }
            let (ui, tag) = (ui.clone(), tag.clone());
            dlg.connect_response(move |d, resp| {
                if resp == gtk::ResponseType::Ok {
                    let c = d.rgba();
                    let to = |v: f64| ((v * 255.0).round() as i64).clamp(0, 255);
                    let argb =
                        0xFF00_0000 | (to(c.red()) << 16) | (to(c.green()) << 8) | to(c.blue());
                    let book = ui.state.borrow().current.clone();
                    run_op(&ui, &book, AbOp::SetTagColor(tag.clone(), argb), None);
                }
                d.close();
            });
            dlg.show_all();
        });
    }
    {
        let (ui, tag) = (ui.clone(), tag.to_owned());
        menu_item(&menu, &tr("Delete"), move || {
            let (ui2, tag2) = (ui.clone(), tag.clone());
            confirm(&ui.parent, &tr("Confirm Delete"), move || {
                ui2.state.borrow_mut().selected_tags.retain(|t| *t != tag2);
                let book = ui2.state.borrow().current.clone();
                run_op(&ui2, &book, AbOp::DeleteTag(tag2.clone()), None);
            });
        });
    }
    menu.show_all();
    pop.add(&menu);
    mb.set_popover(Some(&pop));
    mb
}

fn render_peers(ui: &Rc<AbUi>) {
    for c in ui.peers_fb.children() {
        ui.peers_fb.remove(&c);
    }
    let st = ui.state.borrow();
    let Some(book) = st.current() else {
        return;
    };
    let search = ui.search.text().trim().to_owned();
    let intersection = local_bool(OPTION_FILTER_INTERSECTION);
    let peers: Vec<AbPeer> = book
        .peers
        .iter()
        .filter(|p| peer_matches(p, &st.selected_tags, intersection, &search))
        .cloned()
        .collect();
    if peers.is_empty() && !st.loading {
        let empty = gtk::Label::new(Some(&tr("Empty")));
        empty.set_margin_top(24);
        ui.peers_fb.add(&empty);
    }
    for p in peers {
        let online = st.onlines.contains(&p.id);
        let colors: Vec<(String, i64)> = p
            .tags
            .iter()
            .map(|t| (t.clone(), book.color_of(t)))
            .collect();
        let card = build_peer_card(ui, book, &p, online, &colors);
        ui.peers_fb.add(&card);
    }
    drop(st);
    ui.peers_fb.show_all();
}

/// Card shared by the address book and the accessible devices tab.
pub(crate) fn peer_card_base(
    title: &str,
    id: &str,
    platform: &str,
    online: bool,
    subtitle: &str,
) -> (gtk::Box, gtk::Box) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.style_context().add_class("rd-peer-card");
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let dot = gtk::Label::new(None);
    dot.set_markup(&format!(
        "<span foreground=\"{}\">●</span>",
        if online { "#2e7d32" } else { "#9e9e9e" }
    ));
    header.pack_start(&dot, false, false, 0);
    let title_lbl = gtk::Label::new(Some(title));
    title_lbl.set_halign(gtk::Align::Start);
    title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_lbl.set_max_width_chars(20);
    header.pack_start(&title_lbl, true, true, 0);
    if !platform.is_empty() {
        let badge = gtk::Label::new(Some(platform));
        badge.style_context().add_class("rd-peer-badge");
        header.pack_start(&badge, false, false, 0);
    }
    card.pack_start(&header, false, false, 0);
    let id_lbl = gtk::Label::new(Some(&format_id(id)));
    id_lbl.set_halign(gtk::Align::Start);
    id_lbl.set_selectable(true);
    id_lbl.style_context().add_class("rd-section-title");
    card.pack_start(&id_lbl, false, false, 0);
    if !subtitle.is_empty() {
        let sub = gtk::Label::new(Some(subtitle));
        sub.set_halign(gtk::Align::Start);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sub.set_max_width_chars(24);
        sub.style_context().add_class("rd-section-title");
        card.pack_start(&sub, false, false, 0);
    }
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    card.pack_end(&actions, false, false, 0);
    (card, actions)
}

pub(crate) fn add_connect_buttons(
    actions: &gtk::Box,
    workspace: &RemoteWorkspace,
    open_windows: &Rc<Cell<usize>>,
    id: &str,
    before_connect: Rc<dyn Fn() -> Option<String>>,
) {
    let connect_btn = gtk::Button::with_label(&tr("Connect"));
    connect_btn.style_context().add_class("rd-primary-btn");
    let files_btn = gtk::Button::new();
    files_btn.set_image(Some(&gtk::Image::from_icon_name(
        Some("network-transmit-receive-symbolic"),
        gtk::IconSize::Button,
    )));
    files_btn.set_always_show_image(true);
    files_btn.set_tooltip_text(Some(&tr("Transfer file")));
    {
        let (ws, id, f) = (workspace.clone(), id.to_owned(), before_connect.clone());
        connect_btn.connect_clicked(move |_| ws.open_session(id.clone(), f()));
    }
    {
        let (ow, id) = (open_windows.clone(), id.to_owned());
        files_btn.connect_clicked(move |_| {
            open_file_transfer_window(id.clone(), before_connect(), ow.clone())
        });
    }
    actions.pack_start(&connect_btn, true, true, 0);
    actions.pack_start(&files_btn, false, false, 0);
}

fn build_peer_card(
    ui: &Rc<AbUi>,
    book: &Book,
    p: &AbPeer,
    online: bool,
    tag_colors: &[(String, i64)],
) -> gtk::Box {
    let (card, actions) = peer_card_base(&p.title(), &p.id, &p.platform, online, "");
    if !tag_colors.is_empty() {
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for (t, c) in tag_colors.iter().take(4) {
            let chip = gtk::Label::new(None);
            chip.set_markup(&format!(
                "<span foreground=\"{}\">●</span> {}",
                css_color(*c),
                glib::markup_escape_text(t)
            ));
            chip.set_ellipsize(gtk::pango::EllipsizeMode::End);
            chips.pack_start(&chip, false, false, 0);
        }
        card.pack_start(&chips, false, false, 0);
    }
    let shared_password = match &book.kind {
        AbKind::Shared {
            default_password, ..
        } => Some(if p.password.is_empty() {
            default_password.clone()
        } else {
            p.password.clone()
        })
        .filter(|s| !s.is_empty()),
        _ => None,
    };
    let before_connect: Rc<dyn Fn() -> Option<String>> = {
        let (id, alias) = (p.id.clone(), p.alias.clone());
        Rc::new(move || {
            if !alias.is_empty()
                && ui_interface::get_peer_option(id.clone(), "alias".to_owned()).is_empty()
            {
                ui_interface::set_peer_option(id.clone(), "alias".to_owned(), alias.clone());
            }
            shared_password.clone()
        })
    };
    add_connect_buttons(
        &actions,
        &ui.workspace,
        &ui.open_windows,
        &p.id,
        before_connect,
    );
    actions.pack_start(&peer_menu_button(ui, book, p), false, false, 0);
    card
}

fn peer_menu_button(ui: &Rc<AbUi>, book: &Book, p: &AbPeer) -> gtk::MenuButton {
    let mb = gtk::MenuButton::new();
    mb.set_label("⋮");
    mb.set_relief(gtk::ReliefStyle::None);
    let pop = gtk::Popover::new(Some(&mb));
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    menu.set_margin_top(6);
    menu.set_margin_bottom(6);
    menu.set_margin_start(6);
    menu.set_margin_end(6);
    let book_name = book.name.clone();
    let id = p.id.clone();
    let update = |ui: &Rc<AbUi>, book: &str, id: &str, key: &str, value: Value| {
        let mut m = Map::new();
        m.insert("id".to_owned(), json!(id));
        m.insert(key.to_owned(), value);
        run_op(ui, book, AbOp::UpdatePeer(m), None);
    };
    if book.can_write() {
        {
            let (ui, b, id, alias) = (ui.clone(), book_name.clone(), id.clone(), p.alias.clone());
            menu_item(&menu, &tr("Rename"), move || {
                let (ui2, b, id) = (ui.clone(), b.clone(), id.clone());
                prompt_text(&ui.parent, &tr("Rename"), &alias, false, move |new| {
                    let new = new.trim().to_owned();
                    ui_interface::set_peer_option(id.clone(), "alias".to_owned(), new.clone());
                    update(&ui2, &b, &id, "alias", json!(new));
                });
            });
        }
        if book.is_personal() && !book.is_legacy() && !p.hash.is_empty() {
            let (ui, b, id) = (ui.clone(), book_name.clone(), id.clone());
            menu_item(&menu, &tr("Forget Password"), move || {
                update(&ui, &b, &id, "hash", json!(""));
            });
        }
        if !book.is_personal() {
            let (ui, b, id) = (ui.clone(), book_name.clone(), id.clone());
            menu_item(&menu, &tr("Set shared password"), move || {
                let (ui2, b, id) = (ui.clone(), b.clone(), id.clone());
                prompt_password(&ui.parent, &tr("Set shared password"), move |pw| {
                    update(&ui2, &b, &id, "password", json!(pw));
                });
            });
        }
        if !book.tags.is_empty() {
            let (ui, b, id, cur, all) = (
                ui.clone(),
                book_name.clone(),
                id.clone(),
                p.tags.clone(),
                book.display_tags(),
            );
            menu_item(&menu, &tr("Edit Tag"), move || {
                let (ui2, b, id) = (ui.clone(), b.clone(), id.clone());
                prompt_tags(&ui.parent, &all, &cur, move |tags| {
                    update(&ui2, &b, &id, "tags", json!(tags));
                });
            });
        }
        if !book.is_legacy() {
            let (ui, b, id, note) = (ui.clone(), book_name.clone(), id.clone(), p.note.clone());
            menu_item(&menu, &tr("Edit note"), move || {
                let (ui2, b, id) = (ui.clone(), b.clone(), id.clone());
                prompt_text(&ui.parent, &tr("Edit note"), &note, true, move |new| {
                    update(&ui2, &b, &id, "note", json!(new));
                });
            });
        }
    }
    let others = ui.state.borrow().writable_others();
    if !others.is_empty() {
        let (ui, peer) = (ui.clone(), p.clone());
        menu_item(&menu, &tr("Add to address book"), move || {
            let (ui2, peer) = (ui.clone(), peer.clone());
            prompt_choice(
                &ui.parent,
                &tr("Add to address book"),
                &others,
                move |target| {
                    let mut m = Map::new();
                    m.insert("id".to_owned(), json!(peer.id));
                    m.insert("alias".to_owned(), json!(peer.alias));
                    m.insert("username".to_owned(), json!(peer.username));
                    m.insert("hostname".to_owned(), json!(peer.hostname));
                    m.insert("platform".to_owned(), json!(peer.platform));
                    m.insert("tags".to_owned(), json!(peer.tags));
                    if !peer.hash.is_empty() {
                        m.insert("hash".to_owned(), json!(peer.hash));
                    }
                    if !peer.password.is_empty() {
                        m.insert("password".to_owned(), json!(peer.password));
                    }
                    if !peer.note.is_empty() {
                        m.insert("note".to_owned(), json!(peer.note));
                    }
                    let ui3 = ui2.clone();
                    let target_c = target.clone();
                    ensure_loaded(&ui2, &target, move || {
                        run_op(&ui3, &target_c, AbOp::AddPeer(m.clone()), None);
                    });
                },
            );
        });
    }
    if book.can_write() {
        menu.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            2,
        );
        let (ui, b, id) = (ui.clone(), book_name, id);
        menu_item(&menu, &tr("Delete"), move || {
            let (ui2, b, id) = (ui.clone(), b.clone(), id.clone());
            confirm(&ui.parent, &tr("Confirm Delete"), move || {
                run_op(&ui2, &b, AbOp::DeletePeers(vec![id.clone()]), None);
            });
        });
    }
    menu.show_all();
    pop.add(&menu);
    mb.set_popover(Some(&pop));
    mb
}

/// Loads `name` first when it has never been pulled, so its peer list and
/// tags are known before a change is applied to it.
fn ensure_loaded(ui: &Rc<AbUi>, name: &str, then: impl Fn() + 'static) {
    let Some(mut book) = ui
        .state
        .borrow()
        .books
        .iter()
        .find(|b| b.name == name)
        .cloned()
    else {
        return;
    };
    if book.loaded {
        then();
        return;
    }
    let ui = ui.clone();
    run_in_background(
        move || {
            if let Ok(d) = pull_book(&book.kind) {
                book.set_data(d);
            }
            book
        },
        move |book| {
            if let Some(b) = ui
                .state
                .borrow_mut()
                .books
                .iter_mut()
                .find(|b| b.name == book.name)
            {
                *b = book;
            }
            then();
        },
    );
}

fn dialog(parent: &gtk::Window, title: &str) -> gtk::Dialog {
    let dlg = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dlg.set_default_response(gtk::ResponseType::Ok);
    dlg.set_default_size(360, -1);
    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(14);
    c.set_margin_end(14);
    dlg
}

fn prompt_text(
    parent: &gtk::Window,
    title: &str,
    initial: &str,
    multiline: bool,
    on_ok: impl Fn(String) + 'static,
) {
    let dlg = dialog(parent, title);
    let c = dlg.content_area();
    let get_text: Box<dyn Fn() -> String> = if multiline {
        let view = gtk::TextView::new();
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_size_request(-1, 120);
        let buf = view.buffer();
        if let Some(b) = &buf {
            b.set_text(initial);
        }
        let frame = gtk::Frame::new(None);
        frame.add(&view);
        c.pack_start(&frame, true, true, 0);
        Box::new(move || {
            buf.as_ref()
                .and_then(|b| b.text(&b.start_iter(), &b.end_iter(), false))
                .map(|s| s.to_string())
                .unwrap_or_default()
        })
    } else {
        let entry = gtk::Entry::new();
        entry.set_text(initial);
        entry.set_activates_default(true);
        c.pack_start(&entry, false, false, 0);
        Box::new(move || entry.text().to_string())
    };
    dlg.connect_response(move |d, resp| {
        if resp == gtk::ResponseType::Ok {
            on_ok(get_text());
        }
        d.close();
    });
    dlg.show_all();
}

fn prompt_password(parent: &gtk::Window, title: &str, on_ok: impl Fn(String) + 'static) {
    let dlg = dialog(parent, title);
    let entry = gtk::Entry::new();
    entry.set_visibility(false);
    entry.set_activates_default(true);
    entry.set_placeholder_text(Some(&tr("Password")));
    let show = gtk::CheckButton::with_label(&tr("Show"));
    {
        let e = entry.clone();
        show.connect_toggled(move |b| e.set_visibility(b.is_active()));
    }
    dlg.content_area().pack_start(&entry, false, false, 0);
    dlg.content_area().pack_start(&show, false, false, 0);
    dlg.connect_response(move |d, resp| {
        if resp == gtk::ResponseType::Ok {
            on_ok(entry.text().to_string());
        }
        d.close();
    });
    dlg.show_all();
}

fn tag_checks(
    container: &gtk::Box,
    all: &[String],
    selected: &[String],
) -> Vec<(String, gtk::CheckButton)> {
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_max_children_per_line(3);
    let checks: Vec<(String, gtk::CheckButton)> = all
        .iter()
        .map(|t| {
            let chk = gtk::CheckButton::with_label(t);
            chk.set_active(selected.contains(t));
            flow.add(&chk);
            (t.clone(), chk)
        })
        .collect();
    container.pack_start(&flow, false, false, 0);
    checks
}

fn prompt_tags(
    parent: &gtk::Window,
    all: &[String],
    selected: &[String],
    on_ok: impl Fn(Vec<String>) + 'static,
) {
    let dlg = dialog(parent, &tr("Edit Tag"));
    let checks = tag_checks(&dlg.content_area(), all, selected);
    dlg.connect_response(move |d, resp| {
        if resp == gtk::ResponseType::Ok {
            on_ok(
                checks
                    .iter()
                    .filter(|(_, c)| c.is_active())
                    .map(|(t, _)| t.clone())
                    .collect(),
            );
        }
        d.close();
    });
    dlg.show_all();
}

fn prompt_choice(
    parent: &gtk::Window,
    title: &str,
    choices: &[String],
    on_ok: impl Fn(String) + 'static,
) {
    let dlg = dialog(parent, title);
    let combo = gtk::ComboBoxText::new();
    for c in choices {
        combo.append(Some(c), &book_label(c));
    }
    combo.set_active(Some(0));
    dlg.content_area().pack_start(&combo, false, false, 0);
    dlg.connect_response(move |d, resp| {
        if resp == gtk::ResponseType::Ok {
            if let Some(id) = combo.active_id() {
                on_ok(id.to_string());
            }
        }
        d.close();
    });
    dlg.show_all();
}

fn confirm(parent: &gtk::Window, text: &str, on_ok: impl Fn() + 'static) {
    let dlg = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        text,
    );
    dlg.add_button(&tr("Cancel"), gtk::ResponseType::Cancel);
    dlg.add_button(&tr("OK"), gtk::ResponseType::Ok);
    dlg.connect_response(move |d, resp| {
        d.close();
        if resp == gtk::ResponseType::Ok {
            on_ok();
        }
    });
    dlg.show_all();
}

fn show_add_tag_dialog(ui: &Rc<AbUi>) {
    let ui2 = ui.clone();
    prompt_text(&ui.parent, &tr("Add Tag"), "", false, move |text| {
        let mut tags: Vec<String> = Vec::new();
        for t in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
            if !t.is_empty() && !tags.iter().any(|e| e == t) {
                tags.push(t.to_owned());
            }
        }
        if tags.is_empty() {
            return;
        }
        let book = ui2.state.borrow().current.clone();
        run_op(&ui2, &book, AbOp::AddTags(tags), None);
    });
}

fn show_add_id_dialog(ui: &Rc<AbUi>) {
    let (book_name, shared, all_tags, full) = {
        let st = ui.state.borrow();
        let Some(b) = st.current() else {
            return;
        };
        (
            b.name.clone(),
            !b.is_personal(),
            b.display_tags(),
            b.is_full(),
        )
    };
    if full {
        let ui2 = ui.clone();
        ui2.state.borrow_mut().book_error = tr("exceed_max_devices");
        render(ui);
        return;
    }
    let dlg = dialog(&ui.parent, &tr("Add ID"));
    let c = dlg.content_area();
    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(8);
    let id_entry = gtk::Entry::new();
    id_entry.set_hexpand(true);
    let alias_entry = gtk::Entry::new();
    let pw_entry = gtk::Entry::new();
    pw_entry.set_visibility(false);
    let note_entry = gtk::Entry::new();
    let mut rows: Vec<(&str, &gtk::Entry)> = vec![("ID", &id_entry), ("Alias", &alias_entry)];
    if shared {
        rows.push(("Password", &pw_entry));
    }
    rows.push(("Note", &note_entry));
    for (i, (label, entry)) in rows.iter().enumerate() {
        let lbl = gtk::Label::new(Some(&format!("{}:", tr(label))));
        lbl.set_halign(gtk::Align::End);
        grid.attach(&lbl, 0, i as i32, 1, 1);
        grid.attach(*entry, 1, i as i32, 1, 1);
    }
    c.pack_start(&grid, false, false, 0);
    let checks = if all_tags.is_empty() {
        Vec::new()
    } else {
        let lbl = gtk::Label::new(Some(&tr("Tags")));
        lbl.set_halign(gtk::Align::Start);
        c.pack_start(&lbl, false, false, 0);
        tag_checks(&c, &all_tags, &[])
    };
    let err = error_label();
    c.pack_start(&err, false, false, 0);
    let ui = ui.clone();
    dlg.connect_response(move |d, resp| {
        if resp != gtk::ResponseType::Ok {
            d.close();
            return;
        }
        let id: String = id_entry
            .text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if id.is_empty() {
            d.close();
            return;
        }
        let exists = ui
            .state
            .borrow()
            .books
            .iter()
            .find(|b| b.name == book_name)
            .map(|b| b.peers.iter().any(|p| p.id == id))
            .unwrap_or(false);
        if exists {
            set_error(&err, &tr("Already exists"));
            return;
        }
        let mut m = Map::new();
        m.insert("id".to_owned(), json!(id));
        m.insert("alias".to_owned(), json!(alias_entry.text().trim()));
        m.insert(
            "tags".to_owned(),
            json!(checks
                .iter()
                .filter(|(_, c)| c.is_active())
                .map(|(t, _)| t.clone())
                .collect::<Vec<_>>()),
        );
        let pw = pw_entry.text().to_string();
        if shared && !pw.is_empty() {
            m.insert("password".to_owned(), json!(pw));
        }
        let note = note_entry.text().to_string();
        if !note.is_empty() {
            m.insert("note".to_owned(), json!(note));
        }
        d.set_response_sensitive(gtk::ResponseType::Ok, false);
        let (d2, err2) = (d.clone(), err.clone());
        run_op(
            &ui,
            &book_name,
            AbOp::AddPeer(m),
            Some(Rc::new(move |res| match res {
                Ok(()) => d2.close(),
                Err(e) => {
                    set_error(&err2, &e);
                    d2.set_response_sensitive(gtk::ResponseType::Ok, true);
                }
            })),
        );
    });
    dlg.show_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str, tags: &[&str]) -> AbPeer {
        AbPeer {
            id: id.to_owned(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn tag_filter_matches_official_union_intersection_and_untagged() {
        let p = peer("1", &["a", "b"]);
        let none = peer("2", &[]);
        let sel = vec!["a".to_owned(), "c".to_owned()];
        assert!(peer_matches(&p, &sel, false, ""));
        assert!(!peer_matches(&p, &sel, true, ""));
        assert!(peer_matches(&none, &[UNTAGGED.to_owned()], false, ""));
        assert!(!peer_matches(&p, &[UNTAGGED.to_owned()], false, ""));
        assert!(peer_matches(&p, &[], false, "1"));
        assert!(!peer_matches(&p, &[], false, "zzz"));
    }

    #[test]
    fn tag_colors_follow_official_palette() {
        assert_eq!(tag_color_for("Red", &[]), 0xFFF44336);
        assert_eq!(tag_color_for("yellow", &[]), TAG_YELLOW);
        let first = tag_color_for("work", &[]);
        assert_ne!(tag_color_for("work", &[first]), first);
    }

    #[test]
    fn legacy_tag_colors_accept_string_or_object() {
        let s = parse_tag_colors(&json!("{\"a\": 1}"));
        assert_eq!(s.get("a"), Some(&1));
        let o = parse_tag_colors(&json!({"b": 2}));
        assert_eq!(o.get("b"), Some(&2));
    }
}
