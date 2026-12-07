use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
};

use base::config::keys::OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW;
use gtk::{
    glib::{self, Propagation},
    prelude::*,
};
use hbb_common::config::option2bool;

use super::{append_bounded_chat_line, format_id, settings::apply_theme_from_config, tr};
use crate::ui_cm_interface::{self, Client, ConnectionManager, InvokeUiCM};

#[derive(Clone)]
struct CmClientInfo {
    id: i32,
    peer_id: String,
    name: String,
    authorized: bool,
    is_file_transfer: bool,
    is_view_camera: bool,
    is_terminal: bool,
    port_forward: String,
    keyboard: bool,
    clipboard: bool,
    audio: bool,
    file: bool,
    restart: bool,
    recording: bool,
    block_input: bool,
}

impl From<&Client> for CmClientInfo {
    fn from(c: &Client) -> Self {
        Self {
            id: c.id,
            peer_id: c.peer_id.clone(),
            name: c.name.clone(),
            authorized: c.authorized,
            is_file_transfer: c.is_file_transfer,
            is_view_camera: c.is_view_camera,
            is_terminal: c.is_terminal,
            port_forward: c.port_forward.clone(),
            keyboard: c.keyboard,
            clipboard: c.clipboard,
            audio: c.audio,
            file: c.file,
            restart: c.restart,
            recording: c.recording,
            block_input: c.block_input,
        }
    }
}

pub(crate) fn session_kind_label(
    is_file_transfer: bool,
    is_view_camera: bool,
    is_terminal: bool,
    port_forward: &str,
) -> String {
    if is_file_transfer {
        tr("Transfer file")
    } else if is_view_camera {
        tr("View Camera")
    } else if is_terminal {
        tr("Terminal")
    } else if !port_forward.is_empty() {
        format!("{}: {port_forward}", tr("TCP Tunneling"))
    } else {
        tr("Remote Desktop")
    }
}

enum CmEvent {
    AddConnection(CmClientInfo),
    RemoveConnection { id: i32, close: bool },
    NewMessage { id: i32, text: String },
    ChangeTheme,
}

#[derive(Clone, Default)]
struct GtkCmHandler {
    tx: Arc<Mutex<Option<glib::Sender<CmEvent>>>>,
}

impl GtkCmHandler {
    fn emit(&self, ev: CmEvent) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(ev);
        }
    }
}

impl InvokeUiCM for GtkCmHandler {
    fn add_connection(&self, client: &Client) {
        self.emit(CmEvent::AddConnection(CmClientInfo::from(client)));
    }

    fn remove_connection(&self, id: i32, close: bool) {
        self.emit(CmEvent::RemoveConnection { id, close });
    }

    fn new_message(&self, id: i32, text: String) {
        self.emit(CmEvent::NewMessage { id, text });
    }

    fn change_theme(&self, _dark: String) {
        self.emit(CmEvent::ChangeTheme);
    }

    fn change_language(&self) {}
    fn show_elevation(&self, _show: bool) {}
    fn update_voice_call_state(&self, _client: &Client) {}
    fn file_transfer_log(&self, _action: &str, _log: &str) {}
}

struct CmTabWidgets {
    page: gtk::Widget,
    status_label: gtk::Label,
    accept_row: gtk::Box,
    disconnect_btn: gtk::Button,
    chat_buffer: gtk::TextBuffer,
    chat_view: gtk::TextView,
}

fn append_chat_line(buf: &gtk::TextBuffer, view: &gtk::TextView, sender: &str, text: &str) {
    append_bounded_chat_line(buf, view, sender, text);
}

fn build_cm_tab(info: &CmClientInfo) -> (gtk::Box, CmTabWidgets) {
    let id = info.id;
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(14);
    vbox.set_margin_end(14);

    // Peer header card
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.style_context().add_class("rd-card");

    let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let peer_display = if info.name.is_empty() {
        format_id(&info.peer_id)
    } else {
        format!("{} ({})", info.name, format_id(&info.peer_id))
    };
    let peer_lbl = gtk::Label::new(Some(&peer_display));
    peer_lbl.set_halign(gtk::Align::Start);
    peer_lbl.style_context().add_class("rd-title");

    let kind = session_kind_label(
        info.is_file_transfer,
        info.is_view_camera,
        info.is_terminal,
        &info.port_forward,
    );
    let kind_badge = gtk::Label::new(Some(&kind));
    kind_badge.style_context().add_class("rd-peer-badge");

    header_row.pack_start(&peer_lbl, true, true, 0);
    header_row.pack_start(&kind_badge, false, false, 0);
    card.pack_start(&header_row, false, false, 0);

    let status_label = gtk::Label::new(Some(&if info.authorized {
        format!("● {}", tr("Connected"))
    } else {
        format!("● {}", tr("Incoming connection"))
    }));
    status_label.set_halign(gtk::Align::Start);
    status_label.style_context().add_class(if info.authorized {
        "rd-status-ready"
    } else {
        "rd-status-connecting"
    });
    card.pack_start(&status_label, false, false, 0);

    // Accept / Dismiss row (visible when awaiting user approval)
    let accept_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let accept_btn = gtk::Button::with_label(&tr("Accept"));
    accept_btn.style_context().add_class("rd-primary-btn");
    let dismiss_btn = gtk::Button::with_label(&tr("Dismiss"));
    accept_row.pack_start(&accept_btn, true, true, 0);
    accept_row.pack_start(&dismiss_btn, true, true, 0);
    accept_row.set_no_show_all(true);
    if !info.authorized {
        accept_row.show_all();
    }
    card.pack_start(&accept_row, false, false, 4);

    // Disconnect button (visible when authorized)
    let disconnect_btn = gtk::Button::with_label(&tr("Disconnect"));
    disconnect_btn.set_no_show_all(true);
    if info.authorized {
        disconnect_btn.show();
    }
    card.pack_start(&disconnect_btn, false, false, 0);

    vbox.pack_start(&card, false, false, 0);

    // Live per-session permissions
    let perm_frame = gtk::Frame::new(Some(&tr("Permissions")));
    let perm_grid = gtk::Grid::new();
    perm_grid.set_row_spacing(4);
    perm_grid.set_column_spacing(12);
    perm_grid.set_margin_top(6);
    perm_grid.set_margin_bottom(6);
    perm_grid.set_margin_start(10);
    perm_grid.set_margin_end(10);

    let perms: [(&str, &str, bool); 7] = [
        ("keyboard", "Enable keyboard/mouse", info.keyboard),
        ("clipboard", "Enable clipboard", info.clipboard),
        ("audio", "Enable audio", info.audio),
        ("file", "Enable file transfer", info.file),
        ("restart", "Enable remote restart", info.restart),
        ("recording", "Enable recording session", info.recording),
        ("block_input", "Enable blocking user input", info.block_input),
    ];
    let allow_perm_change = option2bool(
        OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW,
        &crate::get_builtin_option(OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW),
    );
    for (idx, (perm_name, label_key, initial)) in perms.iter().enumerate() {
        let chk = gtk::CheckButton::with_label(&tr(label_key));
        chk.set_active(*initial);
        chk.set_sensitive(allow_perm_change);
        let perm = (*perm_name).to_owned();
        chk.connect_toggled(move |b| {
            ui_cm_interface::switch_permission(id, perm.clone(), b.is_active());
        });
        perm_grid.attach(&chk, (idx % 2) as i32, (idx / 2) as i32, 1, 1);
    }
    perm_frame.add(&perm_grid);
    vbox.pack_start(&perm_frame, false, false, 0);

    // Embedded Chat
    let chat_frame = gtk::Frame::new(Some(&tr("Chat")));
    let chat_vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    chat_vbox.set_margin_top(6);
    chat_vbox.set_margin_bottom(6);
    chat_vbox.set_margin_start(8);
    chat_vbox.set_margin_end(8);

    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    let chat_view = gtk::TextView::new();
    chat_view.set_editable(false);
    chat_view.set_cursor_visible(false);
    chat_view.set_wrap_mode(gtk::WrapMode::WordChar);
    let chat_buffer = chat_view
        .buffer()
        .unwrap_or_else(|| gtk::TextBuffer::new(None::<&gtk::TextTagTable>));
    scroll.add(&chat_view);
    chat_vbox.pack_start(&scroll, true, true, 0);

    let input_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let msg_entry = gtk::Entry::new();
    msg_entry.set_placeholder_text(Some(&tr("Type a message")));
    let send_btn = gtk::Button::with_label(&tr("Send"));
    send_btn.style_context().add_class("rd-primary-btn");
    input_row.pack_start(&msg_entry, true, true, 0);
    input_row.pack_start(&send_btn, false, false, 0);
    chat_vbox.pack_start(&input_row, false, false, 0);

    chat_frame.add(&chat_vbox);
    vbox.pack_start(&chat_frame, true, true, 0);

    // Button bindings
    {
        let st = status_label.clone();
        let a_row = accept_row.clone();
        let d_btn = disconnect_btn.clone();
        accept_btn.connect_clicked(move |_| {
            ui_cm_interface::authorize(id);
            a_row.hide();
            d_btn.show();
            st.style_context().remove_class("rd-status-connecting");
            st.style_context().add_class("rd-status-ready");
            st.set_text(&format!("● {}", tr("Connected")));
        });
    }
    dismiss_btn.connect_clicked(move |_| {
        ui_cm_interface::close(id);
    });
    disconnect_btn.connect_clicked(move |_| {
        ui_cm_interface::close(id);
    });

    let send_msg = {
        let buf = chat_buffer.clone();
        let view = chat_view.clone();
        let entry = msg_entry.clone();
        move || {
            let text = entry.text().to_string();
            if text.trim().is_empty() {
                return;
            }
            ui_cm_interface::send_chat(id, text.clone());
            append_chat_line(&buf, &view, &tr("Me"), &text);
            entry.set_text("");
        }
    };
    {
        let f = send_msg.clone();
        send_btn.connect_clicked(move |_| f());
    }
    {
        let f = send_msg;
        msg_entry.connect_activate(move |_| f());
    }

    let widgets = CmTabWidgets {
        page: vbox.clone().upcast(),
        status_label,
        accept_row,
        disconnect_btn,
        chat_buffer,
        chat_view,
    };
    (vbox, widgets)
}

pub(crate) fn start_cm() {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("{} - {}", crate::get_app_name(), tr("Incoming connection")));
    window.set_default_size(460, 520);
    window.set_keep_above(true);

    let notebook = gtk::Notebook::new();
    notebook.set_scrollable(true);
    window.add(&notebook);

    let handler = GtkCmHandler::default();
    #[allow(deprecated)]
    let (tx, rx) = glib::MainContext::channel::<CmEvent>(glib::Priority::DEFAULT);
    *handler.tx.lock().unwrap() = Some(tx);

    let tabs: Rc<RefCell<HashMap<i32, CmTabWidgets>>> = Rc::new(RefCell::new(HashMap::new()));

    {
        let win = window.clone();
        let nb = notebook.clone();
        let tabs_ref = tabs.clone();
        rx.attach(None, move |ev| {
            match ev {
                CmEvent::AddConnection(info) => {
                    let id = info.id;
                    if let Some(prev) = tabs_ref.borrow_mut().remove(&id) {
                        if let Some(num) = nb.page_num(&prev.page) {
                            nb.remove_page(Some(num));
                        }
                    }
                    let tab_title = if info.name.is_empty() {
                        format_id(&info.peer_id)
                    } else {
                        info.name.clone()
                    };
                    let (vbox, widgets) = build_cm_tab(&info);
                    let page_idx = nb.append_page(&vbox, Some(&gtk::Label::new(Some(&tab_title))));
                    vbox.show_all();
                    tabs_ref.borrow_mut().insert(id, widgets);
                    nb.set_current_page(Some(page_idx));
                    win.show();
                    win.present();
                }
                CmEvent::RemoveConnection { id, close } => {
                    if close {
                        if let Some(tab) = tabs_ref.borrow_mut().remove(&id) {
                            if let Some(num) = nb.page_num(&tab.page) {
                                nb.remove_page(Some(num));
                            }
                        }
                        if tabs_ref.borrow().is_empty() {
                            win.close();
                            gtk::main_quit();
                        }
                    } else if let Some(tab) = tabs_ref.borrow().get(&id) {
                        tab.accept_row.hide();
                        tab.disconnect_btn.set_label(&tr("Close"));
                        tab.disconnect_btn.show();
                        tab.status_label.style_context().remove_class("rd-status-ready");
                        tab.status_label.style_context().add_class("rd-status-error");
                        tab.status_label
                            .set_text(&format!("● {}", tr("Disconnected")));
                    }
                }
                CmEvent::NewMessage { id, text } => {
                    if let Some(tab) = tabs_ref.borrow().get(&id) {
                        append_chat_line(&tab.chat_buffer, &tab.chat_view, &tr("Remote"), &text);
                        win.present();
                    }
                }
                CmEvent::ChangeTheme => {
                    apply_theme_from_config();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    {
        let tabs_ref = tabs.clone();
        window.connect_delete_event(move |_, _| {
            let ids: Vec<i32> = tabs_ref.borrow().keys().copied().collect();
            for id in ids {
                ui_cm_interface::close(id);
            }
            gtk::main_quit();
            Propagation::Proceed
        });
    }

    std::thread::spawn(move || {
        ui_cm_interface::start_ipc(ConnectionManager {
            ui_handler: handler,
        });
    });

    gtk::main();
}
