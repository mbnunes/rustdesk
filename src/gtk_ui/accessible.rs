use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
};

use gtk::prelude::*;
use hbb_common::config::LocalConfig;
use serde_json::Value;

use super::{
    account::{self, error_label, run_in_background, set_error},
    address_book::{add_connect_buttons, peer_card_base, show_only},
    api::{self, str_field, ApiError},
    tr, RemoteWorkspace,
};

pub(crate) fn is_disabled() -> bool {
    LocalConfig::get_option("disable-group-panel") == "Y"
}

#[derive(Clone, Debug, Default, PartialEq)]
struct GroupUser {
    name: String,
    display_name: String,
}

impl GroupUser {
    fn label(&self) -> String {
        if self.display_name.trim().is_empty() {
            self.name.clone()
        } else {
            self.display_name.clone()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct GroupPeer {
    id: String,
    username: String,
    hostname: String,
    platform: String,
    login_name: String,
    device_group_name: String,
    note: String,
}

fn platform_from_os(os: &str) -> String {
    let first = os.split(" / ").next().unwrap_or_default().to_lowercase();
    match first.as_str() {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "Mac OS",
        "android" => "Android",
        _ if os.to_lowercase().contains("linux") => "Linux",
        _ => "",
    }
    .to_owned()
}

impl GroupPeer {
    fn from_json(v: &Value) -> Self {
        let info = &v["info"];
        Self {
            id: str_field(v, "id"),
            username: str_field(info, "username"),
            hostname: str_field(info, "device_name"),
            platform: platform_from_os(&str_field(info, "os")),
            login_name: str_field(v, "user_name"),
            device_group_name: str_field(v, "device_group_name"),
            note: str_field(v, "note"),
        }
    }
}

#[derive(Clone, PartialEq)]
enum Selection {
    None,
    User(String),
    DeviceGroup(String),
}

struct GroupData {
    device_groups: Vec<String>,
    users: Vec<GroupUser>,
    peers: Vec<GroupPeer>,
}

fn pull(me: &str) -> Result<GroupData, ApiError> {
    // Older servers lack device groups; the official client ignores that failure.
    let mut device_groups: Vec<String> =
        match api::paged("GET", "/api/device-group/accessible", &[]) {
            Ok(list) => list.iter().map(|g| str_field(g, "name")).collect(),
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(_) => Vec::new(),
        };
    device_groups.sort();
    device_groups.dedup();
    let params = [("accessible", ""), ("status", "1")];
    let mut users: Vec<GroupUser> = Vec::new();
    match api::paged("GET", "/api/users", &params) {
        Ok(list) => {
            for u in list {
                let u = GroupUser {
                    name: str_field(&u, "name"),
                    display_name: str_field(&u, "display_name"),
                };
                match users.iter_mut().find(|e| e.name == u.name) {
                    Some(e) => *e = u,
                    None => users.push(u),
                }
            }
        }
        Err(ApiError::Other(e))
            if e == "Admin required!" || e.contains("ambiguous column name: status") =>
        {
            return Err(ApiError::Other(tr(
                "upgrade_rustdesk_server_pro_to_{1.1.10}_tip",
            )));
        }
        Err(e) => return Err(e),
    }
    if let Some(pos) = users.iter().position(|u| u.name == me) {
        let u = users.remove(pos);
        users.insert(0, u);
    }
    let mut peers: Vec<GroupPeer> = Vec::new();
    for p in api::paged("GET", "/api/peers", &params)? {
        let p = GroupPeer::from_json(&p);
        match peers.iter_mut().find(|e| e.id == p.id) {
            Some(e) => *e = p,
            None => peers.push(p),
        }
    }
    Ok(GroupData {
        device_groups,
        users,
        peers,
    })
}

#[derive(Default)]
struct GroupState {
    device_groups: Vec<String>,
    users: Vec<GroupUser>,
    peers: Vec<GroupPeer>,
    error: String,
    loading: bool,
    initialized: bool,
    onlines: HashSet<String>,
}

struct GroupUi {
    parent: gtk::Window,
    workspace: RemoteWorkspace,
    open_windows: Rc<Cell<usize>>,
    state: RefCell<GroupState>,
    selection: RefCell<Selection>,
    generation: Cell<u64>,
    root: gtk::Box,
    login_box: gtk::Box,
    main_box: gtk::Box,
    search: gtk::Entry,
    error: gtk::Label,
    spinner: gtk::Spinner,
    list_box: gtk::Box,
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
    let search = gtk::Entry::new();
    search.set_placeholder_text(Some(&tr("Search")));
    let refresh_btn = gtk::Button::with_label(&tr("Refresh"));
    toolbar.pack_start(&search, true, true, 0);
    toolbar.pack_start(&refresh_btn, false, false, 0);
    main_box.pack_start(&toolbar, false, false, 0);
    let error = error_label();
    let spinner = gtk::Spinner::new();
    spinner.set_no_show_all(true);
    main_box.pack_start(&error, false, false, 0);
    main_box.pack_start(&spinner, false, false, 0);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    let list_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    list_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    list_scroll.set_size_request(180, -1);
    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    list_box.set_margin_end(6);
    list_scroll.add(&list_box);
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
    paned.pack1(&list_scroll, false, false);
    paned.pack2(&peers_scroll, true, false);
    main_box.pack_start(&paned, true, true, 0);

    root.pack_start(&login_box, true, true, 0);
    root.pack_start(&main_box, true, true, 0);
    login_box.set_no_show_all(true);
    main_box.set_no_show_all(true);

    let ui = Rc::new(GroupUi {
        parent: parent.clone(),
        workspace,
        open_windows,
        state: RefCell::new(GroupState::default()),
        selection: RefCell::new(Selection::None),
        generation: Cell::new(0),
        root: root.clone(),
        login_box,
        main_box,
        search: search.clone(),
        error,
        spinner,
        list_box,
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
        search.connect_changed(move |_| render_list(&ui));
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

fn on_account_changed(ui: &Rc<GroupUi>) {
    if !account::is_logged_in() {
        ui.generation.set(ui.generation.get().wrapping_add(1));
        *ui.state.borrow_mut() = GroupState::default();
        *ui.selection.borrow_mut() = Selection::None;
        render(ui);
        return;
    }
    let (initialized, loading) = {
        let st = ui.state.borrow();
        (st.initialized, st.loading)
    };
    if !initialized && !loading {
        render(ui);
        if ui.root.is_mapped() {
            pull_all(ui);
        }
    }
}

fn pull_all(ui: &Rc<GroupUi>) {
    if is_disabled() || !account::is_logged_in() {
        return;
    }
    let gen = ui.generation.get().wrapping_add(1);
    ui.generation.set(gen);
    {
        let mut st = ui.state.borrow_mut();
        st.loading = true;
        st.error.clear();
    }
    render(ui);
    let me = account::local_user_name();
    let ui = ui.clone();
    run_in_background(
        move || pull(&me).map_err(|e| api::pull_error("pull_group_failed_tip", &e)),
        move |res| {
            if ui.generation.get() != gen {
                return;
            }
            let ids: Vec<String> = {
                let mut st = ui.state.borrow_mut();
                st.loading = false;
                st.initialized = true;
                match res {
                    Ok(d) => {
                        st.device_groups = d.device_groups;
                        st.users = d.users;
                        st.peers = d.peers;
                    }
                    Err(e) => {
                        // "Retrieving accessible devices is disabled." clears the lists.
                        if e.to_lowercase().contains("disabled") {
                            st.device_groups.clear();
                            st.users.clear();
                            st.peers.clear();
                        }
                        st.error = e;
                    }
                }
                let keep = match &*ui.selection.borrow() {
                    Selection::User(n) => st.users.iter().any(|u| &u.name == n),
                    Selection::DeviceGroup(n) => st.device_groups.contains(n),
                    Selection::None => true,
                };
                if !keep {
                    *ui.selection.borrow_mut() = Selection::None;
                }
                st.peers.iter().map(|p| p.id.clone()).collect()
            };
            render(&ui);
            let ui2 = ui.clone();
            run_in_background(
                move || api::query_onlines(ids),
                move |on| {
                    if ui2.generation.get() == gen {
                        ui2.state.borrow_mut().onlines = on;
                        render_peers(&ui2);
                    }
                },
            );
        },
    );
}

fn render(ui: &Rc<GroupUi>) {
    let logged_in = account::is_logged_in();
    show_only(&ui.login_box, !logged_in);
    show_only(&ui.main_box, logged_in);
    if !logged_in {
        return;
    }
    {
        let st = ui.state.borrow();
        if st.loading {
            ui.spinner.show();
            ui.spinner.start();
        } else {
            ui.spinner.stop();
            ui.spinner.hide();
        }
        set_error(&ui.error, &st.error);
    }
    render_list(ui);
    render_peers(ui);
}

fn select_button(ui: &Rc<GroupUi>, icon: &str, label: &str, sel: Selection) -> gtk::ToggleButton {
    let btn = gtk::ToggleButton::new();
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    inner.pack_start(
        &gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Menu),
        false,
        false,
        0,
    );
    let lbl = gtk::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    inner.pack_start(&lbl, true, true, 0);
    btn.add(&inner);
    btn.set_active(*ui.selection.borrow() == sel);
    let ui = ui.clone();
    btn.connect_toggled(move |b| {
        *ui.selection.borrow_mut() = if b.is_active() {
            sel.clone()
        } else {
            Selection::None
        };
        render_list(&ui);
        render_peers(&ui);
    });
    btn
}

fn render_list(ui: &Rc<GroupUi>) {
    for c in ui.list_box.children() {
        ui.list_box.remove(&c);
    }
    let search = ui.search.text().trim().to_lowercase();
    let matches = |s: &str| search.is_empty() || s.to_lowercase().contains(&search);
    let st = ui.state.borrow();
    let groups: Vec<&String> = st.device_groups.iter().filter(|g| matches(g)).collect();
    for g in groups {
        let btn = select_button(ui, "folder-symbolic", g, Selection::DeviceGroup(g.clone()));
        ui.list_box.pack_start(&btn, false, false, 0);
    }
    let users: Vec<&GroupUser> = st
        .users
        .iter()
        .filter(|u| matches(&u.name) || matches(&u.display_name))
        .collect();
    let me = account::local_user_name();
    for u in users {
        let label = if u.name == me {
            format!("{} ({})", u.label(), tr("Me"))
        } else {
            u.label()
        };
        let btn = select_button(
            ui,
            "avatar-default-symbolic",
            &label,
            Selection::User(u.name.clone()),
        );
        ui.list_box.pack_start(&btn, false, false, 0);
    }
    ui.list_box.show_all();
}

fn render_peers(ui: &Rc<GroupUi>) {
    for c in ui.peers_fb.children() {
        ui.peers_fb.remove(&c);
    }
    let st = ui.state.borrow();
    let sel = ui.selection.borrow().clone();
    let peers: Vec<&GroupPeer> = st
        .peers
        .iter()
        .filter(|p| match &sel {
            Selection::None => true,
            Selection::User(n) => &p.login_name == n,
            Selection::DeviceGroup(n) => &p.device_group_name == n,
        })
        .collect();
    if peers.is_empty() && !st.loading {
        let empty = gtk::Label::new(Some(&tr("Empty")));
        empty.set_margin_top(24);
        ui.peers_fb.add(&empty);
    }
    for p in peers {
        let title = if p.hostname.is_empty() {
            super::format_id(&p.id)
        } else {
            p.hostname.clone()
        };
        let subtitle = [&p.login_name, &p.device_group_name]
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        let (card, actions) = peer_card_base(
            &title,
            &p.id,
            &p.platform,
            st.onlines.contains(&p.id),
            &subtitle,
        );
        if !p.note.is_empty() {
            card.set_tooltip_text(Some(&p.note));
        }
        add_connect_buttons(
            &actions,
            &ui.workspace,
            &ui.open_windows,
            &p.id,
            Rc::new(|| None),
        );
        ui.peers_fb.add(&card);
    }
    drop(st);
    ui.peers_fb.show_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_payload_maps_like_official_client() {
        let p = GroupPeer::from_json(&json!({
            "id": "123",
            "user_name": "alice",
            "device_group_name": "ops",
            "info": {"os": "Linux / Ubuntu", "device_name": "box", "username": "root"}
        }));
        assert_eq!(p.platform, "Linux");
        assert_eq!(p.hostname, "box");
        assert_eq!(p.login_name, "alice");
        assert_eq!(platform_from_os("FreeBSD"), "");
        assert_eq!(platform_from_os("windows"), "Windows");
    }
}
