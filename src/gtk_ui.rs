use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Once,
    },
    time::Duration,
};

use base::{config::keys, fs as base_fs, message_proto::*};
use gtk::{
    cairo,
    gdk::{self, EventMask, ModifierType, ScrollDirection},
    glib::{self, translate::IntoGlib, Propagation},
    prelude::*,
};
use hbb_common::{
    config::{Config, PeerConfig},
    log,
    rendezvous_proto::ConnType,
    SessionID,
};

use crate::{
    client::{FileManager, QualityStatus},
    common::input::{
        MOUSE_BUTTON_BACK, MOUSE_BUTTON_FORWARD, MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT,
        MOUSE_BUTTON_WHEEL, MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL,
    },
    ui_interface,
    ui_session_interface::{InvokeUiSession, Session},
};

const FLOATING_CSS: &str = r#"
.rd-floating-bar {
    background-color: rgba(28, 31, 38, 0.92);
    color: #f0f2f5;
    border-bottom-left-radius: 10px;
    border-bottom-right-radius: 10px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-top: none;
    padding: 4px 10px;
}
.rd-floating-bar label {
    color: #f0f2f5;
}
.rd-toggle-tab {
    background-color: rgba(28, 31, 38, 0.88);
    color: #f0f2f5;
    border-bottom-left-radius: 8px;
    border-bottom-right-radius: 8px;
    border: 1px solid rgba(255, 255, 255, 0.16);
    border-top: none;
    min-height: 16px;
    min-width: 44px;
    padding: 0px 10px;
    font-size: 10px;
}
.rd-status-banner {
    background-color: rgba(20, 23, 30, 0.88);
    color: #ffffff;
    border-radius: 10px;
    border: 1px solid rgba(255, 255, 255, 0.18);
    padding: 14px 24px;
    font-size: 14px;
}
"#;

fn install_css_once() {
    static CSS_ONCE: Once = Once::new();
    CSS_ONCE.call_once(|| {
        let provider = gtk::CssProvider::new();
        if let Err(err) = provider.load_from_data(FLOATING_CSS.as_bytes()) {
            log::warn!("Failed to load GTK CSS: {err}");
            return;
        }
        if let Some(screen) = gdk::Screen::default() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

struct FrameBuffer {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
struct Viewport {
    offset_x: f64,
    offset_y: f64,
    scale: f64,
    remote_x: i32,
    remote_y: i32,
    remote_w: i32,
    remote_h: i32,
}

impl Viewport {
    fn map_point(&self, wx: f64, wy: f64) -> Option<(i32, i32)> {
        if self.scale <= 0.0 || self.remote_w <= 0 || self.remote_h <= 0 {
            return None;
        }
        let rx = ((wx - self.offset_x) / self.scale)
            .round()
            .clamp(0.0, (self.remote_w - 1).max(0) as f64) as i32;
        let ry = ((wy - self.offset_y) / self.scale)
            .round()
            .clamp(0.0, (self.remote_h - 1).max(0) as f64) as i32;
        Some((self.remote_x + rx, self.remote_y + ry))
    }
}

enum UiEvent {
    FrameReady,
    FirstFrameReady,
    SetDisplay {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    SetDisplays(Vec<DisplayInfo>),
    SetCurrentDisplay(i32),
    SetPeerInfo {
        hostname: String,
        username: String,
        platform: String,
    },
    Connected,
    MsgBox {
        msgtype: String,
        title: String,
        text: String,
        retry: bool,
    },
    CancelMsgBox,
    CursorPos(i32, i32),
    ChatMessage(String),
    FolderFiles {
        id: i32,
        entries: Vec<FileEntry>,
        path: String,
        is_local: bool,
        only_count: bool,
    },
    JobProgress {
        id: i32,
        file_num: i32,
        speed: f64,
        finished_size: f64,
    },
    JobDone {
        id: i32,
        file_num: i32,
    },
    JobError {
        id: i32,
        err: String,
        file_num: i32,
    },
    OverrideConfirm {
        id: i32,
        file_num: i32,
        to: String,
        is_upload: bool,
        is_identical: bool,
    },
    DeleteConfirm {
        id: i32,
        file_num: i32,
        name: String,
    },
}

struct RemoteShared {
    frame: Mutex<Option<FrameBuffer>>,
    redraw_pending: AtomicBool,
    tx: Mutex<Option<glib::Sender<UiEvent>>>,
}

impl Default for RemoteShared {
    fn default() -> Self {
        Self {
            frame: Mutex::new(None),
            redraw_pending: AtomicBool::new(false),
            tx: Mutex::new(None),
        }
    }
}

#[derive(Clone, Default)]
pub struct GtkSessionHandler {
    shared: Arc<RemoteShared>,
}

impl GtkSessionHandler {
    fn emit(&self, ev: UiEvent) {
        if let Some(tx) = self.shared.tx.lock().unwrap().as_ref() {
            let _ = tx.send(ev);
        }
    }
}

impl InvokeUiSession for GtkSessionHandler {
    fn set_cursor_data(&self, _cd: CursorData) {}
    fn set_cursor_id(&self, _id: String) {}

    fn set_cursor_position(&self, cp: CursorPosition) {
        self.emit(UiEvent::CursorPos(cp.x, cp.y));
    }

    fn set_display(&self, x: i32, y: i32, w: i32, h: i32, _cursor_embedded: bool, _scale: f64) {
        self.emit(UiEvent::SetDisplay { x, y, w, h });
    }

    fn switch_display(&self, display: &SwitchDisplay) {
        self.emit(UiEvent::SetDisplay {
            x: display.x,
            y: display.y,
            w: display.width,
            h: display.height,
        });
        self.emit(UiEvent::SetCurrentDisplay(display.display));
    }

    fn set_peer_info(&self, pi: &PeerInfo) {
        self.emit(UiEvent::SetPeerInfo {
            hostname: pi.hostname.clone(),
            username: pi.username.clone(),
            platform: pi.platform.clone(),
        });
        self.emit(UiEvent::SetDisplays(pi.displays.clone()));
        self.emit(UiEvent::SetCurrentDisplay(pi.current_display));
    }

    fn set_displays(&self, displays: &Vec<DisplayInfo>) {
        self.emit(UiEvent::SetDisplays(displays.clone()));
    }

    fn set_platform_additions(&self, _data: &str) {}

    fn on_connected(&self, _conn_type: ConnType) {
        self.emit(UiEvent::Connected);
    }

    fn update_privacy_mode(&self) {}
    fn set_permission(&self, _name: &str, _value: bool) {}

    // Called by io_loop when the first video frame arrives (or when file-transfer handshake
    // completes) to dismiss the "Connected, waiting for image..." loading indicator.
    fn close_success(&self) {
        self.emit(UiEvent::FirstFrameReady);
    }

    fn update_quality_status(&self, _qs: QualityStatus) {}
    fn set_connection_type(&self, _is_secured: bool, _direct: bool, _stream_type: &str) {}
    fn set_fingerprint(&self, _fingerprint: String) {}

    fn job_error(&self, id: i32, err: String, file_num: i32) {
        self.emit(UiEvent::JobError { id, err, file_num });
    }

    fn job_done(&self, id: i32, file_num: i32) {
        self.emit(UiEvent::JobDone { id, file_num });
    }

    fn clear_all_jobs(&self) {}

    fn new_message(&self, msg: String) {
        self.emit(UiEvent::ChatMessage(msg));
    }

    fn update_transfer_list(&self) {}
    fn load_last_job(&self, _cnt: i32, _job_json: &str, _auto_start: bool) {}

    fn update_folder_files(
        &self,
        id: i32,
        entries: &Vec<FileEntry>,
        path: String,
        is_local: bool,
        only_count: bool,
    ) {
        self.emit(UiEvent::FolderFiles {
            id,
            entries: entries.clone(),
            path,
            is_local,
            only_count,
        });
    }

    fn confirm_delete_files(&self, id: i32, i: i32, name: String) {
        self.emit(UiEvent::DeleteConfirm {
            id,
            file_num: i,
            name,
        });
    }

    fn override_file_confirm(
        &self,
        id: i32,
        file_num: i32,
        to: String,
        is_upload: bool,
        is_identical: bool,
    ) {
        self.emit(UiEvent::OverrideConfirm {
            id,
            file_num,
            to,
            is_upload,
            is_identical,
        });
    }

    fn update_block_input_state(&self, _on: bool) {}

    fn job_progress(&self, id: i32, file_num: i32, speed: f64, finished_size: f64) {
        self.emit(UiEvent::JobProgress {
            id,
            file_num,
            speed,
            finished_size,
        });
    }

    fn adapt_size(&self) {}

    fn on_rgba(&self, _display: usize, rgba: &mut scrap::ImageRgb) {
        let w = rgba.w;
        let h = rgba.h;
        if w == 0 || h == 0 || rgba.raw.is_empty() {
            return;
        }
        let dst_stride = w * 4;
        let src_stride = rgba.raw.len() / h;
        if src_stride < dst_stride {
            return;
        }
        let bgra = if src_stride == dst_stride {
            rgba.raw[..dst_stride * h].to_vec()
        } else {
            let mut out = Vec::with_capacity(dst_stride * h);
            for y in 0..h {
                let start = y * src_stride;
                out.extend_from_slice(&rgba.raw[start..start + dst_stride]);
            }
            out
        };
        *self.shared.frame.lock().unwrap() = Some(FrameBuffer { w, h, bgra });
        if !self.shared.redraw_pending.swap(true, Ordering::AcqRel) {
            self.emit(UiEvent::FrameReady);
        }
    }

    fn msgbox(&self, msgtype: &str, title: &str, text: &str, _link: &str, retry: bool) {
        self.emit(UiEvent::MsgBox {
            msgtype: msgtype.to_owned(),
            title: title.to_owned(),
            text: text.to_owned(),
            retry,
        });
    }

    fn cancel_msgbox(&self, _tag: &str) {
        self.emit(UiEvent::CancelMsgBox);
    }

    fn switch_back(&self, _id: &str) {}
    fn portable_service_running(&self, _running: bool) {}
    fn on_voice_call_started(&self) {}
    fn on_voice_call_closed(&self, _reason: &str) {}
    fn on_voice_call_waiting(&self) {}
    fn on_voice_call_incoming(&self) {}

    fn get_rgba(&self, _display: usize) -> *const u8 {
        std::ptr::null()
    }

    fn next_rgba(&self, _display: usize) {}
    fn set_multiple_windows_session(&self, _sessions: Vec<WindowsSession>) {}

    fn set_current_display(&self, disp_idx: i32) {
        self.emit(UiEvent::SetCurrentDisplay(disp_idx));
    }

    fn update_record_status(&self, _start: bool) {}
    fn printer_request(&self, _id: i32, _path: String) {}
    fn handle_screenshot_resp(&self, _sid: String, _msg: String) {}
    fn handle_terminal_response(&self, _response: TerminalResponse) {}
}

fn modifiers_from_state(state: ModifierType) -> (bool, bool, bool, bool) {
    let alt = state.contains(ModifierType::MOD1_MASK);
    let ctrl = state.contains(ModifierType::CONTROL_MASK);
    let shift = state.contains(ModifierType::SHIFT_MASK);
    let command =
        state.contains(ModifierType::SUPER_MASK) || state.contains(ModifierType::META_MASK);
    (alt, ctrl, shift, command)
}

fn lock_modes_from_state(state: ModifierType) -> i32 {
    let mut modes = 0;
    if state.contains(ModifierType::LOCK_MASK) {
        modes |= 1; // CapsLock
    }
    if state.contains(ModifierType::MOD2_MASK) {
        modes |= 2; // NumLock
    }
    modes
}

fn gtk_button_to_mask(button: u32) -> Option<i32> {
    match button {
        1 => Some(MOUSE_BUTTON_LEFT),
        2 => Some(MOUSE_BUTTON_WHEEL),
        3 => Some(MOUSE_BUTTON_RIGHT),
        8 => Some(MOUSE_BUTTON_BACK),
        9 => Some(MOUSE_BUTTON_FORWARD),
        _ => None,
    }
}

fn is_non_blocking_status_msgtype(msgtype: &str) -> bool {
    msgtype == "success"
        || msgtype == "restarting"
        || msgtype == "custom-nocancel"
        || msgtype.contains("wait")
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn is_dir_entry_type(ft: FileType) -> bool {
    matches!(ft, FileType::Dir | FileType::DirLink | FileType::DirDrive)
}

fn join_remote_path(dir: &str, name: &str, is_windows: bool) -> String {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return name.to_owned();
    }
    let sep = if is_windows { '\\' } else { '/' };
    if trimmed.ends_with('/') || trimmed.ends_with('\\') {
        format!("{trimmed}{name}")
    } else {
        format!("{trimmed}{sep}{name}")
    }
}

fn parent_remote_path(dir: &str, is_windows: bool) -> String {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_windows {
        let stripped = trimmed.trim_end_matches(['\\', '/']);
        if stripped.len() == 2 && stripped.ends_with(':') {
            // Root drive (e.g. "C:\") -> empty path lists all drives.
            return String::new();
        }
        match stripped.rfind(['\\', '/']) {
            Some(idx) => {
                let parent = &stripped[..idx];
                if parent.len() == 2 && parent.ends_with(':') {
                    format!("{parent}\\")
                } else {
                    parent.to_owned()
                }
            }
            None => String::new(),
        }
    } else {
        let stripped = trimmed.trim_end_matches('/');
        if stripped.is_empty() {
            return "/".to_owned();
        }
        match stripped.rfind('/') {
            Some(0) => "/".to_owned(),
            Some(idx) => stripped[..idx].to_owned(),
            None => "/".to_owned(),
        }
    }
}

fn replace_active_dialog(active: &Rc<RefCell<Option<gtk::Dialog>>>, new_dlg: Option<gtk::Dialog>) {
    if let Some(prev) = active.borrow_mut().take() {
        prev.close();
    }
    *active.borrow_mut() = new_dlg;
}

fn show_password_dialog_async(
    parent: &gtk::Window,
    title: &str,
    message: &str,
    session: Session<GtkSessionHandler>,
    last_password: Rc<RefCell<Option<String>>>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() {
            "Password Required"
        } else {
            title
        }),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("OK", gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_response(gtk::ResponseType::Ok);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);

    if !message.is_empty() {
        let lbl = gtk::Label::new(Some(message));
        lbl.set_halign(gtk::Align::Start);
        content.pack_start(&lbl, false, false, 0);
    }

    let entry = gtk::Entry::new();
    entry.set_visibility(false);
    entry.set_activates_default(true);
    entry.set_placeholder_text(Some("Password"));
    content.pack_start(&entry, false, false, 0);

    let remember = gtk::CheckButton::with_label("Remember password");
    remember.set_active(true);
    content.pack_start(&remember, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let parent_win = parent.clone();
    let active_ref = active_dialog.clone();
    let entry_ref = entry.clone();
    dialog.connect_response(move |dlg, resp| {
        if resp == gtk::ResponseType::Ok {
            let pwd = entry_ref.text().to_string();
            let rem = remember.is_active();
            *last_password.borrow_mut() = Some(pwd.clone());
            session.login(String::new(), String::new(), pwd, rem);
        } else {
            session.close();
            parent_win.close();
        }
        active_ref.borrow_mut().take();
        dlg.close();
    });

    dialog.show_all();
    entry.grab_focus();
}

fn show_2fa_dialog_async(
    parent: &gtk::Window,
    title: &str,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() {
            "2FA Verification"
        } else {
            title
        }),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("OK", gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_response(gtk::ResponseType::Ok);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let entry = gtk::Entry::new();
    entry.set_activates_default(true);
    entry.set_placeholder_text(Some("6-digit 2FA code"));
    content.pack_start(&entry, false, false, 0);

    let trust = gtk::CheckButton::with_label("Trust this device");
    trust.set_active(session.get_enable_trusted_devices());
    content.pack_start(&trust, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let parent_win = parent.clone();
    let active_ref = active_dialog.clone();
    let entry_ref = entry.clone();
    dialog.connect_response(move |dlg, resp| {
        if resp == gtk::ResponseType::Ok {
            session.send2fa(entry_ref.text().to_string(), trust.is_active());
        } else {
            session.close();
            parent_win.close();
        }
        active_ref.borrow_mut().take();
        dlg.close();
    });

    dialog.show_all();
    entry.grab_focus();
}

fn show_insecure_connection_dialog_async(
    parent: &gtk::Window,
    title: &str,
    text: &str,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() {
            "Insecure Connection"
        } else {
            title
        }),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Continue", gtk::ResponseType::Ok),
        ],
    );
    let content = dialog.content_area();
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let msg = if text.is_empty() || text == "conn-e2ee-unavailable-tip" {
        "End-to-end encryption is unavailable for this connection. Continue anyway?"
    } else {
        text
    };
    let lbl = gtk::Label::new(Some(msg));
    lbl.set_line_wrap(true);
    content.pack_start(&lbl, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let active_ref = active_dialog.clone();
    dialog.connect_response(move |dlg, resp| {
        session.continue_insecure_connection(resp == gtk::ResponseType::Ok);
        active_ref.borrow_mut().take();
        dlg.close();
    });

    dialog.show_all();
}

fn show_error_dialog_async(
    parent: &gtk::Window,
    title: &str,
    text: &str,
    retry: bool,
    peer_id: String,
    status_label: gtk::Label,
    banner_label: gtk::Label,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let buttons: &[(&str, gtk::ResponseType)] = if retry {
        &[
            ("Close", gtk::ResponseType::Close),
            ("Retry", gtk::ResponseType::Ok),
        ]
    } else {
        &[("Close", gtk::ResponseType::Close)]
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() { "Notice" } else { title }),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        buttons,
    );
    let content = dialog.content_area();
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

    let lbl = gtk::Label::new(Some(if text.is_empty() { title } else { text }));
    lbl.set_line_wrap(true);
    lbl.set_selectable(true);
    content.pack_start(&lbl, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let active_ref = active_dialog.clone();
    dialog.connect_response(move |dlg, resp| {
        active_ref.borrow_mut().take();
        dlg.close();
        if retry && resp == gtk::ResponseType::Ok {
            let msg = format!("Reconnecting to {peer_id}...");
            status_label.set_text(&msg);
            banner_label.set_text(&msg);
            banner_label.show();
            session.reconnect(false);
        }
    });

    dialog.show_all();
}

struct ChatPanel {
    window: gtk::Window,
    buffer: gtk::TextBuffer,
    text_view: gtk::TextView,
    unread: Rc<Cell<usize>>,
    chat_btn: gtk::Button,
}

impl ChatPanel {
    fn new(
        parent: &gtk::Window,
        peer_id: &str,
        session: Session<GtkSessionHandler>,
        chat_btn: gtk::Button,
    ) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(&format!("Chat - {peer_id}"));
        window.set_default_size(380, 440);
        window.set_transient_for(Some(parent));

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
        vbox.set_margin_top(8);
        vbox.set_margin_bottom(8);
        vbox.set_margin_start(8);
        vbox.set_margin_end(8);

        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        let text_view = gtk::TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_wrap_mode(gtk::WrapMode::WordChar);
        let buffer = text_view
            .buffer()
            .unwrap_or_else(|| gtk::TextBuffer::new(None::<&gtk::TextTagTable>));
        scroll.add(&text_view);
        vbox.pack_start(&scroll, true, true, 0);

        let input_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("Type a message..."));
        let send_btn = gtk::Button::with_label("Send");
        input_row.pack_start(&entry, true, true, 0);
        input_row.pack_start(&send_btn, false, false, 0);
        vbox.pack_start(&input_row, false, false, 0);

        window.add(&vbox);
        vbox.show_all();

        let unread = Rc::new(Cell::new(0usize));
        let panel = Rc::new(Self {
            window: window.clone(),
            buffer,
            text_view,
            unread: unread.clone(),
            chat_btn: chat_btn.clone(),
        });

        window.connect_delete_event(|win, _| {
            win.hide();
            Propagation::Stop
        });

        let send_action = {
            let p = panel.clone();
            let s = session.clone();
            let e = entry.clone();
            move || {
                let msg = e.text().to_string();
                if msg.trim().is_empty() {
                    return;
                }
                s.send_chat(msg.clone());
                p.append_line("You", &msg, false);
                e.set_text("");
            }
        };

        {
            let f = send_action.clone();
            send_btn.connect_clicked(move |_| f());
        }
        {
            let f = send_action;
            entry.connect_activate(move |_| f());
        }

        panel
    }

    fn toggle_or_show(&self) {
        if self.window.is_visible() {
            self.window.present();
        } else {
            self.unread.set(0);
            self.chat_btn.set_label("Chat");
            self.window.show_all();
            self.window.present();
        }
    }

    fn append_line(&self, sender: &str, text: &str, is_incoming: bool) {
        let mut end = self.buffer.end_iter();
        if self.buffer.char_count() > 0 {
            self.buffer.insert(&mut end, "\n");
        }
        self.buffer.insert(&mut end, &format!("{sender}: {text}"));
        let mark = self.buffer.create_mark(None, &self.buffer.end_iter(), false);
        if let Some(mark) = mark {
            self.text_view.scroll_to_mark(&mark, 0.0, false, 0.0, 1.0);
        }
        if is_incoming && !self.window.is_visible() {
            let n = self.unread.get() + 1;
            self.unread.set(n);
            self.chat_btn.set_label(&format!("Chat ({n})"));
        }
    }

    fn destroy(&self) {
        self.window.close();
    }
}

fn populate_file_store(store: &gtk::ListStore, entries: &[FileEntry]) {
    store.clear();
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| {
        let a_dir = is_dir_entry_type(a.entry_type.enum_value_or_default());
        let b_dir = is_dir_entry_type(b.entry_type.enum_value_or_default());
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    for e in sorted {
        let ft = e.entry_type.enum_value_or_default();
        let is_dir = is_dir_entry_type(ft);
        let kind = match ft {
            FileType::DirDrive => "[DRV]",
            FileType::Dir | FileType::DirLink => "[DIR]",
            _ => "[FILE]",
        };
        let size_str = if is_dir {
            String::new()
        } else {
            format_size(e.size)
        };
        store.insert_with_values(
            None,
            &[(0, &kind), (1, &e.name), (2, &size_str), (3, &is_dir)],
        );
    }
}

fn build_file_tree_view(store: &gtk::ListStore) -> gtk::TreeView {
    let view = gtk::TreeView::with_model(store);
    view.set_headers_visible(true);
    view.selection().set_mode(gtk::SelectionMode::Single);

    for (col_idx, title, expand) in [(0, "Type", false), (1, "Name", true), (2, "Size", false)] {
        let col = gtk::TreeViewColumn::new();
        col.set_title(title);
        col.set_resizable(true);
        col.set_expand(expand);
        let cell = gtk::CellRendererText::new();
        TreeViewColumnExt::pack_start(&col, &cell, true);
        TreeViewColumnExt::add_attribute(&col, &cell, "text", col_idx);
        view.append_column(&col);
    }
    view
}

fn selected_tree_item(view: &gtk::TreeView) -> Option<(String, bool)> {
    let (model, iter) = view.selection().selected()?;
    let name = model.value(&iter, 1).get::<String>().ok()?;
    let is_dir = model.value(&iter, 3).get::<bool>().ok()?;
    Some((name, is_dir))
}

fn open_file_transfer_window(
    peer_id: String,
    password: Option<String>,
    open_windows: Rc<Cell<usize>>,
) {
    let peer_id = peer_id.trim().replace(' ', "");
    if peer_id.is_empty() {
        return;
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("RustDesk File Transfer - {peer_id}"));
    window.set_default_size(980, 620);

    open_windows.set(open_windows.get() + 1);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_margin_top(10);
    root.set_margin_bottom(10);
    root.set_margin_start(10);
    root.set_margin_end(10);

    // Top status bar
    let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let status_label = gtk::Label::new(Some(&format!("Connecting to {peer_id}...")));
    status_label.set_halign(gtk::Align::Start);
    let hidden_check = gtk::CheckButton::with_label("Show hidden files");
    let close_btn = gtk::Button::with_label("Disconnect");
    top_bar.pack_start(&status_label, true, true, 0);
    top_bar.pack_start(&hidden_check, false, false, 0);
    top_bar.pack_start(&close_btn, false, false, 0);
    root.pack_start(&top_bar, false, false, 0);

    // Main dual-pane area
    let panes = gtk::Box::new(gtk::Orientation::Horizontal, 8);

    // Local pane (left)
    let local_frame = gtk::Frame::new(Some("Local Computer"));
    let local_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    local_box.set_margin_top(6);
    local_box.set_margin_bottom(6);
    local_box.set_margin_start(6);
    local_box.set_margin_end(6);

    let local_nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let local_home_btn = gtk::Button::with_label("Home");
    let local_up_btn = gtk::Button::with_label("Up");
    let local_path_entry = gtk::Entry::new();
    let local_refresh_btn = gtk::Button::with_label("Refresh");
    local_nav.pack_start(&local_home_btn, false, false, 0);
    local_nav.pack_start(&local_up_btn, false, false, 0);
    local_nav.pack_start(&local_path_entry, true, true, 0);
    local_nav.pack_start(&local_refresh_btn, false, false, 0);
    local_box.pack_start(&local_nav, false, false, 0);

    let local_store = gtk::ListStore::new(&[
        String::static_type(),
        String::static_type(),
        String::static_type(),
        bool::static_type(),
    ]);
    let local_view = build_file_tree_view(&local_store);
    let local_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    local_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    local_scroll.add(&local_view);
    local_box.pack_start(&local_scroll, true, true, 0);

    let local_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let local_mkdir_btn = gtk::Button::with_label("New Folder");
    let local_del_btn = gtk::Button::with_label("Delete");
    let send_btn = gtk::Button::with_label("Send ->");
    local_actions.pack_start(&local_mkdir_btn, false, false, 0);
    local_actions.pack_start(&local_del_btn, false, false, 0);
    local_actions.pack_end(&send_btn, false, false, 0);
    local_box.pack_start(&local_actions, false, false, 0);

    local_frame.add(&local_box);

    // Remote pane (right)
    let remote_frame = gtk::Frame::new(Some("Remote Computer"));
    let remote_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    remote_box.set_margin_top(6);
    remote_box.set_margin_bottom(6);
    remote_box.set_margin_start(6);
    remote_box.set_margin_end(6);

    let remote_nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let remote_home_btn = gtk::Button::with_label("Home");
    let remote_up_btn = gtk::Button::with_label("Up");
    let remote_path_entry = gtk::Entry::new();
    let remote_refresh_btn = gtk::Button::with_label("Refresh");
    remote_nav.pack_start(&remote_home_btn, false, false, 0);
    remote_nav.pack_start(&remote_up_btn, false, false, 0);
    remote_nav.pack_start(&remote_path_entry, true, true, 0);
    remote_nav.pack_start(&remote_refresh_btn, false, false, 0);
    remote_box.pack_start(&remote_nav, false, false, 0);

    let remote_store = gtk::ListStore::new(&[
        String::static_type(),
        String::static_type(),
        String::static_type(),
        bool::static_type(),
    ]);
    let remote_view = build_file_tree_view(&remote_store);
    let remote_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    remote_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    remote_scroll.add(&remote_view);
    remote_box.pack_start(&remote_scroll, true, true, 0);

    let remote_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let recv_btn = gtk::Button::with_label("<- Receive");
    let remote_mkdir_btn = gtk::Button::with_label("New Folder");
    let remote_del_btn = gtk::Button::with_label("Delete");
    remote_actions.pack_start(&recv_btn, false, false, 0);
    remote_actions.pack_end(&remote_del_btn, false, false, 0);
    remote_actions.pack_end(&remote_mkdir_btn, false, false, 0);
    remote_box.pack_start(&remote_actions, false, false, 0);

    remote_frame.add(&remote_box);

    panes.pack_start(&local_frame, true, true, 0);
    panes.pack_start(&remote_frame, true, true, 0);
    root.pack_start(&panes, true, true, 0);

    // Bottom transfer progress bar
    let transfer_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let transfer_label = gtk::Label::new(Some("Ready"));
    transfer_label.set_halign(gtk::Align::Start);
    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_show_text(true);
    let cancel_job_btn = gtk::Button::with_label("Cancel");
    cancel_job_btn.set_sensitive(false);
    transfer_row.pack_start(&transfer_label, true, true, 0);
    transfer_row.pack_start(&progress_bar, false, false, 0);
    transfer_row.pack_start(&cancel_job_btn, false, false, 0);
    root.pack_start(&transfer_row, false, false, 0);

    window.add(&root);

    // Session setup (ConnType::FILE_TRANSFER)
    let handler = GtkSessionHandler::default();
    #[allow(deprecated)]
    let (tx, rx) = glib::MainContext::channel::<UiEvent>(glib::Priority::DEFAULT);
    *handler.shared.tx.lock().unwrap() = Some(tx);

    let session = Session::<GtkSessionHandler> {
        password: password.clone().unwrap_or_default(),
        ui_handler: handler.clone(),
        ..Default::default()
    };
    session.lc.write().unwrap().initialize(
        peer_id.clone(),
        ConnType::FILE_TRANSFER,
        None,
        false,
        None,
        password.clone(),
        None,
        "",
    );

    let local_dir = Rc::new(RefCell::new(base_fs::get_home_as_string()));
    let remote_dir = Rc::new(RefCell::new(String::new()));
    let remote_is_windows = Rc::new(Cell::new(false));
    let active_job_id = Rc::new(Cell::new(Option::<i32>::None));
    let job_totals = Rc::new(RefCell::new(HashMap::<i32, u64>::new()));
    let last_password = Rc::new(RefCell::new(password));
    let active_dialog = Rc::new(RefCell::new(Option::<gtk::Dialog>::None));

    let load_local_dir = {
        let dir_ref = local_dir.clone();
        let entry = local_path_entry.clone();
        let store = local_store.clone();
        let hidden = hidden_check.clone();
        let t_lbl = transfer_label.clone();
        Rc::new(move |new_path: String| {
            let target = if new_path.trim().is_empty() {
                base_fs::get_home_as_string()
            } else {
                new_path
            };
            match base_fs::read_dir(&base_fs::get_path(&target), hidden.is_active()) {
                Ok(fd) => {
                    *dir_ref.borrow_mut() = target.clone();
                    entry.set_text(&target);
                    populate_file_store(&store, &fd.entries);
                }
                Err(err) => {
                    t_lbl.set_text(&format!("Local error: {err}"));
                }
            }
        })
    };

    let load_remote_dir = {
        let s = session.clone();
        let hidden = hidden_check.clone();
        Rc::new(move |path: String| {
            s.read_remote_dir(path, hidden.is_active());
        })
    };

    // Initial local directory load
    load_local_dir(base_fs::get_home_as_string());

    // Local navigation bindings
    {
        let f = load_local_dir.clone();
        local_home_btn.connect_clicked(move |_| f(base_fs::get_home_as_string()));
    }
    {
        let f = load_local_dir.clone();
        let dir_ref = local_dir.clone();
        local_up_btn.connect_clicked(move |_| {
            let cur = dir_ref.borrow().clone();
            let parent = Path::new(&cur)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_owned());
            f(parent);
        });
    }
    {
        let f = load_local_dir.clone();
        local_path_entry.connect_activate(move |e| f(e.text().to_string()));
    }
    {
        let f = load_local_dir.clone();
        let dir_ref = local_dir.clone();
        local_refresh_btn.connect_clicked(move |_| f(dir_ref.borrow().clone()));
    }
    {
        let f = load_local_dir.clone();
        let dir_ref = local_dir.clone();
        local_view.connect_row_activated(move |view, _, _| {
            if let Some((name, is_dir)) = selected_tree_item(view) {
                if is_dir {
                    let next = PathBuf::from(dir_ref.borrow().as_str()).join(name);
                    f(next.to_string_lossy().into_owned());
                }
            }
        });
    }

    // Remote navigation bindings
    {
        let f = load_remote_dir.clone();
        remote_home_btn.connect_clicked(move |_| f(String::new()));
    }
    {
        let f = load_remote_dir.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        remote_up_btn.connect_clicked(move |_| {
            let parent = parent_remote_path(&rdir.borrow(), is_win.get());
            f(parent);
        });
    }
    {
        let f = load_remote_dir.clone();
        remote_path_entry.connect_activate(move |e| f(e.text().to_string()));
    }
    {
        let f = load_remote_dir.clone();
        let rdir = remote_dir.clone();
        remote_refresh_btn.connect_clicked(move |_| f(rdir.borrow().clone()));
    }
    {
        let f = load_remote_dir.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        remote_view.connect_row_activated(move |view, _, _| {
            if let Some((name, is_dir)) = selected_tree_item(view) {
                if is_dir {
                    let next = join_remote_path(&rdir.borrow(), &name, is_win.get());
                    f(next);
                }
            }
        });
    }

    // Show hidden toggle refreshes both panes
    {
        let lf = load_local_dir.clone();
        let rf = load_remote_dir.clone();
        let ldir = local_dir.clone();
        let rdir = remote_dir.clone();
        hidden_check.connect_toggled(move |_| {
            lf(ldir.borrow().clone());
            rf(rdir.borrow().clone());
        });
    }

    // Send (Local -> Remote)
    {
        let lview = local_view.clone();
        let ldir = local_dir.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        let hidden = hidden_check.clone();
        let s = session.clone();
        let active_job = active_job_id.clone();
        let t_lbl = transfer_label.clone();
        let p_bar = progress_bar.clone();
        let cancel_btn = cancel_job_btn.clone();
        send_btn.connect_clicked(move |_| {
            let Some((name, _is_dir)) = selected_tree_item(&lview) else {
                t_lbl.set_text("Select a local file or folder first.");
                return;
            };
            let remote_base = rdir.borrow().clone();
            if remote_base.trim().is_empty() {
                t_lbl.set_text("Open a remote directory before sending.");
                return;
            }
            let src = PathBuf::from(ldir.borrow().as_str())
                .join(&name)
                .to_string_lossy()
                .into_owned();
            let dst = join_remote_path(&remote_base, &name, is_win.get());
            let job_id = s.get_next_job_id();
            s.update_next_job_id(job_id + 1);
            active_job.set(Some(job_id));
            cancel_btn.set_sensitive(true);
            p_bar.set_fraction(0.0);
            p_bar.set_text(Some("0%"));
            t_lbl.set_text(&format!("Sending {name}..."));
            s.send_files(job_id, 0, src, dst, 0, hidden.is_active(), false);
        });
    }

    // Receive (Remote -> Local)
    {
        let rview = remote_view.clone();
        let ldir = local_dir.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        let hidden = hidden_check.clone();
        let s = session.clone();
        let active_job = active_job_id.clone();
        let t_lbl = transfer_label.clone();
        let p_bar = progress_bar.clone();
        let cancel_btn = cancel_job_btn.clone();
        recv_btn.connect_clicked(move |_| {
            let Some((name, _is_dir)) = selected_tree_item(&rview) else {
                t_lbl.set_text("Select a remote file or folder first.");
                return;
            };
            let src = join_remote_path(&rdir.borrow(), &name, is_win.get());
            let dst = PathBuf::from(ldir.borrow().as_str())
                .join(&name)
                .to_string_lossy()
                .into_owned();
            let job_id = s.get_next_job_id();
            s.update_next_job_id(job_id + 1);
            active_job.set(Some(job_id));
            cancel_btn.set_sensitive(true);
            p_bar.set_fraction(0.0);
            p_bar.set_text(Some("0%"));
            t_lbl.set_text(&format!("Receiving {name}..."));
            s.send_files(job_id, 0, src, dst, 0, hidden.is_active(), true);
        });
    }

    // Cancel active job
    {
        let s = session.clone();
        let active_job = active_job_id.clone();
        let t_lbl = transfer_label.clone();
        cancel_job_btn.connect_clicked(move |btn| {
            if let Some(job_id) = active_job.take() {
                s.cancel_job(job_id);
                t_lbl.set_text("Transfer cancelled.");
                btn.set_sensitive(false);
            }
        });
    }

    // New folder helpers (local & remote)
    {
        let win = window.clone();
        let ldir = local_dir.clone();
        let lf = load_local_dir.clone();
        let t_lbl = transfer_label.clone();
        local_mkdir_btn.connect_clicked(move |_| {
            let dlg = gtk::Dialog::with_buttons(
                Some("New Local Folder"),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    ("Create", gtk::ResponseType::Ok),
                ],
            );
            dlg.set_default_response(gtk::ResponseType::Ok);
            let entry = gtk::Entry::new();
            entry.set_activates_default(true);
            entry.set_placeholder_text(Some("Folder name"));
            let c = dlg.content_area();
            c.set_margin_top(10);
            c.set_margin_bottom(10);
            c.set_margin_start(10);
            c.set_margin_end(10);
            c.pack_start(&entry, false, false, 0);
            let ldir2 = ldir.clone();
            let lf2 = lf.clone();
            let t_lbl2 = t_lbl.clone();
            let entry_ref = entry.clone();
            dlg.connect_response(move |d, resp| {
                if resp == gtk::ResponseType::Ok {
                    let name = entry_ref.text().trim().to_owned();
                    if !name.is_empty() {
                        let full = PathBuf::from(ldir2.borrow().as_str()).join(name);
                        match std::fs::create_dir_all(&full) {
                            Ok(()) => lf2(ldir2.borrow().clone()),
                            Err(err) => t_lbl2.set_text(&format!("Create folder failed: {err}")),
                        }
                    }
                }
                d.close();
            });
            dlg.show_all();
            entry.grab_focus();
        });
    }
    {
        let win = window.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        let s = session.clone();
        remote_mkdir_btn.connect_clicked(move |_| {
            let dlg = gtk::Dialog::with_buttons(
                Some("New Remote Folder"),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    ("Create", gtk::ResponseType::Ok),
                ],
            );
            dlg.set_default_response(gtk::ResponseType::Ok);
            let entry = gtk::Entry::new();
            entry.set_activates_default(true);
            entry.set_placeholder_text(Some("Folder name"));
            let c = dlg.content_area();
            c.set_margin_top(10);
            c.set_margin_bottom(10);
            c.set_margin_start(10);
            c.set_margin_end(10);
            c.pack_start(&entry, false, false, 0);
            let rdir2 = rdir.clone();
            let is_win2 = is_win.clone();
            let s2 = s.clone();
            let entry_ref = entry.clone();
            dlg.connect_response(move |d, resp| {
                if resp == gtk::ResponseType::Ok {
                    let name = entry_ref.text().trim().to_owned();
                    if !name.is_empty() {
                        let full = join_remote_path(&rdir2.borrow(), &name, is_win2.get());
                        let job_id = s2.get_next_job_id();
                        s2.update_next_job_id(job_id + 1);
                        s2.create_dir(job_id, full, true);
                    }
                }
                d.close();
            });
            dlg.show_all();
            entry.grab_focus();
        });
    }

    // Delete helpers (local & remote)
    {
        let win = window.clone();
        let lview = local_view.clone();
        let ldir = local_dir.clone();
        let lf = load_local_dir.clone();
        let t_lbl = transfer_label.clone();
        local_del_btn.connect_clicked(move |_| {
            let Some((name, is_dir)) = selected_tree_item(&lview) else {
                return;
            };
            let full = PathBuf::from(ldir.borrow().as_str()).join(&name);
            let dlg = gtk::Dialog::with_buttons(
                Some("Confirm Local Delete"),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    ("Delete", gtk::ResponseType::Ok),
                ],
            );
            let c = dlg.content_area();
            c.set_margin_top(10);
            c.set_margin_bottom(10);
            c.set_margin_start(12);
            c.set_margin_end(12);
            let lbl = gtk::Label::new(Some(&format!("Delete local item '{name}'?")));
            c.pack_start(&lbl, false, false, 0);
            let ldir2 = ldir.clone();
            let lf2 = lf.clone();
            let t_lbl2 = t_lbl.clone();
            dlg.connect_response(move |d, resp| {
                if resp == gtk::ResponseType::Ok {
                    let res = if is_dir {
                        std::fs::remove_dir_all(&full)
                    } else {
                        std::fs::remove_file(&full)
                    };
                    match res {
                        Ok(()) => lf2(ldir2.borrow().clone()),
                        Err(err) => t_lbl2.set_text(&format!("Delete failed: {err}")),
                    }
                }
                d.close();
            });
            dlg.show_all();
        });
    }
    {
        let rview = remote_view.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        let hidden = hidden_check.clone();
        let s = session.clone();
        remote_del_btn.connect_clicked(move |_| {
            let Some((name, is_dir)) = selected_tree_item(&rview) else {
                return;
            };
            let full = join_remote_path(&rdir.borrow(), &name, is_win.get());
            let job_id = s.get_next_job_id();
            s.update_next_job_id(job_id + 1);
            if is_dir {
                s.remove_dir_all(job_id, full, true, hidden.is_active());
            } else {
                s.remove_file(job_id, full, 0, true);
            }
        });
    }

    // Disconnect button
    {
        let win = window.clone();
        let s = session.clone();
        close_btn.connect_clicked(move |_| {
            s.close();
            win.close();
        });
    }

    // Session event handling
    {
        let win = window.clone();
        let status = status_label.clone();
        let t_lbl = transfer_label.clone();
        let p_bar = progress_bar.clone();
        let cancel_btn = cancel_job_btn.clone();
        let r_entry = remote_path_entry.clone();
        let r_store = remote_store.clone();
        let rdir = remote_dir.clone();
        let ldir = local_dir.clone();
        let is_win = remote_is_windows.clone();
        let lf = load_local_dir.clone();
        let rf = load_remote_dir.clone();
        let active_job = active_job_id.clone();
        let totals = job_totals.clone();
        let last_pw = last_password.clone();
        let act_dlg = active_dialog.clone();
        let s = session.clone();
        let pid_label = peer_id.clone();

        rx.attach(None, move |ev| {
            match ev {
                UiEvent::Connected | UiEvent::FirstFrameReady => {
                    replace_active_dialog(&act_dlg, None);
                    status.set_text(&format!("Connected - {pid_label}"));
                    rf(rdir.borrow().clone());
                }
                UiEvent::SetPeerInfo {
                    hostname,
                    username,
                    platform,
                } => {
                    is_win.set(platform.eq_ignore_ascii_case("windows"));
                    let title = if !hostname.is_empty() && !username.is_empty() {
                        format!("RustDesk File Transfer - {username}@{hostname} ({pid_label})")
                    } else if !hostname.is_empty() {
                        format!("RustDesk File Transfer - {hostname} ({pid_label})")
                    } else {
                        format!("RustDesk File Transfer - {pid_label}")
                    };
                    win.set_title(&title);
                }
                UiEvent::FolderFiles {
                    id,
                    entries,
                    path,
                    is_local,
                    only_count,
                } => {
                    if id > 0 {
                        let total: u64 = entries.iter().map(|e| e.size).sum();
                        totals.borrow_mut().insert(id, total);
                    } else if !is_local && !only_count {
                        *rdir.borrow_mut() = path.clone();
                        r_entry.set_text(&path);
                        populate_file_store(&r_store, &entries);
                    }
                }
                UiEvent::JobProgress {
                    id,
                    speed,
                    finished_size,
                    ..
                } => {
                    let total = totals.borrow().get(&id).copied().unwrap_or(0);
                    if total > 0 {
                        let frac = (finished_size / total as f64).clamp(0.0, 1.0);
                        p_bar.set_fraction(frac);
                        p_bar.set_text(Some(&format!("{:.0}%", frac * 100.0)));
                    }
                    t_lbl.set_text(&format!(
                        "Transferring... {} ({}/s)",
                        format_size(finished_size.max(0.0) as u64),
                        format_size(speed.max(0.0) as u64)
                    ));
                }
                UiEvent::JobDone { id, .. } => {
                    totals.borrow_mut().remove(&id);
                    if active_job.get() == Some(id) {
                        active_job.set(None);
                        cancel_btn.set_sensitive(false);
                    }
                    p_bar.set_fraction(1.0);
                    p_bar.set_text(Some("100%"));
                    t_lbl.set_text("Transfer completed.");
                    lf(ldir.borrow().clone());
                    rf(rdir.borrow().clone());
                }
                UiEvent::JobError { id, err, .. } => {
                    totals.borrow_mut().remove(&id);
                    if active_job.get() == Some(id) {
                        active_job.set(None);
                        cancel_btn.set_sensitive(false);
                    }
                    t_lbl.set_text(&format!("Error: {err}"));
                }
                UiEvent::OverrideConfirm {
                    id,
                    file_num,
                    to,
                    is_upload,
                    ..
                } => {
                    let dlg = gtk::Dialog::with_buttons(
                        Some("File Exists"),
                        Some(&win),
                        gtk::DialogFlags::DESTROY_WITH_PARENT,
                        &[
                            ("Skip", gtk::ResponseType::Cancel),
                            ("Overwrite", gtk::ResponseType::Ok),
                        ],
                    );
                    let c = dlg.content_area();
                    c.set_spacing(8);
                    c.set_margin_top(12);
                    c.set_margin_bottom(12);
                    c.set_margin_start(12);
                    c.set_margin_end(12);
                    let lbl = gtk::Label::new(Some(&format!("Overwrite existing file?\n{to}")));
                    lbl.set_line_wrap(true);
                    let remember = gtk::CheckButton::with_label("Apply to all remaining files");
                    c.pack_start(&lbl, false, false, 0);
                    c.pack_start(&remember, false, false, 0);
                    let s2 = s.clone();
                    dlg.connect_response(move |d, resp| {
                        let need_override = resp == gtk::ResponseType::Ok;
                        s2.set_confirm_override_file(
                            id,
                            file_num,
                            need_override,
                            remember.is_active(),
                            is_upload,
                        );
                        d.close();
                    });
                    dlg.show_all();
                }
                UiEvent::DeleteConfirm { id, file_num, name } => {
                    let dlg = gtk::Dialog::with_buttons(
                        Some("Confirm Remote Delete"),
                        Some(&win),
                        gtk::DialogFlags::DESTROY_WITH_PARENT,
                        &[
                            ("Cancel", gtk::ResponseType::Cancel),
                            ("Delete", gtk::ResponseType::Ok),
                        ],
                    );
                    let c = dlg.content_area();
                    c.set_margin_top(12);
                    c.set_margin_bottom(12);
                    c.set_margin_start(12);
                    c.set_margin_end(12);
                    let lbl = gtk::Label::new(Some(&format!("Delete remote item?\n{name}")));
                    lbl.set_line_wrap(true);
                    c.pack_start(&lbl, false, false, 0);
                    let s2 = s.clone();
                    dlg.connect_response(move |d, resp| {
                        if resp == gtk::ResponseType::Ok {
                            s2.confirm_delete_files(id, file_num);
                        } else {
                            s2.cancel_job(id);
                        }
                        d.close();
                    });
                    dlg.show_all();
                }
                UiEvent::CancelMsgBox => {
                    replace_active_dialog(&act_dlg, None);
                }
                UiEvent::MsgBox {
                    msgtype,
                    title,
                    text,
                    retry,
                } => {
                    if msgtype.contains("password") {
                        show_password_dialog_async(
                            &win,
                            &title,
                            &text,
                            s.clone(),
                            last_pw.clone(),
                            act_dlg.clone(),
                        );
                    } else if msgtype.contains("2fa") {
                        show_2fa_dialog_async(&win, &title, s.clone(), act_dlg.clone());
                    } else if msgtype.contains("insecure-connection") {
                        show_insecure_connection_dialog_async(
                            &win,
                            &title,
                            &text,
                            s.clone(),
                            act_dlg.clone(),
                        );
                    } else if is_non_blocking_status_msgtype(&msgtype) {
                        status.set_text(if text.is_empty() { &title } else { &text });
                    } else {
                        status.set_text(&format!("{title}: {text}"));
                        let dummy_banner = gtk::Label::new(None);
                        show_error_dialog_async(
                            &win,
                            &title,
                            &text,
                            retry,
                            pid_label.clone(),
                            status.clone(),
                            dummy_banner,
                            s.clone(),
                            act_dlg.clone(),
                        );
                    }
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        });
    }

    // Window close cleanup
    {
        let s = session.clone();
        let count = open_windows.clone();
        let act_dlg = active_dialog.clone();
        window.connect_delete_event(move |_, _| {
            replace_active_dialog(&act_dlg, None);
            s.close();
            let remaining = count.get().saturating_sub(1);
            count.set(remaining);
            if remaining == 0 {
                gtk::main_quit();
            }
            Propagation::Proceed
        });
    }

    window.show_all();
    session.reconnect(false);
}

fn open_remote_window(peer_id: String, password: Option<String>, open_windows: Rc<Cell<usize>>) {
    let peer_id = peer_id.trim().replace(' ', "");
    if peer_id.is_empty() {
        return;
    }

    install_css_once();

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("RustDesk - {peer_id}"));
    window.set_default_size(1280, 760);

    open_windows.set(open_windows.get() + 1);

    let overlay = gtk::Overlay::new();

    let drawing_area = gtk::DrawingArea::new();
    drawing_area.set_can_focus(true);
    drawing_area.add_events(
        EventMask::POINTER_MOTION_MASK
            | EventMask::BUTTON_PRESS_MASK
            | EventMask::BUTTON_RELEASE_MASK
            | EventMask::SCROLL_MASK
            | EventMask::SMOOTH_SCROLL_MASK
            | EventMask::KEY_PRESS_MASK
            | EventMask::KEY_RELEASE_MASK
            | EventMask::FOCUS_CHANGE_MASK,
    );
    overlay.add(&drawing_area);

    // Centered collapsible floating top toolbar
    let top_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    top_holder.set_halign(gtk::Align::Center);
    top_holder.set_valign(gtk::Align::Start);

    let revealer = gtk::Revealer::new();
    revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    revealer.set_transition_duration(180);
    revealer.set_reveal_child(true);

    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    toolbar.style_context().add_class("rd-floating-bar");

    let status_label = gtk::Label::new(Some(&format!("Connecting to {peer_id}...")));
    status_label.set_margin_end(6);
    toolbar.pack_start(&status_label, false, false, 0);

    let display_combo = gtk::ComboBoxText::new();
    display_combo.set_no_show_all(true);
    toolbar.pack_start(&display_combo, false, false, 0);

    let chat_btn = gtk::Button::with_label("Chat");
    toolbar.pack_start(&chat_btn, false, false, 0);

    let files_btn = gtk::Button::with_label("Files");
    toolbar.pack_start(&files_btn, false, false, 0);

    let cad_btn = gtk::Button::with_label("Ctrl+Alt+Del");
    toolbar.pack_start(&cad_btn, false, false, 0);

    let fs_btn = gtk::Button::with_label("Fullscreen");
    toolbar.pack_start(&fs_btn, false, false, 0);

    let disconnect_btn = gtk::Button::with_label("Disconnect");
    toolbar.pack_start(&disconnect_btn, false, false, 0);

    revealer.add(&toolbar);

    let toggle_bar_btn = gtk::Button::with_label("^");
    toggle_bar_btn.set_tooltip_text(Some("Collapse / Expand toolbar"));
    toggle_bar_btn.set_halign(gtk::Align::Center);
    toggle_bar_btn.style_context().add_class("rd-toggle-tab");

    top_holder.pack_start(&revealer, false, false, 0);
    top_holder.pack_start(&toggle_bar_btn, false, false, 0);
    overlay.add_overlay(&top_holder);

    // Non-blocking centered status banner (auto-hidden when first frame arrives)
    let banner_label = gtk::Label::new(Some(&format!("Connecting to {peer_id}...")));
    banner_label.set_halign(gtk::Align::Center);
    banner_label.set_valign(gtk::Align::Center);
    banner_label.style_context().add_class("rd-status-banner");
    overlay.add_overlay(&banner_label);

    window.add(&overlay);

    let handler = GtkSessionHandler::default();
    #[allow(deprecated)]
    let (tx, rx) = glib::MainContext::channel::<UiEvent>(glib::Priority::DEFAULT);
    *handler.shared.tx.lock().unwrap() = Some(tx);

    let session_id = SessionID::new_v4();
    let session = Session::<GtkSessionHandler> {
        password: password.clone().unwrap_or_default(),
        ui_handler: handler.clone(),
        ..Default::default()
    };
    session.lc.write().unwrap().initialize(
        peer_id.clone(),
        ConnType::DEFAULT_CONN,
        None,
        false,
        None,
        password.clone(),
        None,
        "",
    );

    let viewport = Rc::new(RefCell::new(Viewport::default()));
    let remote_cursor = Rc::new(RefCell::new(Option::<(i32, i32)>::None));
    let is_fullscreen = Rc::new(Cell::new(false));
    let updating_displays = Rc::new(Cell::new(false));
    let last_password = Rc::new(RefCell::new(password));
    let active_dialog = Rc::new(RefCell::new(Option::<gtk::Dialog>::None));
    let chat_panel = ChatPanel::new(&window, &peer_id, session.clone(), chat_btn.clone());

    // Toolbar actions
    {
        let rev = revealer.clone();
        let area = drawing_area.clone();
        toggle_bar_btn.connect_clicked(move |btn| {
            let expanded = !rev.reveals_child();
            rev.set_reveal_child(expanded);
            btn.set_label(if expanded { "^" } else { "v" });
            area.grab_focus();
        });
    }
    {
        let cp = chat_panel.clone();
        chat_btn.connect_clicked(move |_| {
            cp.toggle_or_show();
        });
    }
    {
        let pid = peer_id.clone();
        let pw = last_password.clone();
        let ow = open_windows.clone();
        files_btn.connect_clicked(move |_| {
            open_file_transfer_window(pid.clone(), pw.borrow().clone(), ow.clone());
        });
    }
    {
        let s = session.clone();
        let area = drawing_area.clone();
        cad_btn.connect_clicked(move |_| {
            s.ctrl_alt_del();
            area.grab_focus();
        });
    }
    {
        let win = window.clone();
        let fs = is_fullscreen.clone();
        let area = drawing_area.clone();
        fs_btn.connect_clicked(move |btn| {
            if fs.get() {
                win.unfullscreen();
                fs.set(false);
                btn.set_label("Fullscreen");
            } else {
                win.fullscreen();
                fs.set(true);
                btn.set_label("Exit Fullscreen");
            }
            area.grab_focus();
        });
    }
    {
        let win = window.clone();
        let s = session.clone();
        disconnect_btn.connect_clicked(move |_| {
            s.close();
            win.close();
        });
    }
    {
        let s = session.clone();
        let updating = updating_displays.clone();
        let area = drawing_area.clone();
        display_combo.connect_changed(move |combo| {
            if updating.get() {
                return;
            }
            if let Some(idx) = combo.active() {
                s.switch_display(idx as i32);
                area.grab_focus();
            }
        });
    }

    // Video rendering
    {
        let shared = handler.shared.clone();
        let vp_ref = viewport.clone();
        let cursor_ref = remote_cursor.clone();
        drawing_area.connect_draw(move |area, cr| {
            let alloc = area.allocation();
            let aw = alloc.width() as f64;
            let ah = alloc.height() as f64;
            cr.set_source_rgb(0.08, 0.08, 0.08);
            let _ = cr.paint();

            let frame_opt = {
                let guard = shared.frame.lock().unwrap();
                guard.as_ref().map(|f| (f.w, f.h, f.bgra.clone()))
            };

            if let Some((w, h, bgra)) = frame_opt {
                if w > 0 && h > 0 && aw > 0.0 && ah > 0.0 {
                    let scale = (aw / w as f64).min(ah / h as f64);
                    let dw = w as f64 * scale;
                    let dh = h as f64 * scale;
                    let ox = (aw - dw) * 0.5;
                    let oy = (ah - dh) * 0.5;

                    {
                        let mut vp = vp_ref.borrow_mut();
                        vp.offset_x = ox;
                        vp.offset_y = oy;
                        vp.scale = scale;
                        if vp.remote_w <= 0 || vp.remote_h <= 0 {
                            vp.remote_w = w as i32;
                            vp.remote_h = h as i32;
                        }
                    }

                    if let Ok(surface) = cairo::ImageSurface::create_for_data(
                        bgra,
                        cairo::Format::Rgb24,
                        w as i32,
                        h as i32,
                        (w * 4) as i32,
                    ) {
                        let _ = cr.save();
                        cr.translate(ox, oy);
                        cr.scale(scale, scale);
                        let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                        cr.source().set_filter(cairo::Filter::Bilinear);
                        let _ = cr.paint();

                        if let Some((cx, cy)) = *cursor_ref.borrow() {
                            let vp = *vp_ref.borrow();
                            let lx = (cx - vp.remote_x) as f64;
                            let ly = (cy - vp.remote_y) as f64;
                            if lx >= 0.0 && ly >= 0.0 && lx <= w as f64 && ly <= h as f64 {
                                cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
                                cr.arc(lx, ly, 4.0 / scale.max(0.25), 0.0, std::f64::consts::TAU);
                                let _ = cr.fill();
                            }
                        }
                        let _ = cr.restore();
                    }
                }
            }
            Propagation::Proceed
        });
    }

    // Mouse motion
    {
        let s = session.clone();
        let vp_ref = viewport.clone();
        drawing_area.connect_motion_notify_event(move |_, ev| {
            let (wx, wy) = ev.position();
            if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                s.send_mouse(MOUSE_TYPE_MOVE, rx, ry, alt, ctrl, shift, cmd);
            }
            Propagation::Stop
        });
    }

    // Mouse press
    {
        let s = session.clone();
        let vp_ref = viewport.clone();
        drawing_area.connect_button_press_event(move |area, ev| {
            area.grab_focus();
            if let Some(btn_mask) = gtk_button_to_mask(ev.button()) {
                let (wx, wy) = ev.position();
                if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                    let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                    s.send_mouse((btn_mask << 3) | MOUSE_TYPE_DOWN, rx, ry, alt, ctrl, shift, cmd);
                }
            }
            Propagation::Stop
        });
    }

    // Mouse release
    {
        let s = session.clone();
        let vp_ref = viewport.clone();
        drawing_area.connect_button_release_event(move |_, ev| {
            if let Some(btn_mask) = gtk_button_to_mask(ev.button()) {
                let (wx, wy) = ev.position();
                if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                    let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                    s.send_mouse((btn_mask << 3) | MOUSE_TYPE_UP, rx, ry, alt, ctrl, shift, cmd);
                }
            }
            Propagation::Stop
        });
    }

    // Mouse scroll
    {
        let s = session.clone();
        drawing_area.connect_scroll_event(move |_, ev| {
            let (dx, dy) = match ev.direction() {
                ScrollDirection::Up => (0, 1),
                ScrollDirection::Down => (0, -1),
                ScrollDirection::Left => (1, 0),
                ScrollDirection::Right => (-1, 0),
                ScrollDirection::Smooth => {
                    let (sdx, sdy) = ev.delta();
                    ((-sdx.round()) as i32, (-sdy.round()) as i32)
                }
                _ => (0, 0),
            };
            if dx != 0 || dy != 0 {
                let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                s.send_mouse(MOUSE_TYPE_WHEEL, dx, dy, alt, ctrl, shift, cmd);
            }
            Propagation::Stop
        });
    }

    // Keyboard press / release
    {
        let s = session.clone();
        drawing_area.connect_key_press_event(move |_, ev| {
            let keyval = ev.keyval().into_glib() as i32;
            let hwcode = ev.hardware_keycode() as i32;
            let locks = lock_modes_from_state(ev.state());
            let kb_mode = s.get_keyboard_mode();
            s.handle_flutter_raw_key_event(session_id, &kb_mode, "", keyval, hwcode, locks, true);
            Propagation::Stop
        });
    }
    {
        let s = session.clone();
        drawing_area.connect_key_release_event(move |_, ev| {
            let keyval = ev.keyval().into_glib() as i32;
            let hwcode = ev.hardware_keycode() as i32;
            let locks = lock_modes_from_state(ev.state());
            let kb_mode = s.get_keyboard_mode();
            s.handle_flutter_raw_key_event(session_id, &kb_mode, "", keyval, hwcode, locks, false);
            Propagation::Stop
        });
    }

    // Handle events from RustDesk session thread on the GTK main thread
    {
        let area = drawing_area.clone();
        let shared = handler.shared.clone();
        let win = window.clone();
        let status = status_label.clone();
        let banner = banner_label.clone();
        let vp_ref = viewport.clone();
        let cursor_ref = remote_cursor.clone();
        let combo = display_combo.clone();
        let updating = updating_displays.clone();
        let last_pw = last_password.clone();
        let act_dlg = active_dialog.clone();
        let cp = chat_panel.clone();
        let s = session.clone();
        let pid_label = peer_id.clone();

        rx.attach(None, move |ev| {
            match ev {
                UiEvent::FrameReady => {
                    shared.redraw_pending.store(false, Ordering::Release);
                    if banner.is_visible() {
                        banner.hide();
                    }
                    area.queue_draw();
                }
                UiEvent::FirstFrameReady => {
                    replace_active_dialog(&act_dlg, None);
                    banner.hide();
                    let vp = *vp_ref.borrow();
                    if vp.remote_w > 0 && vp.remote_h > 0 {
                        status.set_text(&format!(
                            "Connected - {pid_label} ({}x{})",
                            vp.remote_w, vp.remote_h
                        ));
                    } else {
                        status.set_text(&format!("Connected - {pid_label}"));
                    }
                    area.grab_focus();
                }
                UiEvent::SetDisplay { x, y, w, h } => {
                    let mut vp = vp_ref.borrow_mut();
                    vp.remote_x = x;
                    vp.remote_y = y;
                    vp.remote_w = w;
                    vp.remote_h = h;
                    status.set_text(&format!("Connected - {pid_label} ({w}x{h})"));
                    area.queue_draw();
                }
                UiEvent::SetDisplays(displays) => {
                    updating.set(true);
                    combo.remove_all();
                    for (i, d) in displays.iter().enumerate() {
                        combo.append_text(&format!("Display {} ({}x{})", i + 1, d.width, d.height));
                    }
                    if displays.len() > 1 {
                        combo.show();
                    } else {
                        combo.hide();
                    }
                    updating.set(false);
                }
                UiEvent::SetCurrentDisplay(idx) => {
                    updating.set(true);
                    if idx >= 0 {
                        combo.set_active(Some(idx as u32));
                    }
                    updating.set(false);
                }
                UiEvent::SetPeerInfo {
                    hostname, username, ..
                } => {
                    let title = if !hostname.is_empty() && !username.is_empty() {
                        format!("RustDesk - {username}@{hostname} ({pid_label})")
                    } else if !hostname.is_empty() {
                        format!("RustDesk - {hostname} ({pid_label})")
                    } else {
                        format!("RustDesk - {pid_label}")
                    };
                    win.set_title(&title);
                }
                UiEvent::Connected => {
                    replace_active_dialog(&act_dlg, None);
                    status.set_text(&format!("Connected - {pid_label}"));
                    area.grab_focus();
                }
                UiEvent::CursorPos(x, y) => {
                    *cursor_ref.borrow_mut() = Some((x, y));
                    area.queue_draw();
                }
                UiEvent::ChatMessage(msg) => {
                    cp.append_line("Remote", &msg, true);
                }
                UiEvent::CancelMsgBox => {
                    replace_active_dialog(&act_dlg, None);
                    banner.hide();
                }
                UiEvent::MsgBox {
                    msgtype,
                    title,
                    text,
                    retry,
                } => {
                    if msgtype.contains("password") {
                        banner.hide();
                        show_password_dialog_async(
                            &win,
                            &title,
                            &text,
                            s.clone(),
                            last_pw.clone(),
                            act_dlg.clone(),
                        );
                    } else if msgtype.contains("2fa") {
                        banner.hide();
                        show_2fa_dialog_async(&win, &title, s.clone(), act_dlg.clone());
                    } else if msgtype.contains("insecure-connection") {
                        banner.hide();
                        show_insecure_connection_dialog_async(
                            &win,
                            &title,
                            &text,
                            s.clone(),
                            act_dlg.clone(),
                        );
                    } else if is_non_blocking_status_msgtype(&msgtype) {
                        let msg = if text.is_empty() {
                            title.clone()
                        } else {
                            text.clone()
                        };
                        status.set_text(&msg);
                        banner.set_text(&msg);
                        banner.show();
                    } else {
                        banner.hide();
                        status.set_text(&format!("{title}: {text}"));
                        show_error_dialog_async(
                            &win,
                            &title,
                            &text,
                            retry,
                            pid_label.clone(),
                            status.clone(),
                            banner.clone(),
                            s.clone(),
                            act_dlg.clone(),
                        );
                    }
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        });
    }

    // Window close cleanup
    {
        let s = session.clone();
        let count = open_windows.clone();
        let act_dlg = active_dialog.clone();
        let cp = chat_panel.clone();
        window.connect_delete_event(move |_, _| {
            replace_active_dialog(&act_dlg, None);
            cp.destroy();
            s.close();
            let remaining = count.get().saturating_sub(1);
            count.set(remaining);
            if remaining == 0 {
                gtk::main_quit();
            }
            Propagation::Proceed
        });
    }

    window.show_all();
    drawing_area.grab_focus();
    session.reconnect(false);
}

fn show_network_dialog(parent: &gtk::Window) {
    let dialog = gtk::Dialog::with_buttons(
        Some("ID / Relay Server"),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Save", gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_size(420, 220);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let grid = gtk::Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(8);

    let id_entry = gtk::Entry::new();
    id_entry.set_hexpand(true);
    id_entry.set_text(&ui_interface::get_option(
        keys::OPTION_CUSTOM_RENDEZVOUS_SERVER,
    ));

    let relay_entry = gtk::Entry::new();
    relay_entry.set_hexpand(true);
    relay_entry.set_text(&ui_interface::get_option(keys::OPTION_RELAY_SERVER));

    let key_entry = gtk::Entry::new();
    key_entry.set_hexpand(true);
    key_entry.set_text(&ui_interface::get_option(keys::OPTION_KEY));

    for (row, (label, entry)) in [
        ("ID Server:", &id_entry),
        ("Relay Server:", &relay_entry),
        ("Key:", &key_entry),
    ]
    .iter()
    .enumerate()
    {
        let lbl = gtk::Label::new(Some(label));
        lbl.set_halign(gtk::Align::End);
        grid.attach(&lbl, 0, row as i32, 1, 1);
        grid.attach(*entry, 1, row as i32, 1, 1);
    }

    content.pack_start(&grid, true, true, 0);
    dialog.show_all();

    if dialog.run() == gtk::ResponseType::Ok {
        ui_interface::set_option(
            keys::OPTION_CUSTOM_RENDEZVOUS_SERVER.to_owned(),
            id_entry.text().trim().to_owned(),
        );
        ui_interface::set_option(
            keys::OPTION_RELAY_SERVER.to_owned(),
            relay_entry.text().trim().to_owned(),
        );
        ui_interface::set_option(
            keys::OPTION_KEY.to_owned(),
            key_entry.text().trim().to_owned(),
        );
    }
    dialog.close();
}

fn open_main_window(open_windows: Rc<Cell<usize>>) {
    ui_interface::start_option_status_sync();

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("{} (FreeBSD GTK3)", crate::get_app_name()));
    window.set_default_size(680, 500);

    open_windows.set(open_windows.get() + 1);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    // Local ID & Password card
    let local_frame = gtk::Frame::new(Some("Your Desktop"));
    let local_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    local_box.set_margin_top(10);
    local_box.set_margin_bottom(10);
    local_box.set_margin_start(12);
    local_box.set_margin_end(12);

    let id_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let id_title = gtk::Label::new(Some("ID:"));
    id_title.set_width_chars(10);
    id_title.set_xalign(0.0);
    let id_value = gtk::Label::new(Some(&Config::get_id()));
    id_value.set_selectable(true);
    id_value.set_xalign(0.0);
    let copy_id_btn = gtk::Button::with_label("Copy ID");
    id_row.pack_start(&id_title, false, false, 0);
    id_row.pack_start(&id_value, true, true, 0);
    id_row.pack_start(&copy_id_btn, false, false, 0);
    local_box.pack_start(&id_row, false, false, 0);

    let pwd_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let pwd_title = gtk::Label::new(Some("Password:"));
    pwd_title.set_width_chars(10);
    pwd_title.set_xalign(0.0);
    let pwd_value = gtk::Label::new(Some(&ui_interface::temporary_password()));
    pwd_value.set_selectable(true);
    pwd_value.set_xalign(0.0);
    let refresh_pwd_btn = gtk::Button::with_label("Refresh");
    pwd_row.pack_start(&pwd_title, false, false, 0);
    pwd_row.pack_start(&pwd_value, true, true, 0);
    pwd_row.pack_start(&refresh_pwd_btn, false, false, 0);
    local_box.pack_start(&pwd_row, false, false, 0);

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let status_label = gtk::Label::new(Some("Status: Connecting..."));
    status_label.set_xalign(0.0);
    let net_btn = gtk::Button::with_label("ID / Relay Server...");
    status_row.pack_start(&status_label, true, true, 0);
    status_row.pack_start(&net_btn, false, false, 0);
    local_box.pack_start(&status_row, false, false, 0);

    local_frame.add(&local_box);
    root.pack_start(&local_frame, false, false, 0);

    // Control Remote Desktop card
    let remote_frame = gtk::Frame::new(Some("Control Remote Desktop"));
    let remote_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    remote_box.set_margin_top(10);
    remote_box.set_margin_bottom(10);
    remote_box.set_margin_start(12);
    remote_box.set_margin_end(12);

    let peer_entry = gtk::Entry::new();
    peer_entry.set_placeholder_text(Some("Enter Remote ID or IP"));
    let connect_btn = gtk::Button::with_label("Connect");
    let transfer_btn = gtk::Button::with_label("Transfer Files");
    remote_box.pack_start(&peer_entry, true, true, 0);
    remote_box.pack_start(&connect_btn, false, false, 0);
    remote_box.pack_start(&transfer_btn, false, false, 0);
    remote_frame.add(&remote_box);
    root.pack_start(&remote_frame, false, false, 0);

    // Recent sessions
    let recent_frame = gtk::Frame::new(Some("Recent Sessions"));
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    let listbox = gtk::ListBox::new();
    listbox.set_selection_mode(gtk::SelectionMode::Single);

    let peers = PeerConfig::peers(None);
    for (id, _, peer) in peers {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row_box.set_margin_top(6);
        row_box.set_margin_bottom(6);
        row_box.set_margin_start(8);
        row_box.set_margin_end(8);

        let desc = if !peer.info.hostname.is_empty() {
            format!("{id}  —  {} ({})", peer.info.hostname, peer.info.platform)
        } else {
            id.clone()
        };
        let lbl = gtk::Label::new(Some(&desc));
        lbl.set_xalign(0.0);
        let btn = gtk::Button::with_label("Connect");
        let files_row_btn = gtk::Button::with_label("Files");
        {
            let id_clone = id.clone();
            let ow = open_windows.clone();
            btn.connect_clicked(move |_| {
                open_remote_window(id_clone.clone(), None, ow.clone());
            });
        }
        {
            let id_clone = id.clone();
            let ow = open_windows.clone();
            files_row_btn.connect_clicked(move |_| {
                open_file_transfer_window(id_clone.clone(), None, ow.clone());
            });
        }
        row_box.pack_start(&lbl, true, true, 0);
        row_box.pack_start(&files_row_btn, false, false, 0);
        row_box.pack_start(&btn, false, false, 0);
        listbox.add(&row_box);
    }
    scroll.add(&listbox);
    recent_frame.add(&scroll);
    root.pack_start(&recent_frame, true, true, 0);

    window.add(&root);

    // Actions
    {
        let id_lbl = id_value.clone();
        copy_id_btn.connect_clicked(move |_| {
            let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            cb.set_text(&id_lbl.text());
        });
    }
    refresh_pwd_btn.connect_clicked(|_| {
        ui_interface::update_temporary_password();
    });
    {
        let win = window.clone();
        net_btn.connect_clicked(move |_| {
            show_network_dialog(&win);
        });
    }
    {
        let entry = peer_entry.clone();
        let ow = open_windows.clone();
        connect_btn.connect_clicked(move |_| {
            let id = entry.text().to_string();
            open_remote_window(id, None, ow.clone());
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
        let ow = open_windows.clone();
        peer_entry.connect_activate(move |entry| {
            let id = entry.text().to_string();
            open_remote_window(id, None, ow.clone());
        });
    }

    // Periodic status/ID/password refresh
    {
        let id_lbl = id_value.clone();
        let pwd_lbl = pwd_value.clone();
        let st_lbl = status_label.clone();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let id = Config::get_id();
            if !id.is_empty() {
                id_lbl.set_text(&id);
            }
            let pwd = ui_interface::temporary_password();
            if !pwd.is_empty() {
                pwd_lbl.set_text(&pwd);
            }
            let st = ui_interface::get_connect_status();
            let text = match st.status_num {
                1 => "Status: Ready".to_owned(),
                -1 => "Status: Not ready (check network / ID server)".to_owned(),
                _ => "Status: Connecting...".to_owned(),
            };
            st_lbl.set_text(&text);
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

fn parse_password_arg(args: &[String]) -> Option<String> {
    let mut i = 2;
    while i + 1 < args.len() {
        if args[i] == "--password" {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

pub fn start(args: &mut [String]) {
    if args.first().map(|s| s.as_str()) == Some("--cm") {
        return;
    }

    if let Err(err) = gtk::init() {
        log::error!("Failed to initialize GTK3: {err}");
        eprintln!("Failed to initialize GTK3 (is DISPLAY set?): {err}");
        return;
    }

    let open_windows = Rc::new(Cell::new(0usize));

    if args.len() >= 2 && args[0] == "--connect" {
        open_remote_window(args[1].clone(), parse_password_arg(args), open_windows);
    } else if args.len() >= 2 && args[0] == "--file-transfer" {
        open_file_transfer_window(args[1].clone(), parse_password_arg(args), open_windows);
    } else {
        open_main_window(open_windows);
    }

    gtk::main();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_viewport_map_point_aspect_fit_and_offset() {
        let vp = Viewport {
            offset_x: 100.0,
            offset_y: 50.0,
            scale: 0.5,
            remote_x: 1920,
            remote_y: 0,
            remote_w: 1920,
            remote_h: 1080,
        };
        assert_eq!(vp.map_point(100.0, 50.0), Some((1920, 0)));
        assert_eq!(vp.map_point(580.0, 320.0), Some((1920 + 960, 540)));
        assert_eq!(vp.map_point(0.0, 0.0), Some((1920, 0)));
        assert_eq!(vp.map_point(5000.0, 5000.0), Some((1920 + 1919, 1079)));

        let empty = Viewport::default();
        assert_eq!(empty.map_point(10.0, 10.0), None);
    }

    #[test]
    fn test_input_mappings() {
        assert_eq!(gtk_button_to_mask(1), Some(MOUSE_BUTTON_LEFT));
        assert_eq!(gtk_button_to_mask(2), Some(MOUSE_BUTTON_WHEEL));
        assert_eq!(gtk_button_to_mask(3), Some(MOUSE_BUTTON_RIGHT));
        assert_eq!(gtk_button_to_mask(8), Some(MOUSE_BUTTON_BACK));
        assert_eq!(gtk_button_to_mask(9), Some(MOUSE_BUTTON_FORWARD));
        assert_eq!(gtk_button_to_mask(99), None);

        let state = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK | ModifierType::LOCK_MASK;
        assert_eq!(modifiers_from_state(state), (false, true, true, false));
        assert_eq!(lock_modes_from_state(state), 1);
    }

    #[test]
    fn test_non_blocking_status_msgtypes() {
        assert!(is_non_blocking_status_msgtype("success"));
        assert!(is_non_blocking_status_msgtype("wait-remote-accept-nook"));
        assert!(is_non_blocking_status_msgtype("restarting"));
        assert!(is_non_blocking_status_msgtype("custom-nocancel"));
        assert!(!is_non_blocking_status_msgtype("error"));
        assert!(!is_non_blocking_status_msgtype("input-password"));
    }

    #[test]
    fn test_remote_path_helpers_and_size_format() {
        assert_eq!(join_remote_path("/home/user", "file.txt", false), "/home/user/file.txt");
        assert_eq!(join_remote_path("/", "etc", false), "/etc");
        assert_eq!(join_remote_path("C:\\Users", "doc.pdf", true), "C:\\Users\\doc.pdf");
        assert_eq!(join_remote_path("", "C:\\", true), "C:\\");

        assert_eq!(parent_remote_path("/home/user/docs", false), "/home/user");
        assert_eq!(parent_remote_path("/home", false), "/");
        assert_eq!(parent_remote_path("/", false), "/");
        assert_eq!(parent_remote_path("C:\\Users\\Alice", true), "C:\\Users");
        assert_eq!(parent_remote_path("C:\\Users", true), "C:\\");
        assert_eq!(parent_remote_path("C:\\", true), "");

        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
    }
}
