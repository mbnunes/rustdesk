mod file_transfer;
mod home;
mod remote;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Once,
    },
};

use base::{config::keys, message_proto::*};
use gtk::{
    gdk::{self, ModifierType},
    glib,
    prelude::*,
};
use hbb_common::{log, rendezvous_proto::ConnType};

use crate::{
    client::QualityStatus,
    common::input::{
        MOUSE_BUTTON_BACK, MOUSE_BUTTON_FORWARD, MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT,
        MOUSE_BUTTON_WHEEL,
    },
    lang, ui_interface,
    ui_session_interface::{InvokeUiSession, Session},
};

pub(crate) use file_transfer::open_file_transfer_window;
pub(crate) use remote::RemoteWorkspace;

const APP_CSS: &str = r#"
.rd-sidebar {
    background-color: @theme_base_color;
    border-right: 1px solid alpha(@theme_fg_color, 0.12);
    padding: 16px;
}
.rd-title {
    font-size: 17px;
    font-weight: 700;
}
.rd-section-title {
    font-size: 13px;
    font-weight: 600;
    opacity: 0.78;
}
.rd-id-display {
    font-size: 24px;
    font-weight: 700;
    color: #1677ff;
    letter-spacing: 1px;
}
.rd-pwd-display {
    font-size: 16px;
    font-weight: 600;
    font-family: monospace;
}
.rd-card {
    background-color: @theme_base_color;
    border: 1px solid alpha(@theme_fg_color, 0.14);
    border-radius: 10px;
    padding: 12px;
}
.rd-peer-card {
    background-color: @theme_base_color;
    border: 1px solid alpha(@theme_fg_color, 0.14);
    border-radius: 10px;
    padding: 10px 12px;
    min-width: 240px;
}
.rd-peer-card:hover {
    border-color: #1677ff;
}
.rd-peer-badge {
    background-color: alpha(#1677ff, 0.14);
    color: #1677ff;
    border-radius: 6px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}
.rd-status-ready {
    color: #2ea043;
    font-weight: 600;
}
.rd-status-connecting {
    color: #d29922;
    font-weight: 600;
}
.rd-status-error {
    color: #f85149;
    font-weight: 600;
}
.rd-primary-btn {
    background-image: none;
    background-color: #1677ff;
    color: #ffffff;
    font-weight: 600;
}
.rd-primary-btn:hover {
    background-color: #3c8eff;
}
.rd-floating-bar {
    background-color: rgba(24, 28, 36, 0.94);
    color: #f0f2f5;
    border-bottom-left-radius: 10px;
    border-bottom-right-radius: 10px;
    border: 1px solid rgba(255, 255, 255, 0.15);
    border-top: none;
    padding: 4px 10px;
}
.rd-floating-bar label {
    color: #f0f2f5;
}
.rd-quality-pill {
    background-color: rgba(255, 255, 255, 0.10);
    border-radius: 6px;
    padding: 2px 8px;
    font-size: 11px;
    font-family: monospace;
}
.rd-rec-badge {
    background-color: #d93025;
    color: #ffffff;
    border-radius: 6px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 700;
}
.rd-toggle-tab {
    background-color: rgba(24, 28, 36, 0.90);
    color: #f0f2f5;
    border-bottom-left-radius: 8px;
    border-bottom-right-radius: 8px;
    border: 1px solid rgba(255, 255, 255, 0.16);
    border-top: none;
    min-height: 16px;
    min-width: 48px;
    padding: 0px 12px;
    font-size: 10px;
}
.rd-status-banner {
    background-color: rgba(20, 23, 30, 0.90);
    color: #ffffff;
    border-radius: 10px;
    border: 1px solid rgba(255, 255, 255, 0.18);
    padding: 14px 24px;
    font-size: 14px;
}
"#;

pub(crate) fn install_css_once() {
    static CSS_ONCE: Once = Once::new();
    CSS_ONCE.call_once(|| {
        let provider = gtk::CssProvider::new();
        if let Err(err) = provider.load_from_data(APP_CSS.as_bytes()) {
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

pub(crate) fn tr(key: &str) -> String {
    lang::translate(key.to_owned())
}

pub(crate) fn format_id(id: &str) -> String {
    let digits: String = id.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() >= 6 && digits.chars().all(|c| c.is_ascii_digit()) {
        let mut out = String::with_capacity(digits.len() + 3);
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && i % 3 == 0 {
                out.push(' ');
            }
            out.push(ch);
        }
        out
    } else {
        digits
    }
}

pub(crate) struct FrameBuffer {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) bgra: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Viewport {
    pub(crate) offset_x: f64,
    pub(crate) offset_y: f64,
    pub(crate) scale: f64,
    pub(crate) remote_x: i32,
    pub(crate) remote_y: i32,
    pub(crate) remote_w: i32,
    pub(crate) remote_h: i32,
}

impl Viewport {
    pub(crate) fn map_point(&self, wx: f64, wy: f64) -> Option<(i32, i32)> {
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

pub(crate) enum UiEvent {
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
    QualityUpdate {
        fps: Option<i32>,
        delay: Option<i32>,
        codec: Option<String>,
        speed: Option<String>,
    },
    RecordStatus(bool),
    BlockInputState(bool),
    ScreenshotResp(String),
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
        speed: f64,
        finished_size: f64,
    },
    JobDone {
        id: i32,
    },
    JobError {
        id: i32,
        err: String,
    },
    OverrideConfirm {
        id: i32,
        file_num: i32,
        to: String,
        is_upload: bool,
    },
    DeleteConfirm {
        id: i32,
        file_num: i32,
        name: String,
    },
}

pub(crate) struct RemoteShared {
    pub(crate) frame: Mutex<Option<FrameBuffer>>,
    pub(crate) redraw_pending: AtomicBool,
    pub(crate) tx: Mutex<Option<glib::Sender<UiEvent>>>,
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
    pub(crate) shared: Arc<RemoteShared>,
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

    fn close_success(&self) {
        self.emit(UiEvent::FirstFrameReady);
    }

    fn update_quality_status(&self, qs: QualityStatus) {
        let fps = qs.fps.values().next().copied();
        let codec = qs.codec_format.map(|c| format!("{c:?}"));
        self.emit(UiEvent::QualityUpdate {
            fps,
            delay: qs.delay,
            codec,
            speed: qs.speed,
        });
    }

    fn set_connection_type(&self, _is_secured: bool, _direct: bool, _stream_type: &str) {}
    fn set_fingerprint(&self, _fingerprint: String) {}

    fn job_error(&self, id: i32, err: String, _file_num: i32) {
        self.emit(UiEvent::JobError { id, err });
    }

    fn job_done(&self, id: i32, _file_num: i32) {
        self.emit(UiEvent::JobDone { id });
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
        _is_identical: bool,
    ) {
        self.emit(UiEvent::OverrideConfirm {
            id,
            file_num,
            to,
            is_upload,
        });
    }

    fn update_block_input_state(&self, on: bool) {
        self.emit(UiEvent::BlockInputState(on));
    }

    fn job_progress(&self, id: i32, _file_num: i32, speed: f64, finished_size: f64) {
        self.emit(UiEvent::JobProgress {
            id,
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

    fn update_record_status(&self, start: bool) {
        self.emit(UiEvent::RecordStatus(start));
    }

    fn printer_request(&self, _id: i32, _path: String) {}

    fn handle_screenshot_resp(&self, _sid: String, msg: String) {
        self.emit(UiEvent::ScreenshotResp(msg));
    }

    fn handle_terminal_response(&self, _response: TerminalResponse) {}
}

pub(crate) fn modifiers_from_state(state: ModifierType) -> (bool, bool, bool, bool) {
    let alt = state.contains(ModifierType::MOD1_MASK);
    let ctrl = state.contains(ModifierType::CONTROL_MASK);
    let shift = state.contains(ModifierType::SHIFT_MASK);
    let command =
        state.contains(ModifierType::SUPER_MASK) || state.contains(ModifierType::META_MASK);
    (alt, ctrl, shift, command)
}

pub(crate) fn lock_modes_from_state(state: ModifierType) -> i32 {
    let mut modes = 0;
    if state.contains(ModifierType::LOCK_MASK) {
        modes |= 1;
    }
    if state.contains(ModifierType::MOD2_MASK) {
        modes |= 2;
    }
    modes
}

pub(crate) fn gtk_button_to_mask(button: u32) -> Option<i32> {
    match button {
        1 => Some(MOUSE_BUTTON_LEFT),
        2 => Some(MOUSE_BUTTON_WHEEL),
        3 => Some(MOUSE_BUTTON_RIGHT),
        8 => Some(MOUSE_BUTTON_BACK),
        9 => Some(MOUSE_BUTTON_FORWARD),
        _ => None,
    }
}

pub(crate) fn is_non_blocking_status_msgtype(msgtype: &str) -> bool {
    msgtype == "success"
        || msgtype == "restarting"
        || msgtype == "custom-nocancel"
        || msgtype.contains("wait")
}

pub(crate) fn replace_active_dialog(
    active: &Rc<RefCell<Option<gtk::Dialog>>>,
    new_dlg: Option<gtk::Dialog>,
) {
    if let Some(prev) = active.borrow_mut().take() {
        prev.close();
    }
    *active.borrow_mut() = new_dlg;
}

pub(crate) fn show_password_dialog_async(
    parent: &gtk::Window,
    title: &str,
    message: &str,
    session: Session<GtkSessionHandler>,
    last_password: Rc<RefCell<Option<String>>>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
    on_cancel: Rc<dyn Fn()>,
) {
    let title_str = if title.is_empty() {
        tr("Password Required")
    } else {
        tr(title)
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&title_str),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_response(gtk::ResponseType::Ok);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

    if !message.is_empty() {
        let lbl = gtk::Label::new(Some(&tr(message)));
        lbl.set_halign(gtk::Align::Start);
        content.pack_start(&lbl, false, false, 0);
    }

    let entry = gtk::Entry::new();
    entry.set_visibility(false);
    entry.set_activates_default(true);
    entry.set_placeholder_text(Some(&tr("Password")));
    content.pack_start(&entry, false, false, 0);

    let remember = gtk::CheckButton::with_label(&tr("Remember password"));
    remember.set_active(true);
    content.pack_start(&remember, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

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
            on_cancel();
        }
        active_ref.borrow_mut().take();
        dlg.close();
    });

    dialog.show_all();
    entry.grab_focus();
}

pub(crate) fn show_2fa_dialog_async(
    parent: &gtk::Window,
    title: &str,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
    on_cancel: Rc<dyn Fn()>,
) {
    let title_str = if title.is_empty() {
        tr("2FA Verification")
    } else {
        tr(title)
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&title_str),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_response(gtk::ResponseType::Ok);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

    let entry = gtk::Entry::new();
    entry.set_activates_default(true);
    entry.set_placeholder_text(Some("2FA"));
    content.pack_start(&entry, false, false, 0);

    let trust = gtk::CheckButton::with_label(&tr("Trust this device"));
    trust.set_active(session.get_enable_trusted_devices());
    content.pack_start(&trust, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let active_ref = active_dialog.clone();
    let entry_ref = entry.clone();
    dialog.connect_response(move |dlg, resp| {
        if resp == gtk::ResponseType::Ok {
            session.send2fa(entry_ref.text().to_string(), trust.is_active());
        } else {
            session.close();
            on_cancel();
        }
        active_ref.borrow_mut().take();
        dlg.close();
    });

    dialog.show_all();
    entry.grab_focus();
}

pub(crate) fn show_insecure_connection_dialog_async(
    parent: &gtk::Window,
    title: &str,
    text: &str,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let title_str = if title.is_empty() {
        tr("Insecure Connection")
    } else {
        tr(title)
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&title_str),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    let content = dialog.content_area();
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

    let msg = if text.is_empty() || text == "conn-e2ee-unavailable-tip" {
        tr("conn-e2ee-unavailable-tip")
    } else {
        tr(text)
    };
    let lbl = gtk::Label::new(Some(&msg));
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

pub(crate) fn show_error_dialog_async(
    parent: &gtk::Window,
    title: &str,
    text: &str,
    retry: bool,
    peer_id: String,
    status_label: gtk::Label,
    banner_label: Option<gtk::Label>,
    session: Session<GtkSessionHandler>,
    active_dialog: Rc<RefCell<Option<gtk::Dialog>>>,
) {
    let close_lbl = tr("Close");
    let retry_lbl = tr("Retry");
    let buttons: Vec<(&str, gtk::ResponseType)> = if retry {
        vec![
            (close_lbl.as_str(), gtk::ResponseType::Close),
            (retry_lbl.as_str(), gtk::ResponseType::Ok),
        ]
    } else {
        vec![(close_lbl.as_str(), gtk::ResponseType::Close)]
    };
    let title_str = if title.is_empty() {
        tr("Error")
    } else {
        tr(title)
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&title_str),
        Some(parent),
        gtk::DialogFlags::DESTROY_WITH_PARENT,
        &buttons,
    );
    let content = dialog.content_area();
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

    let body = if text.is_empty() {
        title_str.clone()
    } else {
        tr(text)
    };
    let lbl = gtk::Label::new(Some(&body));
    lbl.set_line_wrap(true);
    lbl.set_selectable(true);
    content.pack_start(&lbl, false, false, 0);

    replace_active_dialog(&active_dialog, Some(dialog.clone()));

    let active_ref = active_dialog.clone();
    dialog.connect_response(move |dlg, resp| {
        active_ref.borrow_mut().take();
        dlg.close();
        if retry && resp == gtk::ResponseType::Ok {
            let msg = format!("{} {peer_id}...", tr("Connecting"));
            status_label.set_text(&msg);
            if let Some(banner) = &banner_label {
                banner.set_text(&msg);
                banner.show();
            }
            session.reconnect(false);
        }
    });

    dialog.show_all();
}

pub(crate) fn show_network_dialog(parent: &gtk::Window) {
    let dialog = gtk::Dialog::with_buttons(
        Some(&tr("ID/Relay Server")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dialog.set_default_size(440, 240);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(14);
    content.set_margin_end(14);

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

    let api_entry = gtk::Entry::new();
    api_entry.set_hexpand(true);
    api_entry.set_text(&ui_interface::get_option(keys::OPTION_API_SERVER));

    let key_entry = gtk::Entry::new();
    key_entry.set_hexpand(true);
    key_entry.set_text(&ui_interface::get_option(keys::OPTION_KEY));

    for (row, (label, entry)) in [
        (tr("ID Server"), &id_entry),
        (tr("Relay Server"), &relay_entry),
        (tr("API Server"), &api_entry),
        (tr("Key"), &key_entry),
    ]
    .iter()
    .enumerate()
    {
        let lbl = gtk::Label::new(Some(&format!("{label}:")));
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
            keys::OPTION_API_SERVER.to_owned(),
            api_entry.text().trim().to_owned(),
        );
        ui_interface::set_option(
            keys::OPTION_KEY.to_owned(),
            key_entry.text().trim().to_owned(),
        );
    }
    dialog.close();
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

    install_css_once();

    let open_windows = Rc::new(Cell::new(0usize));
    let workspace = RemoteWorkspace::new(open_windows.clone());

    if args.len() >= 2 && args[0] == "--connect" {
        workspace.open_session(args[1].clone(), parse_password_arg(args));
    } else if args.len() >= 2 && args[0] == "--file-transfer" {
        open_file_transfer_window(args[1].clone(), parse_password_arg(args), open_windows);
    } else {
        home::open_main_window(open_windows, workspace);
    }

    gtk::main();
}

#[cfg(test)]
mod tests {
    use super::{file_transfer::*, *};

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
    fn test_input_mappings_and_format_id() {
        assert_eq!(gtk_button_to_mask(1), Some(MOUSE_BUTTON_LEFT));
        assert_eq!(gtk_button_to_mask(2), Some(MOUSE_BUTTON_WHEEL));
        assert_eq!(gtk_button_to_mask(3), Some(MOUSE_BUTTON_RIGHT));
        assert_eq!(gtk_button_to_mask(8), Some(MOUSE_BUTTON_BACK));
        assert_eq!(gtk_button_to_mask(9), Some(MOUSE_BUTTON_FORWARD));
        assert_eq!(gtk_button_to_mask(99), None);

        let state = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK | ModifierType::LOCK_MASK;
        assert_eq!(modifiers_from_state(state), (false, true, true, false));
        assert_eq!(lock_modes_from_state(state), 1);

        assert_eq!(format_id("1912348975"), "191 234 897 5");
        assert_eq!(format_id("123 456 789"), "123 456 789");
        assert_eq!(format_id("192.168.1.10"), "192.168.1.10");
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
        assert_eq!(
            join_remote_path("/home/user", "file.txt", false),
            "/home/user/file.txt"
        );
        assert_eq!(join_remote_path("/", "etc", false), "/etc");
        assert_eq!(
            join_remote_path("C:\\Users", "doc.pdf", true),
            "C:\\Users\\doc.pdf"
        );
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
