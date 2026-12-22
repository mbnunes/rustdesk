use std::{cell::Cell, collections::HashSet, rc::Rc, time::Duration};

use gtk::{
    gdk,
    glib::{self, Propagation},
    prelude::*,
};
use hbb_common::config::{Config, PeerConfig};

use super::{
    format_id, load_app_icon_pixbuf, open_file_transfer_window, open_settings_window, tr,
    RemoteWorkspace,
};
use crate::ui_interface;

fn build_peer_card(
    id: String,
    hostname: String,
    platform: String,
    is_fav: bool,
    allow_remove: bool,
    workspace: RemoteWorkspace,
    open_windows: Rc<Cell<usize>>,
    on_refresh: Rc<dyn Fn()>,
) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.style_context().add_class("rd-peer-card");

    // Top row: Hostname/ID + platform badge + favorite toggle
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let display_name = if hostname.is_empty() {
        format_id(&id)
    } else {
        hostname
    };
    let title_lbl = gtk::Label::new(Some(&display_name));
    title_lbl.set_halign(gtk::Align::Start);
    title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_lbl.set_max_width_chars(20);
    header.pack_start(&title_lbl, true, true, 0);

    if !platform.is_empty() {
        let badge = gtk::Label::new(Some(&platform));
        badge.style_context().add_class("rd-peer-badge");
        header.pack_start(&badge, false, false, 0);
    }

    let fav_btn = gtk::Button::with_label(if is_fav { "★" } else { "☆" });
    fav_btn.set_relief(gtk::ReliefStyle::None);
    fav_btn.set_tooltip_text(Some(&tr(if is_fav {
        "Remove from Favorites"
    } else {
        "Add to Favorites"
    })));
    {
        let id_c = id.clone();
        let refresh = on_refresh.clone();
        fav_btn.connect_clicked(move |_| {
            let mut favs = ui_interface::get_fav();
            if let Some(pos) = favs.iter().position(|x| x == &id_c) {
                favs.remove(pos);
            } else {
                favs.push(id_c.clone());
            }
            ui_interface::store_fav(favs);
            refresh();
        });
    }
    header.pack_start(&fav_btn, false, false, 0);
    card.pack_start(&header, false, false, 0);

    // Subtitle: formatted ID
    let id_lbl = gtk::Label::new(Some(&format_id(&id)));
    id_lbl.set_halign(gtk::Align::Start);
    id_lbl.set_selectable(true);
    id_lbl.style_context().add_class("rd-section-title");
    card.pack_start(&id_lbl, false, false, 0);

    // Action row
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let connect_btn = gtk::Button::with_label(&tr("Connect"));
    connect_btn.style_context().add_class("rd-primary-btn");
    let files_btn = icon_button("network-transmit-receive-symbolic", &tr("Transfer file"));
    {
        let id_c = id.clone();
        let ws = workspace.clone();
        connect_btn.connect_clicked(move |_| {
            ws.open_session(id_c.clone(), None);
        });
    }
    {
        let id_c = id.clone();
        let ow = open_windows.clone();
        files_btn.connect_clicked(move |_| {
            open_file_transfer_window(id_c.clone(), None, ow.clone());
        });
    }
    actions.pack_start(&connect_btn, true, true, 0);
    actions.pack_start(&files_btn, false, false, 0);

    if allow_remove {
        let rm_btn = gtk::Button::with_label("×");
        rm_btn.set_relief(gtk::ReliefStyle::None);
        rm_btn.set_tooltip_text(Some(&tr("Remove")));
        let id_c = id.clone();
        let refresh = on_refresh.clone();
        rm_btn.connect_clicked(move |_| {
            PeerConfig::remove(&id_c);
            let mut favs = ui_interface::get_fav();
            if favs.iter().any(|x| x == &id_c) {
                favs.retain(|x| x != &id_c);
                ui_interface::store_fav(favs);
            }
            refresh();
        });
        actions.pack_start(&rm_btn, false, false, 0);
    }

    card.pack_start(&actions, false, false, 0);
    card
}

fn clear_flowbox(fb: &gtk::FlowBox) {
    for child in fb.children() {
        fb.remove(&child);
    }
}

fn trigger_lan_discover() {
    std::thread::spawn(|| {
        if let Err(err) = crate::lan::discover() {
            hbb_common::log::debug!("LAN discover error: {err}");
        }
    });
}

pub(crate) fn open_main_window(open_windows: Rc<Cell<usize>>, workspace: RemoteWorkspace) {
    ui_interface::start_option_status_sync();
    super::account::refresh_current_user(|| {});
    trigger_lan_discover();

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&crate::get_app_name());
    window.set_default_size(940, 600);

    open_windows.set(open_windows.get() + 1);

    // 2-column RustDesk Linux layout
    let main_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);

    // ===== LEFT SIDEBAR ("Your Desktop") =====
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 14);
    sidebar.set_size_request(280, -1);
    sidebar.style_context().add_class("rd-sidebar");

    // Top bar inside sidebar: App Logo + Name + Settings button
    let brand_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    if let Some(logo) = load_app_icon_pixbuf(Some(26)) {
        let img = gtk::Image::from_pixbuf(Some(&logo));
        brand_row.pack_start(&img, false, false, 0);
    }
    let brand_lbl = gtk::Label::new(Some(&crate::get_app_name()));
    brand_lbl.set_halign(gtk::Align::Start);
    brand_lbl.style_context().add_class("rd-title");
    let settings_btn = icon_button("preferences-system-symbolic", &tr("Settings"));
    brand_row.pack_start(&brand_lbl, true, true, 0);
    brand_row.pack_start(&settings_btn, false, false, 0);
    sidebar.pack_start(&brand_row, false, false, 0);

    sidebar.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);

    let your_desk_lbl = gtk::Label::new(Some(&tr("Your Desktop")));
    your_desk_lbl.set_halign(gtk::Align::Start);
    your_desk_lbl.style_context().add_class("rd-section-title");
    sidebar.pack_start(&your_desk_lbl, false, false, 0);

    // ID block
    let id_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let id_caption = gtk::Label::new(Some(&tr("ID")));
    id_caption.set_halign(gtk::Align::Start);
    id_caption.style_context().add_class("rd-section-title");
    let id_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let id_value = gtk::Label::new(Some(&format_id(&Config::get_id())));
    id_value.set_selectable(true);
    id_value.set_halign(gtk::Align::Start);
    id_value.style_context().add_class("rd-id-display");
    let copy_id_btn = icon_button("edit-copy-symbolic", &tr("Copy"));
    id_row.pack_start(&id_value, true, true, 0);
    id_row.pack_start(&copy_id_btn, false, false, 0);
    id_box.pack_start(&id_caption, false, false, 0);
    id_box.pack_start(&id_row, false, false, 0);
    sidebar.pack_start(&id_box, false, false, 0);

    // One-time Password block
    let pwd_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let pwd_caption = gtk::Label::new(Some(&tr("One-time Password")));
    pwd_caption.set_halign(gtk::Align::Start);
    pwd_caption.style_context().add_class("rd-section-title");
    let pwd_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let pwd_visible = Rc::new(Cell::new(false));
    let pwd_value = gtk::Label::new(Some("••••••••"));
    pwd_value.set_selectable(true);
    pwd_value.set_halign(gtk::Align::Start);
    pwd_value.style_context().add_class("rd-pwd-display");
    let toggle_pwd_btn = icon_button("view-reveal-symbolic", &tr("Show"));
    let refresh_pwd_btn = gtk::Button::with_label("↻");
    refresh_pwd_btn.set_tooltip_text(Some(&tr("Refresh Password")));
    let copy_pwd_btn = icon_button("edit-copy-symbolic", &tr("Copy"));
    pwd_row.pack_start(&pwd_value, true, true, 0);
    pwd_row.pack_start(&toggle_pwd_btn, false, false, 0);
    pwd_row.pack_start(&refresh_pwd_btn, false, false, 0);
    pwd_row.pack_start(&copy_pwd_btn, false, false, 0);
    pwd_box.pack_start(&pwd_caption, false, false, 0);
    pwd_box.pack_start(&pwd_row, false, false, 0);
    sidebar.pack_start(&pwd_box, false, false, 0);

    let desk_tip = gtk::Label::new(Some(&tr("desk_tip")));
    desk_tip.set_line_wrap(true);
    desk_tip.set_xalign(0.0);
    desk_tip.style_context().add_class("rd-section-title");
    sidebar.pack_start(&desk_tip, false, false, 4);

    // Spacer to push status to bottom
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar.pack_start(&spacer, true, true, 0);

    sidebar.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let status_label = gtk::Label::new(Some(&format!("● {}", tr("Connecting..."))));
    status_label.set_halign(gtk::Align::Start);
    status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status_label.style_context().add_class("rd-status-connecting");
    let net_quick_btn = gtk::Button::with_label("⚙");
    net_quick_btn.set_relief(gtk::ReliefStyle::None);
    net_quick_btn.set_tooltip_text(Some(&tr("ID/Relay Server")));
    status_row.pack_start(&status_label, true, true, 0);
    status_row.pack_start(&net_quick_btn, false, false, 0);
    sidebar.pack_start(&status_row, false, false, 0);

    // ===== RIGHT WORKSPACE =====
    let right_vbox = gtk::Box::new(gtk::Orientation::Vertical, 14);
    right_vbox.set_margin_top(16);
    right_vbox.set_margin_bottom(16);
    right_vbox.set_margin_start(16);
    right_vbox.set_margin_end(16);

    // Control Remote Desktop card
    let remote_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    remote_card.style_context().add_class("rd-card");
    let remote_title = gtk::Label::new(Some(&tr("Control Remote Desktop")));
    remote_title.set_halign(gtk::Align::Start);
    remote_title.style_context().add_class("rd-title");

    let remote_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let peer_entry = gtk::Entry::new();
    peer_entry.set_placeholder_text(Some(&tr("Enter Remote ID")));
    let connect_btn = gtk::Button::with_label(&tr("Connect"));
    connect_btn.style_context().add_class("rd-primary-btn");
    let transfer_btn = icon_button("network-transmit-receive-symbolic", &tr("Transfer file"));
    remote_row.pack_start(&peer_entry, true, true, 0);
    remote_row.pack_start(&connect_btn, false, false, 0);
    remote_row.pack_start(&transfer_btn, false, false, 0);

    remote_card.pack_start(&remote_title, false, false, 0);
    remote_card.pack_start(&remote_row, false, false, 0);
    right_vbox.pack_start(&remote_card, false, false, 0);

    // Peer Notebook: Recent Sessions / Favorites / Discovered (LAN)
    let notebook = gtk::Notebook::new();

    let make_flowbox_tab = || {
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        let fb = gtk::FlowBox::new();
        fb.set_valign(gtk::Align::Start);
        fb.set_selection_mode(gtk::SelectionMode::None);
        fb.set_row_spacing(10);
        fb.set_column_spacing(10);
        fb.set_margin_top(10);
        fb.set_margin_bottom(10);
        fb.set_margin_start(10);
        fb.set_margin_end(10);
        fb.set_max_children_per_line(4);
        scroll.add(&fb);
        (scroll, fb)
    };

    let (recent_scroll, recent_fb) = make_flowbox_tab();
    let (fav_scroll, fav_fb) = make_flowbox_tab();

    let lan_vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let lan_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    lan_toolbar.set_margin_top(8);
    lan_toolbar.set_margin_start(10);
    lan_toolbar.set_margin_end(10);
    let lan_refresh_btn = gtk::Button::with_label(&tr("Refresh"));
    lan_toolbar.pack_end(&lan_refresh_btn, false, false, 0);
    let (lan_scroll, lan_fb) = make_flowbox_tab();
    lan_vbox.pack_start(&lan_toolbar, false, false, 0);
    lan_vbox.pack_start(&lan_scroll, true, true, 0);

    notebook.append_page(&recent_scroll, Some(&gtk::Label::new(Some(&tr("Recent Sessions")))));
    notebook.append_page(&fav_scroll, Some(&gtk::Label::new(Some(&tr("Favorites")))));
    notebook.append_page(&lan_vbox, Some(&gtk::Label::new(Some(&tr("Discovered")))));
    if !hbb_common::config::is_disable_account() {
        if !hbb_common::config::is_disable_ab() {
            let page = super::address_book::build_tab(&window, workspace.clone(), open_windows.clone());
            notebook.append_page(&page, Some(&gtk::Label::new(Some(&tr("Address book")))));
        }
        if !super::accessible::is_disabled() {
            let page = super::accessible::build_tab(&window, workspace.clone(), open_windows.clone());
            notebook.append_page(&page, Some(&gtk::Label::new(Some(&tr("Accessible devices")))));
        }
    }
    right_vbox.pack_start(&notebook, true, true, 0);

    main_hbox.pack_start(&sidebar, false, false, 0);
    main_hbox.pack_start(&right_vbox, true, true, 0);
    window.add(&main_hbox);

    // Refresh peer cards closure
    let refresh_peers: Rc<dyn Fn()> = {
        let recent_fb = recent_fb.clone();
        let fav_fb = fav_fb.clone();
        let lan_fb = lan_fb.clone();
        let ws = workspace.clone();
        let ow = open_windows.clone();
        let self_ref: Rc<std::cell::RefCell<Option<Rc<dyn Fn()>>>> =
            Rc::new(std::cell::RefCell::new(None));
        let self_ref_inner = self_ref.clone();
        let f: Rc<dyn Fn()> = Rc::new(move || {
            let Some(cb) = self_ref_inner.borrow().clone() else {
                return;
            };
            let favs: HashSet<String> = ui_interface::get_fav().into_iter().collect();
            let peers = PeerConfig::peers(None);

            clear_flowbox(&recent_fb);
            clear_flowbox(&fav_fb);

            if peers.is_empty() {
                let empty = gtk::Label::new(Some(&tr("Empty")));
                empty.set_margin_top(24);
                recent_fb.add(&empty);
            } else {
                for (id, _, peer) in &peers {
                    let is_fav = favs.contains(id);
                    let card = build_peer_card(
                        id.clone(),
                        peer.info.hostname.clone(),
                        peer.info.platform.clone(),
                        is_fav,
                        true,
                        ws.clone(),
                        ow.clone(),
                        cb.clone(),
                    );
                    recent_fb.add(&card);

                    if is_fav {
                        let fav_card = build_peer_card(
                            id.clone(),
                            peer.info.hostname.clone(),
                            peer.info.platform.clone(),
                            true,
                            true,
                            ws.clone(),
                            ow.clone(),
                            cb.clone(),
                        );
                        fav_fb.add(&fav_card);
                    }
                }
            }
            if fav_fb.children().is_empty() {
                let empty = gtk::Label::new(Some(&tr("Empty")));
                empty.set_margin_top(24);
                fav_fb.add(&empty);
            }

            // LAN discovered peers
            clear_flowbox(&lan_fb);
            let lan_peers = ui_interface::get_lan_peers();
            if lan_peers.is_empty() {
                let empty = gtk::Label::new(Some(&tr("Empty")));
                empty.set_margin_top(24);
                lan_fb.add(&empty);
            } else {
                for p in lan_peers {
                    let id = p.get("id").cloned().unwrap_or_default();
                    if id.is_empty() {
                        continue;
                    }
                    let hostname = p.get("hostname").cloned().unwrap_or_default();
                    let platform = p.get("platform").cloned().unwrap_or_default();
                    let is_fav = favs.contains(&id);
                    let card = build_peer_card(
                        id,
                        hostname,
                        platform,
                        is_fav,
                        false,
                        ws.clone(),
                        ow.clone(),
                        cb.clone(),
                    );
                    lan_fb.add(&card);
                }
            }

            recent_fb.show_all();
            fav_fb.show_all();
            lan_fb.show_all();
        });
        *self_ref.borrow_mut() = Some(f.clone());
        f
    };

    refresh_peers();

    // Actions
    {
        copy_id_btn.connect_clicked(move |_| {
            let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            cb.set_text(&Config::get_id());
        });
    }
    {
        let vis = pwd_visible.clone();
        let pwd_lbl = pwd_value.clone();
        toggle_pwd_btn.connect_clicked(move |btn| {
            let now_vis = !vis.get();
            vis.set(now_vis);
            if now_vis {
                pwd_lbl.set_text(&ui_interface::temporary_password());
                set_btn_icon(btn, "view-conceal-symbolic", &tr("Hide"));
            } else {
                pwd_lbl.set_text("••••••••");
                set_btn_icon(btn, "view-reveal-symbolic", &tr("Show"));
            }
        });
    }
    refresh_pwd_btn.connect_clicked(|_| {
        ui_interface::update_temporary_password();
    });
    copy_pwd_btn.connect_clicked(|_| {
        let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        cb.set_text(&ui_interface::temporary_password());
    });
    {
        let win = window.clone();
        settings_btn.connect_clicked(move |_| {
            open_settings_window(&win, 0);
        });
    }
    {
        let win = window.clone();
        net_quick_btn.connect_clicked(move |_| {
            open_settings_window(&win, 2);
        });
    }
    {
        let entry = peer_entry.clone();
        let ws = workspace.clone();
        let refresh = refresh_peers.clone();
        connect_btn.connect_clicked(move |_| {
            let id = entry.text().to_string();
            ws.open_session(id, None);
            refresh();
        });
    }
    {
        let entry = peer_entry.clone();
        let ow = open_windows.clone();
        transfer_btn.connect_clicked(move |_| {
            let id = entry.text().to_string();
            open_file_transfer_window(id, None, ow.clone());
        });
    }
    {
        let ws = workspace.clone();
        let refresh = refresh_peers.clone();
        peer_entry.connect_activate(move |entry| {
            let id = entry.text().to_string();
            ws.open_session(id, None);
            refresh();
        });
    }
    {
        let refresh = refresh_peers.clone();
        lan_refresh_btn.connect_clicked(move |_| {
            trigger_lan_discover();
            refresh();
        });
    }
    {
        let refresh = refresh_peers.clone();
        notebook.connect_switch_page(move |_, _, page_num| {
            if page_num == 2 {
                trigger_lan_discover();
            }
            refresh();
        });
    }

    // Periodic status/ID/password refresh
    {
        let id_lbl = id_value.clone();
        let pwd_lbl = pwd_value.clone();
        let vis = pwd_visible.clone();
        let st_lbl = status_label.clone();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let id = Config::get_id();
            if !id.is_empty() {
                id_lbl.set_text(&format_id(&id));
            }
            if vis.get() {
                let pwd = ui_interface::temporary_password();
                if !pwd.is_empty() {
                    pwd_lbl.set_text(&pwd);
                }
            }
            let st = ui_interface::get_connect_status();
            let ctx = st_lbl.style_context();
            ctx.remove_class("rd-status-ready");
            ctx.remove_class("rd-status-connecting");
            ctx.remove_class("rd-status-error");
            match st.status_num {
                1 => {
                    ctx.add_class("rd-status-ready");
                    st_lbl.set_text(&format!("● {}", tr("Ready")));
                }
                -1 => {
                    ctx.add_class("rd-status-error");
                    st_lbl.set_text(&format!("● {}", tr("Not ready. Please check your connection")));
                }
                _ => {
                    ctx.add_class("rd-status-connecting");
                    st_lbl.set_text(&format!("● {}", tr("Connecting...")));
                }
            }
            st_lbl.set_tooltip_text(Some(&st_lbl.text()));
            glib::ControlFlow::Continue
        });
    }

    {
        let count = open_windows.clone();
        window.connect_delete_event(move |_, _| {
            let remaining = count.get().saturating_sub(1);
            count.set(remaining);
            if remaining == 0 {
                gtk::main_quit();
            }
            Propagation::Proceed
        });
    }

    window.show_all();
}

fn icon_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    set_btn_icon(&btn, icon_name, tooltip);
    btn.set_always_show_image(true);
    btn
}

fn set_btn_icon(btn: &gtk::Button, icon_name: &str, tooltip: &str) {
    btn.set_image(Some(&gtk::Image::from_icon_name(
        Some(icon_name),
        gtk::IconSize::Button,
    )));
    btn.set_tooltip_text(Some(tooltip));
}
