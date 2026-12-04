//! hyperb: a browser for hypereffect servers.
//!
//! ```text
//! hyperb-desktop                         # the browser, with tabs
//! hyperb-desktop [address...]            # each address opens on its own
//! hyperb-desktop --links [address...]    # the same, for links from other apps
//! ```
//!
//! Started without addresses, it is the browser: it reopens the tabs of the
//! last run, each connecting only once it is first shown. One browser runs
//! per user: launching it again opens a new tab in the running window.
//!
//! Addresses open as apps of their own, in a window without tabs or
//! debugger ([`standalone`]); right-clicking a tab of the browser adds its
//! app to the favorites or makes a desktop shortcut that opens it that way
//! ([`shortcut`]), and right-clicking the address bar makes or removes one.
//! The system opens `hyperb://` and `web+hyperb://` links with `--links` (see
//! `com.hyperb.app.desktop`), which refuses local files.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod clamp;
mod debug;
mod library;
mod render;
mod shortcut;
mod sidebar;
mod standalone;
mod tab;
mod wrap;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4 as gtk;
use hyperb_core::address;
use hyperb_core::identity::Identity;
use hyperb_core::library::Entry;
use library::Library;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use tab::Tab;

const APP_ID: &str = "com.hyperb.app";

fn main() -> glib::ExitCode {
    // Apps opened on their own run apart from the browser.
    let id = standalone::args_id();
    let app = gtk::Application::builder()
        .application_id(id.as_deref().unwrap_or(APP_ID))
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.add_main_option(
        "links",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Open the addresses as links from another app: local files are refused",
        None,
    );
    // Only the first instance gets here; later ones pass their command
    // line to it and exit.
    let state: Rc<RefCell<Option<Shared>>> = Rc::default();
    {
        let state = state.clone();
        app.connect_startup(move |_| {
            load_css();
            pointer_cursors();
            set_app_icon();
            let identity = Identity::load_default().unwrap_or_else(|e| {
                eprintln!("hyperb: cannot load identity ({e}); using a temporary one");
                Identity::generate()
            });
            *state.borrow_mut() = Some((identity, Library::open()));
        });
    }
    let window: Rc<RefCell<Weak<Browser>>> = Rc::default();
    app.connect_command_line(move |app, cmd| {
        let links = cmd.options_dict().contains("links");
        let urls: Vec<String> = cmd
            .arguments()
            .iter()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .filter(|a| !a.is_empty())
            .map(|a| address::absolute_file(&a))
            .collect();
        if !urls.is_empty() {
            // Launching an app that is open already shows it again.
            let open = app.application_id().is_some_and(|id| id != APP_ID);
            match app.active_window() {
                Some(w) if open => w.present(),
                _ => {
                    let (identity, library) = state.borrow().clone().expect("started up");
                    for u in &urls {
                        standalone::open(app, identity.clone(), library.clone(), u, links);
                    }
                }
            }
            return glib::ExitCode::SUCCESS;
        }
        let b = window.borrow().upgrade();
        match b {
            Some(b) => {
                b.add_tab(None, false);
                b.window.present();
            }
            None => {
                let (identity, library) = state.borrow().clone().expect("started up");
                let session = library.session();
                let b = Browser::open(app, identity, library);
                b.restore(session);
                *window.borrow_mut() = Rc::downgrade(&b);
            }
        }
        glib::ExitCode::SUCCESS
    });
    app.set_accels_for_action("win.new-tab", &["<Ctrl>t"]);
    app.set_accels_for_action("win.close-tab", &["<Ctrl>w"]);
    app.set_accels_for_action("win.focus-url", &["<Ctrl>l", "F6"]);
    app.set_accels_for_action("win.reload", &["F5", "<Ctrl>r"]);
    app.set_accels_for_action("win.debug", &["F12"]);
    app.run()
}

/// What every window of the instance shares.
type Shared = (Identity, Rc<Library>);

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// Gives everything clickable the pointer cursor. GTK 4 CSS has no `cursor`
/// property, so a hook on `realize` sets it on each widget as it appears,
/// including ones GTK builds itself, like notebook tabs. Insensitive widgets
/// are never under the pointer, so disabled buttons keep the default.
fn pointer_cursors() {
    unsafe extern "C" fn on_realize(
        _hint: *mut glib::gobject_ffi::GSignalInvocationHint,
        n_params: u32,
        params: *const glib::gobject_ffi::GValue,
        _data: glib::ffi::gpointer,
    ) -> glib::ffi::gboolean {
        if n_params > 0 {
            // SAFETY: the first parameter of a signal is its instance, and
            // the hook is only on a `GtkWidget` signal.
            let value = unsafe { &*(params as *const glib::Value) };
            if let Ok(widget) = value.get::<gtk::Widget>() {
                let clickable = matches!(
                    widget.css_name().as_str(),
                    "button" | "checkbutton" | "switch" | "scale" | "tab"
                ) || widget
                    .downcast_ref::<gtk::ListBoxRow>()
                    .is_some_and(|r| r.is_activatable());
                if clickable && widget.cursor().is_none() {
                    widget.set_cursor_from_name(Some("pointer"));
                }
            }
        }
        glib::ffi::GTRUE
    }
    // Signals are only registered once the class exists.
    let _class = glib::Class::<gtk::Widget>::from_type(gtk::Widget::static_type());
    let id = glib::subclass::signal::SignalId::lookup("realize", gtk::Widget::static_type())
        .expect("GtkWidget::realize");
    // SAFETY: the hook stays for the life of the process and holds no data.
    unsafe {
        glib::gobject_ffi::g_signal_add_emission_hook(
            glib::translate::IntoGlib::into_glib(id),
            0,
            Some(on_realize),
            std::ptr::null_mut(),
            None,
        );
    }
}

/// Names the window icon. An installed app finds it in the user's icon theme
/// (`just desktop-install`); a dev run falls back to the copy in this crate.
fn set_app_icon() {
    if let Some(display) = gdk::Display::default() {
        gtk::IconTheme::for_display(&display)
            .add_search_path(concat!(env!("CARGO_MANIFEST_DIR"), "/icons"));
    }
    gtk::Window::set_default_icon_name(APP_ID);
}

struct Browser {
    window: gtk::ApplicationWindow,
    notebook: gtk::Notebook,
    tabs: RefCell<Vec<Rc<Tab>>>,
    /// Set while restoring the session, when switching tabs must not load
    /// them.
    restoring: Cell<bool>,
    identity: Identity,
    library: Rc<Library>,
}

impl Browser {
    fn open(app: &gtk::Application, identity: Identity, library: Rc<Library>) -> Rc<Browser> {
        let notebook = gtk::Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_tab_pos(gtk::PositionType::Left);
        notebook.set_show_border(false);
        sidebar::resizable(&notebook);
        let new_tab = gtk::Button::from_icon_name("list-add-symbolic");
        new_tab.add_css_class("flat");
        new_tab.set_tooltip_text(Some("New tab (Ctrl+T)"));
        let settings = gtk::Button::from_icon_name("emblem-system-symbolic");
        settings.add_css_class("flat");
        settings.set_tooltip_text(Some("Settings"));
        let ends = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        ends.append(&settings);
        ends.append(&new_tab);
        notebook.set_action_widget(&ends, gtk::PackType::End);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("hyperb")
            .default_width(1440)
            .default_height(760)
            .child(&notebook)
            .build();
        let b = Rc::new(Browser {
            window: window.clone(),
            notebook: notebook.clone(),
            tabs: RefCell::new(Vec::new()),
            restoring: Cell::new(false),
            identity,
            library,
        });

        {
            let b = Rc::downgrade(&b);
            settings.connect_clicked(move |_| {
                if let Some(b) = b.upgrade() {
                    b.show_settings();
                }
            });
        }
        {
            let b = Rc::downgrade(&b);
            new_tab.connect_clicked(move |_| {
                if let Some(b) = b.upgrade() {
                    b.add_tab(None, false);
                }
            });
        }
        {
            let b = Rc::downgrade(&b);
            notebook.connect_switch_page(move |_, page, _| {
                if let Some(b) = b.upgrade()
                    && let Some(t) = b.tab_for(page)
                {
                    b.window.set_title(Some(&window_title(&t)));
                    if !b.restoring.get() {
                        t.load();
                    }
                }
            });
        }
        // The session keeps the tabs in the order they are shown.
        {
            let b = Rc::downgrade(&b);
            notebook.connect_page_reordered(move |_, page, i| {
                let Some(b) = b.upgrade() else { return };
                {
                    let mut tabs = b.tabs.borrow_mut();
                    let Some(from) = tabs
                        .iter()
                        .position(|t| t.page.upcast_ref::<gtk::Widget>() == page)
                    else {
                        return;
                    };
                    let t = tabs.remove(from);
                    let to = (i as usize).min(tabs.len());
                    tabs.insert(to, t);
                }
                b.save_session();
            });
        }
        let action = |name: &str, f: fn(&Rc<Browser>, &Rc<Tab>)| {
            let a = gio::SimpleAction::new(name, None);
            let b = Rc::downgrade(&b);
            a.connect_activate(move |_, _| {
                let Some(b) = b.upgrade() else { return };
                if let Some(t) = b.current() {
                    f(&b, &t);
                }
            });
            window.add_action(&a);
        };
        action("new-tab", |b, _| b.add_tab(None, false));
        action("close-tab", |b, t| b.close_tab(t));
        // A tab keeps its address: a new one goes in a new tab.
        action("focus-url", |b, t| {
            if !t.focus_url() {
                b.add_tab(None, false);
            }
        });
        action("reload", |_, t| t.reload());
        action("debug", |_, t| t.toggle_debugger());

        // The browser lives as long as its window.
        let keep = RefCell::new(Some(b.clone()));
        window.connect_destroy(move |_| {
            keep.borrow_mut().take();
        });
        window.present();
        b
    }

    fn show_settings(&self) {
        let key = gtk::Label::new(Some(&self.identity.public().to_string()));
        key.set_selectable(true);
        key.set_wrap(true);
        key.set_xalign(0.0);
        key.add_css_class("monospace");
        let heading = gtk::Label::new(Some("Your key"));
        heading.set_xalign(0.0);
        heading.add_css_class("heading");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        content.append(&heading);
        content.append(&key);
        // Window managers without decorations (tiling ones) give no way to
        // close the window, so offer a button and Escape too.
        let close = gtk::Button::with_label("Close");
        close.set_halign(gtk::Align::End);
        close.set_margin_top(10);
        close.set_action_name(Some("window.close"));
        content.append(&close);
        let window = gtk::Window::builder()
            .title("Settings")
            .transient_for(&self.window)
            .modal(true)
            .resizable(false)
            .child(&content)
            .build();
        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("window.close")),
        ));
        window.add_controller(escape);
        window.present();
    }

    /// Reopens the tabs of a saved session without connecting them, then
    /// shows (and so connects) the last one.
    fn restore(self: &Rc<Self>, session: Vec<Entry>) {
        self.restoring.set(true);
        for e in session {
            let t = self.append_tab();
            if !t.restore(e) {
                self.close_tab(&t);
            }
        }
        self.restoring.set(false);
        let last = self.tabs.borrow().last().cloned();
        match last {
            Some(t) => {
                if let Some(i) = self.notebook.page_num(&t.page) {
                    self.notebook.set_current_page(Some(i));
                }
                t.load();
            }
            None => self.add_tab(None, false),
        }
    }

    fn add_tab(self: &Rc<Self>, url: Option<&str>, link: bool) {
        let t = self.append_tab();
        if let Some(i) = self.notebook.page_num(&t.page) {
            self.notebook.set_current_page(Some(i));
        }
        match url {
            Some(u) if link => t.open_link(u),
            Some(u) => t.navigate(u),
            None => {
                t.focus_url();
            }
        }
    }

    fn append_tab(self: &Rc<Self>) -> Rc<Tab> {
        let t = Tab::new(self.identity.clone(), self.library.clone(), false);
        self.notebook.append_page(&t.page, Some(&t.tab_label));
        self.notebook.set_tab_reorderable(&t.page, true);
        {
            let b = Rc::downgrade(self);
            let tw = Rc::downgrade(&t);
            t.close_button.connect_clicked(move |_| {
                if let (Some(b), Some(t)) = (b.upgrade(), tw.upgrade()) {
                    b.close_tab(&t);
                }
            });
        }
        {
            let b = Rc::downgrade(self);
            let tw = Rc::downgrade(&t);
            t.title.connect_label_notify(move |_| {
                let (Some(b), Some(t)) = (b.upgrade(), tw.upgrade()) else {
                    return;
                };
                if b.current().is_some_and(|c| Rc::ptr_eq(&c, &t)) {
                    b.window.set_title(Some(&window_title(&t)));
                }
            });
        }
        {
            let b = Rc::downgrade(self);
            t.on_change(move || {
                if let Some(b) = b.upgrade() {
                    b.save_session();
                }
            });
        }
        {
            let b = Rc::downgrade(self);
            t.on_open_app(move |u, link| {
                if let Some(b) = b.upgrade() {
                    b.add_tab(Some(u), link);
                }
            });
        }
        self.tab_menu(&t);
        self.tabs.borrow_mut().push(t.clone());
        t
    }

    /// The menu of a tab, on right-click: its favorite and a desktop
    /// shortcut to its app, or the removal of that shortcut.
    fn tab_menu(self: &Rc<Self>, t: &Rc<Tab>) {
        let create = gio::SimpleAction::new("shortcut", None);
        {
            let b = Rc::downgrade(self);
            let tw = Rc::downgrade(t);
            create.connect_activate(move |_, _| {
                if let (Some(b), Some(t)) = (b.upgrade(), tw.upgrade()) {
                    shortcut::create(b.window.upcast_ref(), &b.library, &t);
                }
            });
        }
        let remove = gio::SimpleAction::new("remove-shortcut", None);
        {
            let b = Rc::downgrade(self);
            let tw = Rc::downgrade(t);
            remove.connect_activate(move |_, _| {
                if let (Some(b), Some(t)) = (b.upgrade(), tw.upgrade()) {
                    shortcut::remove(b.window.upcast_ref(), &b.library, &t);
                }
            });
        }
        let favorite = gio::SimpleAction::new("favorite", None);
        {
            let tw = Rc::downgrade(t);
            favorite.connect_activate(move |_, _| {
                if let Some(t) = tw.upgrade() {
                    t.set_favorite(!t.is_favorite());
                }
            });
        }
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&create);
        actions.add_action(&remove);
        actions.add_action(&favorite);
        t.tab_label.insert_action_group("tab", Some(&actions));
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        let tw = Rc::downgrade(t);
        click.connect_pressed(move |_, _, x, y| {
            let Some(t) = tw.upgrade() else { return };
            // Only a tab with an app can be a favorite or have a shortcut.
            let has_address = t.has_address();
            let has_shortcut = has_address && shortcut::installed(&t);
            create.set_enabled(has_address && !has_shortcut);
            remove.set_enabled(has_shortcut);
            favorite.set_enabled(has_address);
            let menu = gio::Menu::new();
            let label = if t.is_favorite() {
                "Remove from favorites"
            } else {
                "Add to favorites"
            };
            menu.append(Some(label), Some("tab.favorite"));
            if has_shortcut {
                menu.append(Some("Remove desktop shortcut"), Some("tab.remove-shortcut"));
            } else {
                menu.append(Some("Create desktop shortcut"), Some("tab.shortcut"));
            }
            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.set_parent(&t.tab_label);
            popover.set_has_arrow(false);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            // Made for each click, and gone once closed, so the label never
            // outlives a child.
            popover.connect_closed(|p| {
                let p = p.clone();
                glib::idle_add_local_once(move || p.unparent());
            });
            popover.popup();
        });
        t.tab_label.add_controller(click);
    }

    /// Remembers the open addresses with their titles and icons, to reopen
    /// them on the next start.
    fn save_session(&self) {
        if self.restoring.get() {
            return;
        }
        let session = self
            .tabs
            .borrow()
            .iter()
            .filter_map(|t| t.entry())
            .collect();
        self.library.save_session(session);
    }

    fn close_tab(self: &Rc<Self>, t: &Rc<Tab>) {
        self.tabs.borrow_mut().retain(|x| !Rc::ptr_eq(x, t));
        if let Some(i) = self.notebook.page_num(&t.page) {
            self.notebook.remove_page(Some(i));
        }
        // Closing the last tab leaves an empty one; only closing the window
        // quits.
        if self.tabs.borrow().is_empty() {
            self.add_tab(None, false);
        }
        self.save_session();
    }

    fn current(&self) -> Option<Rc<Tab>> {
        let page = self.notebook.nth_page(self.notebook.current_page())?;
        self.tab_for(&page)
    }

    fn tab_for(&self, page: &gtk::Widget) -> Option<Rc<Tab>> {
        let tabs = self.tabs.borrow();
        tabs.iter()
            .find(|t| t.page.upcast_ref::<gtk::Widget>() == page)
            .cloned()
    }
}

fn window_title(t: &Tab) -> String {
    format!("{} — hyperb", t.title.label())
}
