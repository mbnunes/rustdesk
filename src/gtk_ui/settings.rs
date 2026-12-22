use base::config::keys;
use gtk::prelude::*;
use hbb_common::config::{option2bool, UserDefaultConfig};

use super::tr;
use crate::{lang, ui_interface};

pub(crate) fn is_valid_port_input(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty() || matches!(trimmed.parse::<u16>(), Ok(p) if p > 0)
}

pub(crate) fn bool_to_option(key: &str, active: bool) -> String {
    if key.starts_with("enable-") {
        if active {
            String::new()
        } else {
            "N".to_owned()
        }
    } else if active {
        "Y".to_owned()
    } else {
        String::new()
    }
}

pub(crate) fn apply_theme_from_config() {
    let theme = ui_interface::get_local_option(keys::OPTION_THEME.to_owned());
    if let Some(settings) = gtk::Settings::default() {
        match theme.as_str() {
            "dark" => settings.set_gtk_application_prefer_dark_theme(true),
            "light" => settings.set_gtk_application_prefer_dark_theme(false),
            _ => {}
        }
    }
}

fn add_option_checkbox(container: &gtk::Box, key: &'static str, label_key: &str) {
    let chk = gtk::CheckButton::with_label(&tr(label_key));
    let cur = option2bool(key, &ui_interface::get_option(key));
    chk.set_active(cur);
    chk.connect_toggled(move |b| {
        ui_interface::set_option(key.to_owned(), bool_to_option(key, b.is_active()));
    });
    container.pack_start(&chk, false, false, 0);
}

fn section_heading(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.set_halign(gtk::Align::Start);
    lbl.set_margin_top(6);
    lbl.style_context().add_class("rd-section-title");
    lbl
}

fn build_general_tab() -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    // Theme
    vbox.pack_start(&section_heading(&tr("Theme")), false, false, 0);
    let theme_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let theme_lbl = gtk::Label::new(Some(&format!("{}:", tr("Theme"))));
    theme_lbl.set_halign(gtk::Align::Start);
    let theme_combo = gtk::ComboBoxText::new();
    theme_combo.append(Some("system"), &tr("Follow System"));
    theme_combo.append(Some("light"), &tr("Light"));
    theme_combo.append(Some("dark"), &tr("Dark"));
    let cur_theme = ui_interface::get_local_option(keys::OPTION_THEME.to_owned());
    if !theme_combo.set_active_id(Some(if cur_theme.is_empty() {
        "system"
    } else {
        &cur_theme
    })) {
        theme_combo.set_active_id(Some("system"));
    }
    theme_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            let val = if id == "system" {
                String::new()
            } else {
                id.to_string()
            };
            ui_interface::set_local_option(keys::OPTION_THEME.to_owned(), val);
            apply_theme_from_config();
        }
    });
    theme_row.pack_start(&theme_lbl, false, false, 0);
    theme_row.pack_start(&theme_combo, true, true, 0);
    vbox.pack_start(&theme_row, false, false, 0);

    // Language
    vbox.pack_start(&section_heading(&tr("Language")), false, false, 0);
    let lang_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let lang_lbl = gtk::Label::new(Some(&format!("{}:", tr("Language"))));
    lang_lbl.set_halign(gtk::Align::Start);
    let lang_combo = gtk::ComboBoxText::new();
    lang_combo.append(Some(""), &tr("Default"));
    let mut langs: Vec<(&str, &str)> = lang::LANGS.iter().copied().collect();
    langs.sort_by(|a, b| a.0.cmp(b.0));
    for (code, name) in langs {
        lang_combo.append(Some(code), &format!("{name} ({code})"));
    }
    let cur_lang = ui_interface::get_local_option("lang".to_owned());
    if !lang_combo.set_active_id(Some(&cur_lang)) {
        lang_combo.set_active_id(Some(""));
    }
    let lang_note = gtk::Label::new(None);
    lang_note.set_halign(gtk::Align::Start);
    lang_note.style_context().add_class("rd-section-title");
    {
        let note = lang_note.clone();
        lang_combo.connect_changed(move |combo| {
            if let Some(id) = combo.active_id() {
                ui_interface::set_local_option("lang".to_owned(), id.to_string());
                note.set_text(&tr("Restart to apply"));
            }
        });
    }
    lang_row.pack_start(&lang_lbl, false, false, 0);
    lang_row.pack_start(&lang_combo, true, true, 0);
    vbox.pack_start(&lang_row, false, false, 0);
    vbox.pack_start(&lang_note, false, false, 0);

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    vbox.pack_start(&section_heading(&tr("General")), false, false, 0);
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_LAN_DISCOVERY, "Enable LAN discovery");
    add_option_checkbox(
        &vbox,
        keys::OPTION_ALLOW_REMOTE_CONFIG_MODIFICATION,
        "Allow remote configuration modification",
    );
    add_option_checkbox(
        &vbox,
        keys::OPTION_ALLOW_AUTO_RECORD_INCOMING,
        "Automatically record incoming sessions",
    );
    add_option_checkbox(
        &vbox,
        keys::OPTION_ALLOW_AUTO_RECORD_OUTGOING,
        "Automatically record outgoing sessions",
    );

    scroll.add(&vbox);
    scroll
}

fn show_set_permanent_password_dialog(parent: &gtk::Window, status_lbl: gtk::Label) {
    let dlg = gtk::Dialog::with_buttons(
        Some(&tr("Set permanent password")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dlg.set_default_response(gtk::ResponseType::Ok);
    dlg.set_default_size(380, 180);

    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(14);
    c.set_margin_end(14);

    let pw1 = gtk::Entry::new();
    pw1.set_visibility(false);
    pw1.set_placeholder_text(Some(&tr("Password")));

    let pw2 = gtk::Entry::new();
    pw2.set_visibility(false);
    pw2.set_activates_default(true);
    pw2.set_placeholder_text(Some(&tr("Confirmation")));

    let show_chk = gtk::CheckButton::with_label(&tr("Show"));
    {
        let e1 = pw1.clone();
        let e2 = pw2.clone();
        show_chk.connect_toggled(move |b| {
            let v = b.is_active();
            e1.set_visibility(v);
            e2.set_visibility(v);
        });
    }

    c.pack_start(&pw1, false, false, 0);
    c.pack_start(&pw2, false, false, 0);
    c.pack_start(&show_chk, false, false, 0);
    dlg.show_all();

    if dlg.run() == gtk::ResponseType::Ok {
        let p1 = pw1.text().to_string();
        let p2 = pw2.text().to_string();
        if p1 != p2 {
            status_lbl.set_text(&tr("The confirmation is not identical."));
        } else if p1.is_empty() {
            if ui_interface::set_permanent_password_with_result(String::new()) {
                status_lbl.set_text(&tr("Password cleared"));
            }
        } else if ui_interface::set_permanent_password_with_result(p1) {
            status_lbl.set_text(&tr("Successful"));
        } else {
            status_lbl.set_text(&tr("Failed"));
        }
    }
    dlg.close();
}

fn show_2fa_setup_dialog(parent: &gtk::Window, status_lbl: gtk::Label) {
    let secret_url = ui_interface::generate2fa();
    let dlg = gtk::Dialog::with_buttons(
        Some(&tr("Two-factor authentication")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dlg.set_default_response(gtk::ResponseType::Ok);
    dlg.set_default_size(460, 220);

    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(14);
    c.set_margin_end(14);

    let info = gtk::Label::new(Some(&format!(
        "{}\n\n{secret_url}",
        tr("2fa_tip")
    )));
    info.set_line_wrap(true);
    info.set_selectable(true);
    c.pack_start(&info, false, false, 0);

    let code_entry = gtk::Entry::new();
    code_entry.set_activates_default(true);
    code_entry.set_placeholder_text(Some("6-digit 2FA code"));
    c.pack_start(&code_entry, false, false, 0);

    dlg.show_all();
    if dlg.run() == gtk::ResponseType::Ok {
        let code = code_entry.text().trim().to_owned();
        if ui_interface::verify2fa(code) {
            status_lbl.set_text(&tr("Enabled"));
        } else {
            status_lbl.set_text(&tr("Failed"));
        }
    }
    dlg.close();
}

fn build_security_tab(parent: &gtk::Window) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    // Password / Unattended access
    vbox.pack_start(&section_heading(&tr("Password")), false, false, 0);

    let method_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let method_lbl = gtk::Label::new(Some(&format!("{}:", tr("Verification method"))));
    let method_combo = gtk::ComboBoxText::new();
    method_combo.append(Some("use-both-passwords"), &tr("Use both passwords"));
    method_combo.append(
        Some("use-temporary-password"),
        &tr("Use one-time password"),
    );
    method_combo.append(
        Some("use-permanent-password"),
        &tr("Use permanent password"),
    );
    let cur_method = ui_interface::get_option(keys::OPTION_VERIFICATION_METHOD);
    if !method_combo.set_active_id(Some(if cur_method.is_empty() {
        "use-both-passwords"
    } else {
        &cur_method
    })) {
        method_combo.set_active_id(Some("use-both-passwords"));
    }
    method_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            ui_interface::set_option(keys::OPTION_VERIFICATION_METHOD.to_owned(), id.to_string());
        }
    });
    method_row.pack_start(&method_lbl, false, false, 0);
    method_row.pack_start(&method_combo, true, true, 0);
    vbox.pack_start(&method_row, false, false, 0);

    // Permanent password button + status
    let perm_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let perm_btn = gtk::Button::with_label(&tr("Set permanent password"));
    let perm_status = gtk::Label::new(Some(if ui_interface::is_permanent_password_set() {
        "● Set"
    } else {
        "○ Not set"
    }));
    perm_status.set_halign(gtk::Align::Start);
    {
        let pwin = parent.clone();
        let st = perm_status.clone();
        perm_btn.connect_clicked(move |_| {
            show_set_permanent_password_dialog(&pwin, st.clone());
        });
    }
    perm_row.pack_start(&perm_btn, false, false, 0);
    perm_row.pack_start(&perm_status, true, true, 0);
    vbox.pack_start(&perm_row, false, false, 0);

    // One-time password length
    let len_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let len_lbl = gtk::Label::new(Some(&format!("{}:", tr("One-time password length"))));
    let len_combo = gtk::ComboBoxText::new();
    for n in ["6", "8", "10"] {
        len_combo.append(Some(n), n);
    }
    let cur_len = ui_interface::get_option(keys::OPTION_TEMPORARY_PASSWORD_LENGTH);
    if !len_combo.set_active_id(Some(if cur_len.is_empty() { "6" } else { &cur_len })) {
        len_combo.set_active_id(Some("6"));
    }
    len_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            ui_interface::set_option(
                keys::OPTION_TEMPORARY_PASSWORD_LENGTH.to_owned(),
                id.to_string(),
            );
        }
    });
    len_row.pack_start(&len_lbl, false, false, 0);
    len_row.pack_start(&len_combo, false, false, 0);
    vbox.pack_start(&len_row, false, false, 0);

    // Approve mode
    let approve_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let approve_lbl = gtk::Label::new(Some(&format!("{}:", tr("Approve mode"))));
    let approve_combo = gtk::ComboBoxText::new();
    approve_combo.append(Some(""), &tr("Accept sessions via password or click"));
    approve_combo.append(Some("password"), &tr("Accept sessions via password"));
    approve_combo.append(Some("click"), &tr("Accept sessions via click"));
    let cur_approve = ui_interface::get_option(keys::OPTION_APPROVE_MODE);
    if !approve_combo.set_active_id(Some(&cur_approve)) {
        approve_combo.set_active_id(Some(""));
    }
    approve_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            ui_interface::set_option(keys::OPTION_APPROVE_MODE.to_owned(), id.to_string());
        }
    });
    approve_row.pack_start(&approve_lbl, false, false, 0);
    approve_row.pack_start(&approve_combo, true, true, 0);
    vbox.pack_start(&approve_row, false, false, 0);

    // 2FA
    let tfa_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let tfa_status = gtk::Label::new(Some(&if ui_interface::has_valid_2fa() {
        format!("2FA: {}", tr("Enabled"))
    } else {
        format!("2FA: {}", tr("Disabled"))
    }));
    tfa_status.set_halign(gtk::Align::Start);
    let tfa_btn = gtk::Button::with_label(&tr("Two-factor authentication"));
    let tfa_clear_btn = gtk::Button::with_label(&tr("Disable"));
    {
        let pwin = parent.clone();
        let st = tfa_status.clone();
        tfa_btn.connect_clicked(move |_| {
            show_2fa_setup_dialog(&pwin, st.clone());
        });
    }
    {
        let st = tfa_status.clone();
        tfa_clear_btn.connect_clicked(move |_| {
            match ui_interface::set_auth_option("2fa".to_owned(), String::new()) {
                Ok(()) => st.set_text(&format!("2FA: {}", tr("Disabled"))),
                Err(_) => st.set_text(&format!("2FA: {}", tr("Failed"))),
            }
        });
    }
    tfa_row.pack_start(&tfa_status, true, true, 0);
    tfa_row.pack_start(&tfa_btn, false, false, 0);
    tfa_row.pack_start(&tfa_clear_btn, false, false, 0);
    vbox.pack_start(&tfa_row, false, false, 0);

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);

    // Incoming control permissions
    vbox.pack_start(&section_heading(&tr("Permissions")), false, false, 0);
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_KEYBOARD, "Enable keyboard/mouse");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_CLIPBOARD, "Enable clipboard");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_AUDIO, "Enable audio");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_FILE_TRANSFER, "Enable file transfer");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_TUNNEL, "Enable TCP tunneling");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_REMOTE_RESTART, "Enable remote restart");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_RECORD_SESSION, "Enable recording session");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_BLOCK_INPUT, "Enable blocking user input");

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);

    // IP Whitelist
    vbox.pack_start(&section_heading(&tr("Use IP Whitelisting")), false, false, 0);
    let wl_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let wl_entry = gtk::Entry::new();
    wl_entry.set_placeholder_text(Some("192.168.1.0/24, 10.0.0.5"));
    wl_entry.set_text(&ui_interface::get_option(keys::OPTION_WHITELIST));
    let wl_save = gtk::Button::with_label(&tr("Apply"));
    {
        let e = wl_entry.clone();
        wl_save.connect_clicked(move |_| {
            ui_interface::set_option(keys::OPTION_WHITELIST.to_owned(), e.text().trim().to_owned());
        });
    }
    wl_row.pack_start(&wl_entry, true, true, 0);
    wl_row.pack_start(&wl_save, false, false, 0);
    vbox.pack_start(&wl_row, false, false, 0);

    scroll.add(&vbox);
    scroll
}

fn build_network_tab() -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    // ID / Relay / API / Key
    vbox.pack_start(&section_heading(&tr("ID/Relay Server")), false, false, 0);
    let srv_grid = gtk::Grid::new();
    srv_grid.set_row_spacing(6);
    srv_grid.set_column_spacing(8);

    let id_entry = gtk::Entry::new();
    id_entry.set_hexpand(true);
    id_entry.set_text(&ui_interface::get_option(
        keys::OPTION_CUSTOM_RENDEZVOUS_SERVER,
    ));

    let relay_entry = gtk::Entry::new();
    relay_entry.set_hexpand(true);
    relay_entry.set_text(&ui_interface::get_option(keys::OPTION_RELAY_SERVER));

    let api_entry = gtk::Entry::new();
    api_entry.set_hexpand(true);
    api_entry.set_text(&ui_interface::get_option(keys::OPTION_API_SERVER));

    let key_entry = gtk::Entry::new();
    key_entry.set_hexpand(true);
    key_entry.set_text(&ui_interface::get_option(keys::OPTION_KEY));

    for (row, (lbl_key, entry)) in [
        ("ID Server", &id_entry),
        ("Relay Server", &relay_entry),
        ("API Server", &api_entry),
        ("Key", &key_entry),
    ]
    .iter()
    .enumerate()
    {
        let lbl = gtk::Label::new(Some(&format!("{}:", tr(lbl_key))));
        lbl.set_halign(gtk::Align::End);
        srv_grid.attach(&lbl, 0, row as i32, 1, 1);
        srv_grid.attach(*entry, 1, row as i32, 1, 1);
    }
    vbox.pack_start(&srv_grid, false, false, 0);

    let srv_btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let srv_status = gtk::Label::new(None);
    srv_status.set_halign(gtk::Align::Start);
    let srv_save_btn = gtk::Button::with_label(&tr("Apply"));
    srv_save_btn.style_context().add_class("rd-primary-btn");
    {
        let id_e = id_entry.clone();
        let rel_e = relay_entry.clone();
        let api_e = api_entry.clone();
        let key_e = key_entry.clone();
        let st = srv_status.clone();
        srv_save_btn.connect_clicked(move |_| {
            let old_api = ui_interface::get_api_server();
            ui_interface::set_option(
                keys::OPTION_CUSTOM_RENDEZVOUS_SERVER.to_owned(),
                id_e.text().trim().to_owned(),
            );
            ui_interface::set_option(
                keys::OPTION_RELAY_SERVER.to_owned(),
                rel_e.text().trim().to_owned(),
            );
            ui_interface::set_option(
                keys::OPTION_API_SERVER.to_owned(),
                api_e.text().trim().to_owned(),
            );
            ui_interface::set_option(keys::OPTION_KEY.to_owned(), key_e.text().trim().to_owned());
            super::account::handle_api_server_changed(&old_api);
            st.set_text(&tr("Successful"));
        });
    }
    srv_btn_row.pack_start(&srv_status, true, true, 0);
    srv_btn_row.pack_end(&srv_save_btn, false, false, 0);
    vbox.pack_start(&srv_btn_row, false, false, 0);

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);

    // Direct IP access & transport flags
    vbox.pack_start(&section_heading(&tr("Direct IP Access")), false, false, 0);
    add_option_checkbox(&vbox, keys::OPTION_DIRECT_SERVER, "Enable direct IP access");

    let port_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let port_lbl = gtk::Label::new(Some(&format!("{}:", tr("Port"))));
    let port_entry = gtk::Entry::new();
    port_entry.set_placeholder_text(Some("21118"));
    port_entry.set_text(&ui_interface::get_option(keys::OPTION_DIRECT_ACCESS_PORT));
    let port_status = gtk::Label::new(None);
    let port_save = gtk::Button::with_label(&tr("Apply"));
    {
        let e = port_entry.clone();
        let st = port_status.clone();
        port_save.connect_clicked(move |_| {
            let val = e.text().trim().to_owned();
            if is_valid_port_input(&val) {
                ui_interface::set_option(keys::OPTION_DIRECT_ACCESS_PORT.to_owned(), val);
                st.set_text(&tr("Successful"));
            } else {
                st.set_text(&format!("{} (1-65535)", tr("Error")));
            }
        });
    }
    port_row.pack_start(&port_lbl, false, false, 0);
    port_row.pack_start(&port_entry, true, true, 0);
    port_row.pack_start(&port_save, false, false, 0);
    port_row.pack_start(&port_status, false, false, 0);
    vbox.pack_start(&port_row, false, false, 0);

    add_option_checkbox(&vbox, "force-always-relay", "Always connect via relay");
    add_option_checkbox(&vbox, keys::OPTION_ALLOW_WEBSOCKET, "Enable WebSocket");

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);

    // SOCKS5 Proxy
    vbox.pack_start(&section_heading(&tr("Proxy")), false, false, 0);
    let socks = ui_interface::get_socks();
    let proxy_grid = gtk::Grid::new();
    proxy_grid.set_row_spacing(6);
    proxy_grid.set_column_spacing(8);

    let px_host = gtk::Entry::new();
    px_host.set_hexpand(true);
    px_host.set_placeholder_text(Some("127.0.0.1:1080"));
    px_host.set_text(socks.first().map(|s| s.as_str()).unwrap_or(""));

    let px_user = gtk::Entry::new();
    px_user.set_hexpand(true);
    px_user.set_text(socks.get(1).map(|s| s.as_str()).unwrap_or(""));

    let px_pass = gtk::Entry::new();
    px_pass.set_hexpand(true);
    px_pass.set_visibility(false);
    px_pass.set_text(socks.get(2).map(|s| s.as_str()).unwrap_or(""));

    for (row, (lbl_key, entry)) in [
        ("Socks5 Server", &px_host),
        ("Username", &px_user),
        ("Password", &px_pass),
    ]
    .iter()
    .enumerate()
    {
        let lbl = gtk::Label::new(Some(&format!("{}:", tr(lbl_key))));
        lbl.set_halign(gtk::Align::End);
        proxy_grid.attach(&lbl, 0, row as i32, 1, 1);
        proxy_grid.attach(*entry, 1, row as i32, 1, 1);
    }
    vbox.pack_start(&proxy_grid, false, false, 0);

    let px_btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let px_status = gtk::Label::new(None);
    px_status.set_halign(gtk::Align::Start);
    let px_save = gtk::Button::with_label(&tr("Apply"));
    {
        let h = px_host.clone();
        let u = px_user.clone();
        let p = px_pass.clone();
        let st = px_status.clone();
        px_save.connect_clicked(move |_| {
            ui_interface::set_socks(
                h.text().trim().to_owned(),
                u.text().trim().to_owned(),
                p.text().to_string(),
            );
            st.set_text(&tr("Successful"));
        });
    }
    px_btn_row.pack_start(&px_status, true, true, 0);
    px_btn_row.pack_end(&px_save, false, false, 0);
    vbox.pack_start(&px_btn_row, false, false, 0);

    scroll.add(&vbox);
    scroll
}

fn build_display_tab() -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    vbox.pack_start(&section_heading(&tr("Default View Style")), false, false, 0);
    let view_combo = gtk::ComboBoxText::new();
    view_combo.append(Some("shrink"), &tr("Shrink"));
    view_combo.append(Some("original"), &tr("Original"));
    let cur_view = UserDefaultConfig::load().get("view_style");
    if !view_combo.set_active_id(Some(if cur_view.is_empty() {
        "shrink"
    } else {
        &cur_view
    })) {
        view_combo.set_active_id(Some("shrink"));
    }
    view_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            UserDefaultConfig::load().set("view_style".to_owned(), id.to_string());
        }
    });
    vbox.pack_start(&view_combo, false, false, 0);

    vbox.pack_start(&section_heading(&tr("Image Quality")), false, false, 0);
    let qual_combo = gtk::ComboBoxText::new();
    qual_combo.append(Some("best"), &tr("Good image quality"));
    qual_combo.append(Some("balanced"), &tr("Balanced"));
    qual_combo.append(Some("low"), &tr("Optimize reaction time"));
    let cur_q = UserDefaultConfig::load().get("image_quality");
    if !qual_combo.set_active_id(Some(if cur_q.is_empty() {
        "balanced"
    } else {
        &cur_q
    })) {
        qual_combo.set_active_id(Some("balanced"));
    }
    qual_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            UserDefaultConfig::load().set("image_quality".to_owned(), id.to_string());
        }
    });
    vbox.pack_start(&qual_combo, false, false, 0);

    vbox.pack_start(&section_heading(&tr("Codec")), false, false, 0);
    let codec_combo = gtk::ComboBoxText::new();
    for c in ["auto", "vp9", "vp8", "av1", "h264", "h265"] {
        codec_combo.append(Some(c), &c.to_uppercase());
    }
    let cur_codec = UserDefaultConfig::load().get("codec-preference");
    if !codec_combo.set_active_id(Some(if cur_codec.is_empty() {
        "auto"
    } else {
        &cur_codec
    })) {
        codec_combo.set_active_id(Some("auto"));
    }
    codec_combo.connect_changed(|combo| {
        if let Some(id) = combo.active_id() {
            UserDefaultConfig::load().set("codec-preference".to_owned(), id.to_string());
        }
    });
    vbox.pack_start(&codec_combo, false, false, 0);

    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_ABR, "Enable ABR");
    add_option_checkbox(&vbox, keys::OPTION_ENABLE_HWCODEC, "Enable hardware codec");

    scroll.add(&vbox);
    scroll
}

pub(crate) fn open_settings_window(parent: &gtk::Window, initial_page: u32) {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("{} - {}", crate::get_app_name(), tr("Settings")));
    window.set_default_size(640, 560);
    window.set_transient_for(Some(parent));

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let notebook = gtk::Notebook::new();
    notebook.set_tab_pos(gtk::PositionType::Left);

    notebook.append_page(
        &build_general_tab(),
        Some(&gtk::Label::new(Some(&tr("General")))),
    );
    notebook.append_page(
        &build_security_tab(&window),
        Some(&gtk::Label::new(Some(&tr("Security")))),
    );
    notebook.append_page(
        &build_network_tab(),
        Some(&gtk::Label::new(Some(&tr("Network")))),
    );
    notebook.append_page(
        &build_display_tab(),
        Some(&gtk::Label::new(Some(&tr("Display")))),
    );
    if !hbb_common::config::is_disable_account() {
        notebook.append_page(
            &super::account::build_account_tab(&window),
            Some(&gtk::Label::new(Some(&tr("Account")))),
        );
    }

    vbox.pack_start(&notebook, true, true, 0);

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_margin_top(8);
    footer.set_margin_bottom(8);
    footer.set_margin_start(12);
    footer.set_margin_end(12);
    let close_btn = gtk::Button::with_label(&tr("Close"));
    {
        let win = window.clone();
        close_btn.connect_clicked(move |_| win.close());
    }
    footer.pack_end(&close_btn, false, false, 0);
    vbox.pack_start(&footer, false, false, 0);

    window.add(&vbox);
    window.show_all();
    notebook.set_current_page(Some(initial_page));
    window.present();
}
