//! The browser in the page: a connection to a hypereffect server, and the
//! rendered session. Runs only in the browser (feature `hydrate`); the server
//! renders a placeholder.
//!
//! The welcome page and the toolbar's menu open addresses in this page, each
//! in a new history entry, so Back returns to the previous address or the
//! welcome page. Opening an address opens a
//! connection (HTTP with SSE over fetch, or a
//! remote wasm app run by the browser); when it opens the page sends `hello`
//! and from then on feeds every message to the [`Client`]. When the transport
//! closes the last state stays on screen with controls disabled, and a banner
//! offers to reconnect. The app's `log` messages appear as toasts over the
//! page; the debug ones go to the console.
//!
//! The identity is kept in `localStorage`, and so are the history and the
//! favorites ([`crate::store`]), which the welcome page and the toolbar's
//! menu list, or the demo apps while the history is empty. The metadata the app sends gives the page its title and icon,
//! and its entries there theirs. `?url=<address>` opens an address, and so does
//! `?link=<address>`, which is where the page has the browser send
//! `web+hyperb://` links once the user lets it handle them.

use crate::render::Children;
use crate::store;
use hyperb_core::address;
use hyperb_core::hypereffect::client::{Client, PickedFile};
use hyperb_core::hypereffect::{Component, LogType, Value};
use hyperb_core::identity::Identity;
use hyperb_core::library::{self, DEMOS, Entry, Library};
use hyperb_core::net::{Connection, Event};
use leptos::ev;
use leptos::logging::warn;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::Title;
use std::collections::HashMap;
use std::time::Duration;
use url::Url;
use wasm_bindgen::JsCast;

const IDENTITY_KEY: &str = "hyperb.identity";
/// How many log toasts to keep on screen at once; older ones go first.
const MAX_NOTICES: usize = 3;

/// One `log` message from the app, shown as a toast until it goes away.
#[derive(Clone, PartialEq)]
struct Notice {
    id: u64,
    summary: String,
    detail: Option<String>,
    kind: LogType,
}

#[derive(Clone, PartialEq)]
pub enum State {
    Connecting,
    Open,
    Closed(Option<String>),
}

/// The session, shared by every component of the page. All fields are arena
/// handles, so it is `Copy`.
#[derive(Clone, Copy)]
pub struct Ctx {
    client: StoredValue<Client, LocalStorage>,
    conn: StoredValue<Option<Connection>, LocalStorage>,
    identity: StoredValue<Identity>,
    /// Bumped on every connect, so events from replaced connections are dropped.
    generation: StoredValue<u64>,
    pub url: RwSignal<Option<Url>>,
    pub state: RwSignal<Option<State>>,
    /// Bumped whenever the client reports changes; read it to track the client.
    version: RwSignal<u64>,
    /// The selected tab of `tabs` elements without `bind`.
    pub local_tabs: RwSignal<HashMap<String, String>>,
    /// Log messages from the app, newest last.
    notices: RwSignal<Vec<Notice>>,
    /// The id of the next notice.
    next_notice: StoredValue<u64>,
    /// History and favorites, as last stored.
    library: RwSignal<Library>,
    /// The title and icon of `url`, from its library entry until the app
    /// sends metadata.
    entry: RwSignal<Option<Entry>>,
}

impl Ctx {
    fn new() -> Self {
        Ctx {
            client: StoredValue::new_local(Client::new()),
            conn: StoredValue::new_local(None),
            identity: StoredValue::new(load_identity()),
            generation: StoredValue::new(0),
            url: RwSignal::new(None),
            state: RwSignal::new(None),
            version: RwSignal::new(0),
            local_tabs: RwSignal::new(HashMap::new()),
            notices: RwSignal::new(Vec::new()),
            next_notice: StoredValue::new(0),
            library: RwSignal::new(store::load()),
            entry: RwSignal::new(None),
        }
    }

    /// Reads the client, tracking its changes.
    pub fn with<T>(self, f: impl FnOnce(&Client) -> T) -> T {
        self.version.track();
        self.client.with_value(f)
    }

    pub fn connected(self) -> bool {
        self.with(Client::is_connected)
    }

    /// Connects to what the user typed or picked, or to a link, which
    /// cannot open local files.
    pub fn navigate(self, input: &str, link: bool) -> Result<(), String> {
        let url = if link {
            address::from_link(input)
        } else {
            address::normalize(input)
        };
        let url = url.map_err(|e| format!("Invalid address: {e}"))?;
        let lib = store::update(|l, now| l.visit(&url, now));
        let entry = lib.entry(&url).cloned();
        self.entry
            .set(Some(entry.unwrap_or_else(|| Entry::new(&url, 0))));
        self.library.set(lib);
        self.connect(url);
        Ok(())
    }

    fn is_favorite(self) -> bool {
        let url = self.url.get();
        self.library
            .with(|l| url.is_some_and(|u| l.is_favorite(&u)))
    }

    /// Adds `url` to the favorites or removes it. A new favorite wasm app
    /// is downloaded to be kept; a module no favorite runs is deleted.
    fn set_favorite(self, url: &Url, on: bool) {
        let lib = store::update(|l, now| l.set_favorite(url, on, now));
        if on && lib.keeps_module(url) {
            store::download(url.clone());
        }
        if !on {
            spawn_local(store::prune(lib.clone()));
        }
        self.library.set(lib);
    }

    /// Closes the connection when the page is hidden: a page kept in the
    /// back/forward cache would otherwise hold its session open, frozen.
    fn suspend(self) {
        if self.conn.try_update_value(Option::take).flatten().is_some() {
            self.generation.update_value(|g| *g += 1);
            self.client.update_value(Client::close);
            self.state.set(Some(State::Closed(None)));
            self.refresh();
        }
    }

    /// Closes the session and goes back to the welcome page.
    fn leave(self) {
        self.generation.update_value(|g| *g += 1);
        self.client.update_value(Client::close);
        self.conn.set_value(None);
        self.url.set(None);
        self.entry.set(None);
        self.state.set(None);
        self.notices.set(Vec::new());
        self.refresh();
    }

    pub fn reload(self) {
        if let Some(url) = self.url.get_untracked() {
            self.connect(url);
        }
    }

    fn connect(self, url: Url) {
        // Until the new transport opens, nothing may be sent: hello must come first.
        self.client.update_value(Client::close);
        self.conn.set_value(None);
        self.generation.update_value(|g| *g += 1);
        let generation = self.generation.get_value();
        self.local_tabs.set(HashMap::new());
        self.url.set(Some(url.clone()));
        self.state.set(Some(State::Connecting));
        // The previous app's messages do not belong to this one.
        self.notices.set(Vec::new());
        self.refresh();
        let keeps = self.library.with_untracked(|l| l.keeps_module(&url));
        spawn_local(async move {
            // A favorite wasm app runs from its kept module, which is
            // downloaded again for next time.
            let module = match keeps {
                true => store::module(&url).await,
                false => None,
            };
            if self.generation.get_value() != generation {
                return;
            }
            let conn = match module {
                Some(m) => Connection::open_module(&url, m),
                None => self.identity.with_value(|id| Connection::open(&url, id)),
            };
            if keeps {
                store::download(url);
            }
            let events = conn.events();
            self.conn.set_value(Some(conn));
            while let Ok(ev) = events.recv().await {
                if self.generation.get_value() != generation {
                    break;
                }
                // Process everything that has arrived before redrawing.
                self.handle(ev);
                while let Ok(ev) = events.try_recv() {
                    self.handle(ev);
                }
                self.refresh();
            }
        });
    }

    fn handle(self, ev: Event) {
        match ev {
            Event::Open => {
                let body = self
                    .conn
                    .with_value(|c| c.as_ref().map(|c| c.hello().clone()))
                    .unwrap_or_default();
                let hello = self
                    .client
                    .try_update_value(|c| c.hello_with(&body))
                    .unwrap_or_default();
                self.send(hello);
                self.state.set(Some(State::Open));
            }
            Event::Data(lines) => self.client.update_value(|c| c.receive(lines.as_bytes())),
            Event::Closed(reason) => {
                self.client.update_value(Client::close);
                self.conn.set_value(None);
                self.state.set(Some(State::Closed(reason)));
            }
        }
    }

    fn send(self, line: String) {
        self.conn.with_value(|c| {
            if let Some(c) = c {
                c.send(line)
            }
        });
    }

    /// Picks up what changed in the client.
    fn refresh(self) {
        let (diags, logs, changes) = self
            .client
            .try_update_value(|c| (c.take_diagnostics(), c.take_logs(), c.take_changes()))
            .unwrap_or_default();
        if !diags.is_empty() {
            let url = self
                .url
                .get_untracked()
                .map(String::from)
                .unwrap_or_default();
            for d in diags {
                warn!("[{url}] {d}");
            }
        }
        if !logs.is_empty() {
            let url = self
                .url
                .get_untracked()
                .map(String::from)
                .unwrap_or_default();
            for log in logs {
                let line = match log.detail.as_deref().filter(|d| !d.is_empty()) {
                    Some(detail) => format!("{}: {detail}", log.summary),
                    None => log.summary.clone(),
                };
                if log.kind == LogType::Debug {
                    warn!("[{url}] {line}");
                    continue;
                }
                let id = self.next_notice.get_value();
                self.next_notice.set_value(id + 1);
                let ttl = match log.kind {
                    LogType::Error => 10,
                    LogType::Warning => 8,
                    _ => 6,
                };
                self.notices.update(|n| {
                    n.push(Notice {
                        id,
                        summary: log.summary,
                        detail: log.detail,
                        kind: log.kind,
                    });
                    let extra = n.len().saturating_sub(MAX_NOTICES);
                    n.drain(..extra);
                });
                let notices = self.notices;
                let _ = set_timeout_with_handle(
                    move || notices.update(|n| n.retain(|notice| notice.id != id)),
                    Duration::from_secs(ttl),
                );
            }
        }
        if changes.metadata {
            self.describe();
        }
        if !changes.is_empty() {
            self.version.update(|v| *v += 1);
        }
    }

    /// Takes the title and icon from the metadata the app sent, and moves
    /// the page to the address it asks for, if any (`SPEC.md`, section 1.9).
    fn describe(self) {
        let m = self.client.with_value(|c| c.metadata().clone());
        let Some(url) = self.url.get_untracked() else {
            return;
        };
        let moved = library::moved(&url, &m);
        let mut changed = false;
        self.entry.update(|e| {
            if let Some(e) = e {
                if let Some(to) = &moved {
                    e.address = address::hyperb(to);
                }
                changed = e.describe(&m);
            }
        });
        if !changed && moved.is_none() {
            return;
        }
        let mut stored = false;
        let lib = store::update(|l, _| {
            stored = changed && l.describe(&url, &m);
            if let Some(to) = &moved {
                stored |= l.relocate(&url, to);
            }
        });
        if stored {
            self.library.set(lib);
        }
        if let Some(to) = moved {
            self.url.set(Some(to));
        }
    }

    /// User input on element `id`: writes `value` to its bound signal, if
    /// any, then runs the handler in attribute `event`, if any.
    pub fn input(self, id: &str, value: Option<Value>, event: Option<&str>) {
        let line = self.client.try_update_value(|c| {
            if let Some(v) = value
                && let Some(Value::String(path)) = c.attr(id, "bind")
            {
                c.write(&path, v);
            }
            let line = event.and_then(|e| c.trigger(id, e));
            (line, c.take_opens())
        });
        let (line, opens) = line.unwrap_or_default();
        for url in opens {
            open(&url);
        }
        if let Some(line) = line {
            self.send(line);
        }
        self.refresh();
    }

    /// The user picked `files` in the file control `id` (none clears it):
    /// sends their content, then the control's onChange action, if any.
    pub fn pick_files(self, id: &str, files: Vec<PickedFile>) {
        let lines = self
            .client
            .try_update_value(|c| c.pick_files(id, files))
            .unwrap_or_default();
        for line in lines {
            self.send(line);
        }
        self.refresh();
    }

    /// Escape: dismisses the topmost open dialog that can be dismissed.
    fn dismiss_dialog(self) {
        let top = self.client.with_value(|c| {
            c.children(None).iter().rev().find_map(|id| {
                let r = c.get(id)?;
                let open = r.component == Component::Dialog
                    && r.attrs.get("visible") == Some(&Value::Bool(true))
                    && r.attrs.get("open") == Some(&Value::Bool(true));
                open.then(|| {
                    (
                        id.clone(),
                        !r.attrs.get("onDismiss").is_none_or(Value::is_null),
                    )
                })
            })
        });
        if let Some((id, true)) = top {
            self.input(&id, None, Some("onDismiss"));
        }
    }

    pub fn public_key(self) -> String {
        self.identity.with_value(|id| id.public().to_string())
    }
}

/// The CSS name of a log message's kind.
fn notice_class(kind: LogType) -> &'static str {
    match kind {
        LogType::Success => "success",
        LogType::Warning => "warning",
        LogType::Error => "error",
        LogType::Info | LogType::Debug => "info",
    }
}

/// The glyph a log message's kind shows.
fn notice_glyph(kind: LogType) -> &'static str {
    match kind {
        LogType::Success => "✓",
        LogType::Warning => "!",
        LogType::Error => "✕",
        LogType::Info | LogType::Debug => "i",
    }
}

/// Opens a URL a button asked for (`address::open`) in a new browser tab with
/// no reference back to this page: a web page or an email address as it is,
/// a hyperb address in this page as `?link=<address>`.
fn open(url: &str) {
    let url = match address::open(url) {
        Ok(address::Open::External(u)) => u.to_string(),
        Ok(address::Open::App(u)) => {
            let Ok(params) = web_sys::UrlSearchParams::new_with_str("") else {
                return;
            };
            params.append("link", &address::hyperb(&u));
            let path = window().location().pathname().unwrap_or_default();
            format!("{path}?{}", String::from(params.to_string()))
        }
        Err(e) => {
            warn!("not opening {url}: {e}");
            return;
        }
    };
    let opened =
        window().open_with_url_and_target_and_features(&url, "_blank", "noopener,noreferrer");
    if opened.is_err() {
        warn!("could not open {url}");
    }
}

/// Opens the welcome page in a new browser tab.
fn open_tab() {
    let url = window().location().pathname().unwrap_or_default();
    if window().open_with_url_and_target(&url, "_blank").is_err() {
        warn!("could not open {url}");
    }
}

/// Lets the browser send `web+hyperb://` links to this page, as
/// `?link=<address>`. The browser asks the user first.
fn register_links() -> Result<(), String> {
    let loc = window().location();
    let page = format!(
        "{}{}?link=%s",
        loc.origin().unwrap_or_default(),
        loc.pathname().unwrap_or_default()
    );
    window()
        .navigator()
        .register_protocol_handler("web+hyperb", &page, "hyperb")
        .map_err(|e| {
            e.dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
                .unwrap_or_else(|| "the browser refused".into())
        })
}

/// A build of hyperb the page can point people to. The desktop and Android
/// apps handle `hyperb://` links themselves and keep their apps offline, so
/// the web page suggests them where they exist.
#[derive(Clone, Copy)]
enum Build {
    Desktop,
    Android,
}

impl Build {
    /// The build for the browser the page runs in, if there is one. iOS has
    /// no build, and an iPad in desktop mode calls itself a Macintosh, so
    /// touch is what tells the two apart.
    fn detect() -> Option<Build> {
        let nav = window().navigator();
        let ua = nav.user_agent().unwrap_or_default();
        build_for(&ua, nav.max_touch_points() > 0)
    }

    fn install(self) -> (&'static str, &'static str) {
        (
            match self {
                Build::Desktop => "Install the desktop app",
                Build::Android => "Install the Android app",
            },
            "https://github.com/hypereffect/hyperb#installation",
        )
    }
}

fn build_for(user_agent: &str, touch: bool) -> Option<Build> {
    let ua = user_agent.to_ascii_lowercase();
    if ua.contains("android") {
        return Some(Build::Android);
    }
    if ["iphone", "ipad", "ipod"].iter().any(|os| ua.contains(os)) {
        return None;
    }
    let desktop = ["windows", "macintosh", "mac os x", "linux", "freebsd"]
        .iter()
        .any(|os| ua.contains(os));
    // A touchscreen Mac is an iPad: iPadOS reports the desktop user agent.
    let ipad = touch && ua.contains("macintosh");
    (desktop && !ipad).then_some(Build::Desktop)
}

/// The identity kept in `localStorage`, created on first use. Without
/// storage (a private window, say) a temporary one is used.
fn load_identity() -> Identity {
    let storage = window().local_storage().ok().flatten();
    let stored = storage
        .as_ref()
        .and_then(|s| s.get_item(IDENTITY_KEY).ok().flatten())
        .and_then(|h| <[u8; 32]>::try_from(hex::decode(h.trim()).ok()?).ok());
    if let Some(secret) = stored {
        return Identity::from_secret(secret);
    }
    let id = Identity::generate();
    match storage {
        Some(s) if s.set_item(IDENTITY_KEY, &hex::encode(id.secret())).is_ok() => {}
        _ => warn!("cannot store the identity; using a temporary one"),
    }
    id
}

/// The address in `?url=` or `?link=`, if any.
fn query_address() -> Option<String> {
    let search = window().location().search().ok()?;
    let params = web_sys::UrlSearchParams::new_with_str(&search).ok()?;
    params.get("url").or_else(|| params.get("link"))
}

/// Whether the current history entry is one the user picked, so its address
/// is not a link.
fn picked_entry() -> bool {
    window()
        .history()
        .and_then(|h| h.state())
        .is_ok_and(|s| s.is_truthy())
}

/// Puts the address in `?url=` so reloading the page reconnects: in a new
/// history entry, marked as picked by the user, or in the current one.
fn set_query_address(addr: &str, push: bool) {
    let Ok(params) = web_sys::UrlSearchParams::new_with_str("") else {
        return;
    };
    params.append("url", addr);
    let path = window().location().pathname().unwrap_or_default();
    let new = format!("{path}?{}", String::from(params.to_string()));
    let Ok(h) = window().history() else {
        return;
    };
    let _ = match push {
        true => h.push_state_with_url(&wasm_bindgen::JsValue::TRUE, "", Some(&new)),
        false => {
            let state = h.state().unwrap_or(wasm_bindgen::JsValue::NULL);
            h.replace_state_with_url(&state, "", Some(&new))
        }
    };
}

#[component]
pub fn Browser() -> impl IntoView {
    let ctx = Ctx::new();
    let address = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    // Addresses in the page's own URL may come from any other page, so they
    // are links; addresses the user types or picks are not.
    let go = move |input: String, link: bool| match ctx.navigate(&input, link) {
        Ok(()) => {
            error.set(None);
            true
        }
        Err(e) => {
            error.set(Some(e));
            false
        }
    };
    // The address of the page, also when its app moves it.
    Effect::new(move |_| {
        if let Some(addr) = ctx.url.with(|u| u.as_ref().map(address::hyperb)) {
            set_query_address(&addr, false);
            address.set(addr);
        }
    });
    if let Some(a) = query_address() {
        go(a, !picked_entry());
    }
    let menu = RwSignal::new(false);
    // What the user picks gets a new history entry, so Back returns to
    // where they were.
    let open = Callback::new(move |a: String| {
        menu.set(false);
        if go(a, false)
            && let Some(u) = ctx.url.get_untracked()
        {
            set_query_address(&address::hyperb(&u), true);
        }
    });
    // Back and Forward: the welcome page, or the address of the entry.
    window_event_listener(ev::popstate, move |_| match query_address() {
        None => {
            ctx.leave();
            error.set(None);
        }
        Some(a) if ctx.url.get_untracked().is_some() && a == address.get_untracked() => {}
        Some(a) => {
            go(a, !picked_entry());
        }
    });
    let settings = RwSignal::new(false);
    window_event_listener(ev::keydown, move |e| {
        if e.key() == "Escape" {
            ctx.dismiss_dialog();
        }
    });
    // Another tab changed the history or favorites.
    window_event_listener_untyped("storage", move |_| ctx.library.set(store::load()));
    window_event_listener_untyped("pagehide", move |_| ctx.suspend());
    window_event_listener_untyped("pageshow", move |e| {
        if e.unchecked_into::<web_sys::PageTransitionEvent>()
            .persisted()
        {
            ctx.reload();
        }
    });

    let state = move || ctx.state.get();
    let has_page = Memo::new(move |_| ctx.url.with(Option::is_some));
    let title = move || match ctx.entry.get() {
        Some(e) if ctx.url.with(Option::is_some) => format!("{} · hyperb", e.title),
        _ => "hyperb".into(),
    };
    // The page's own icon, until an app sends one.
    let icon_link = document().query_selector("link[rel=icon]").ok().flatten();
    let default_icon = icon_link.as_ref().and_then(|l| l.get_attribute("href"));
    Effect::new(move |_| {
        let icon = ctx
            .entry
            .with(|e| e.as_ref().and_then(|e| e.icon.clone()))
            .filter(|i| i.starts_with("data:") && ctx.url.with(Option::is_some));
        if let (Some(link), Some(href)) = (&icon_link, icon.or(default_icon.clone())) {
            let _ = link.set_attribute("href", &href);
            // The default is an SVG; an app's icon says its own type.
            let _ = link.remove_attribute("type");
        }
    });
    let (status, status_title) = (
        move || match (
            state(),
            ctx.url.with(|u| u.as_ref().map(address::is_secure)),
        ) {
            (Some(State::Open), Some(true)) => "secure",
            (Some(State::Open), _) => "insecure",
            (Some(State::Closed(_)), _) => "offline",
            _ => "",
        },
        move || match (
            state(),
            ctx.url.with(|u| u.as_ref().map(address::is_secure)),
        ) {
            (Some(State::Open), Some(true)) => "Connected (encrypted)",
            (Some(State::Open), _) => "Connected (not encrypted)",
            (Some(State::Closed(_)), _) => "Disconnected",
            _ => "",
        },
    );
    let banner = move || match state() {
        Some(State::Closed(Some(r))) => Some(format!("Disconnected: {r}")),
        Some(State::Closed(None)) => Some("Disconnected. The server closed the connection.".into()),
        _ => error.get(),
    };

    view! {
        <Title text=title/>
        <div class="hb">
            <div class="hb-toolbar" class:he-hidden=move || !has_page.get()>
                <button
                    type="button"
                    class="hb-icon-button"
                    title="Reconnect"
                    aria-label="Reconnect"
                    on:click=move |_| ctx.reload()
                >
                    "⟳"
                </button>
                <div class="hb-url">
                    <span class="hb-status" data-status=status title=status_title></span>
                    <span class="hb-address" title=move || address.get()>{move || address.get()}</span>
                </div>
                <button
                    type="button"
                    class="hb-icon-button hb-star"
                    class:hb-on=move || ctx.is_favorite()
                    disabled=move || ctx.url.with(Option::is_none)
                    title=move || if ctx.is_favorite() { "Remove from favorites" } else { "Add to favorites" }
                    aria-label="Favorite"
                    aria-pressed=move || ctx.is_favorite().to_string()
                    on:click=move |_| {
                        if let Some(u) = ctx.url.get_untracked() {
                            ctx.set_favorite(&u, !ctx.is_favorite());
                        }
                    }
                >
                    {move || if ctx.is_favorite() { "★" } else { "☆" }}
                </button>
                <button
                    type="button"
                    class="hb-icon-button"
                    title="Favorites and history"
                    aria-label="Favorites and history"
                    aria-expanded=move || menu.get().to_string()
                    on:click=move |_| menu.update(|m| *m = !*m)
                >
                    "☰"
                </button>
                <button
                    type="button"
                    class="hb-icon-button"
                    title="New tab"
                    aria-label="New tab"
                    on:click=move |_| open_tab()
                >
                    "+"
                </button>
                <button
                    type="button"
                    class="hb-icon-button"
                    title="Settings"
                    aria-label="Settings"
                    on:click=move |_| settings.set(true)
                >
                    "⚙"
                </button>
            </div>
            <Show when=move || settings.get()>
                <div class="he-backdrop" on:click=move |_| settings.set(false)>
                    <div
                        class="he-dialog"
                        role="dialog"
                        aria-label="Settings"
                        on:click=|e| e.stop_propagation()
                    >
                        <div class="he-dialog-header">
                            <h2 class="he-dialog-title">"Settings"</h2>
                            <button
                                type="button"
                                class="hb-icon-button"
                                aria-label="Close"
                                on:click=move |_| settings.set(false)
                            >
                                "✕"
                            </button>
                        </div>
                        <p class="he-caption">"Your key"</p>
                        <code class="hb-key">{ctx.public_key()}</code>
                    </div>
                </div>
            </Show>
            <Show when=move || menu.get()>
                <div class="hb-menu">
                    <LibraryView ctx limit=50 open/>
                </div>
            </Show>
            <div class="hb-progress" class:he-hidden=move || state() != Some(State::Connecting)></div>
            <div class="hb-banner" class:he-hidden=move || banner().is_none() role="status">
                <span>{banner}</span>
                <button
                    class="hb-link"
                    class:he-hidden=move || !matches!(state(), Some(State::Closed(_)))
                    on:click=move |_| ctx.reload()
                >
                    "Reconnect"
                </button>
            </div>
            <div class="hb-toasts" aria-live="polite">
                {move || {
                    ctx.notices
                        .get()
                        .into_iter()
                        .map(|notice| {
                            let id = notice.id;
                            view! {
                                <div class=format!("hb-toast hb-toast-{}", notice_class(notice.kind))>
                                    <span class="hb-toast-icon" aria-hidden="true">
                                        {notice_glyph(notice.kind)}
                                    </span>
                                    <div class="hb-toast-text">
                                        <div class="hb-toast-summary">{notice.summary}</div>
                                        {notice
                                            .detail
                                            .filter(|d| !d.is_empty())
                                            .map(|detail| {
                                                view! { <div class="hb-toast-detail">{detail}</div> }
                                            })}
                                    </div>
                                    <button
                                        type="button"
                                        class="hb-icon-button hb-toast-close"
                                        title="Dismiss"
                                        aria-label="Dismiss"
                                        on:click=move |_| {
                                            ctx.notices
                                                .update(|n| n.retain(|notice| notice.id != id))
                                        }
                                    >
                                        "✕"
                                    </button>
                                </div>
                            }
                        })
                        .collect_view()
                }}
            </div>
            {move || {
                if has_page.get() {
                    view! {
                        <main class="he-root he-column" data-gap="medium" data-align="stretch">
                            <Children ctx parent=None/>
                        </main>
                    }
                        .into_any()
                } else {
                    view! { <Welcome ctx open settings/> }.into_any()
                }
            }}
        </div>
    }
}

#[component]
fn Welcome(ctx: Ctx, open: Callback<String>, settings: RwSignal<bool>) -> impl IntoView {
    let registered = RwSignal::new(None::<Result<(), String>>);
    let input = RwSignal::new(String::new());
    let install = Build::detect().map(Build::install);
    view! {
        <div class="hb-welcome">
            <h1 class="he-h1">"hyperb"</h1>
            <p class="he-caption">
                "A browser for "
                <a class="hb-link" href="https://github.com/hypereffect/hyperb">"hyperb"</a>
                " apps."
            </p>
            <form
                class="hb-open"
                on:submit=move |e| {
                    e.prevent_default();
                    open.run(input.get_untracked());
                }
            >
                <input
                    type="text"
                    inputmode="url"
                    autocomplete="off"
                    spellcheck="false"
                    autofocus
                    placeholder="Server address"
                    aria-label="Server address"
                    prop:value=move || input.get()
                    on:input:target=move |ev| input.set(ev.target().value())
                />
                <button type="submit" class="hb-open-button">"Open"</button>
            </form>
            <LibraryView ctx limit=12 open/>
            {install.map(|(text, href)| {
                view! {
                    <p class="he-caption">
                        "Prefer a native app? "
                        <a class="hb-link" href=href>{text}</a>
                        "."
                    </p>
                }
            })}
            <p class="he-caption">
                <button class="hb-link" on:click=move |_| settings.set(true)>"Settings"</button>
                " · "
                <button class="hb-link" on:click=move |_| registered.set(Some(register_links()))>
                    "Open web+hyperb:// links here"
                </button>
                {move || match registered.get() {
                    Some(Ok(())) => " · Confirm it if your browser asks.".to_string(),
                    Some(Err(e)) => format!(" · Not available: {e}"),
                    None => String::new(),
                }}
            </p>
        </div>
    }
}

/// Favorites, then the most recent `limit` history entries, or the demo apps
/// while the history is empty.
#[component]
fn LibraryView(ctx: Ctx, limit: usize, open: Callback<String>) -> impl IntoView {
    let favorites = move || ctx.library.with(|l| l.favorites.clone());
    let history = move || {
        ctx.library
            .with(|l| l.history.iter().take(limit).cloned().collect::<Vec<_>>())
    };
    let unfavorite = Callback::new(move |a: String| {
        if let Ok(u) = address::normalize(&a) {
            ctx.set_favorite(&u, false);
        }
    });
    let forget = Callback::new(move |a: String| {
        ctx.library.set(store::update(|l, _| l.forget(&a)));
    });
    let clear = move |_| ctx.library.set(store::update(|l, _| l.clear_history()));
    view! {
        <div class="hb-library">
            <Show when=move || ctx.library.with(|l| !l.favorites.is_empty())>
                <h2 class="hb-library-heading">"Favorites"</h2>
                <Entries entries=Signal::derive(favorites) icon="★" remove_title="Remove from favorites" open remove=unfavorite/>
            </Show>
            <Show when=move || ctx.library.with(|l| !l.history.is_empty())>
                <h2 class="hb-library-heading">
                    "History"
                    <button class="hb-link" on:click=clear>"Clear history"</button>
                </h2>
                <Entries entries=Signal::derive(history) icon="🕘" remove_title="Remove from history" open remove=forget/>
            </Show>
            <Show when=move || ctx.library.with(|l| l.history.is_empty())>
                <h2 class="hb-library-heading">"Demo apps"</h2>
                <ul class="hb-entries">
                    {DEMOS
                        .iter()
                        .map(|d| {
                            view! {
                                <li>
                                    <button class="hb-entry" title=d.address on:click=move |_| open.run(d.address.to_string())>
                                        <span class="hb-entry-icon" aria-hidden="true">"▶"</span>
                                        <span class="hb-entry-text">
                                            <span class="hb-entry-title">{d.title}</span>
                                            <span class="hb-entry-address">{d.about}</span>
                                        </span>
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
            </Show>
        </div>
    }
}

#[component]
fn Entries(
    entries: Signal<Vec<Entry>>,
    icon: &'static str,
    remove_title: &'static str,
    open: Callback<String>,
    remove: Callback<String>,
) -> impl IntoView {
    view! {
        <ul class="hb-entries">
            <For each=move || entries.get() key=|e| (e.address.clone(), e.title.clone(), e.icon.clone()) let:e>
                {
                    let (a, b) = (e.address.clone(), e.address.clone());
                    view! {
                        <li>
                            <button class="hb-entry" title=e.address.clone() on:click=move |_| open.run(a.clone())>
                                {match e.icon.clone().filter(|i| i.starts_with("data:")) {
                                    Some(src) => view! { <img class="hb-entry-icon" src=src alt=""/> }.into_any(),
                                    None => view! { <span class="hb-entry-icon" aria-hidden="true">{icon}</span> }.into_any(),
                                }}
                                <span class="hb-entry-text">
                                    <span class="hb-entry-title">{e.title.clone()}</span>
                                    <span class="hb-entry-address">{e.address.clone()}</span>
                                </span>
                            </button>
                            <button
                                class="hb-icon-button hb-entry-remove"
                                title=remove_title
                                aria-label=remove_title
                                on:click=move |_| remove.run(b.clone())
                            >
                                "×"
                            </button>
                        </li>
                    }
                }
            </For>
        </ul>
    }
}
