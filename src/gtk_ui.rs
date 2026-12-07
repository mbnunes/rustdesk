use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use base::{config::keys, message_proto::*};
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
    client::QualityStatus,
    common::input::{
        MOUSE_BUTTON_BACK, MOUSE_BUTTON_FORWARD, MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT,
        MOUSE_BUTTON_WHEEL, MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL,
    },
    ui_interface,
    ui_session_interface::{InvokeUiSession, Session},
};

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
    },
    Connected,
    Closed,
    MsgBox {
        msgtype: String,
        title: String,
        text: String,
        retry: bool,
    },
    CancelMsgBox,
    CursorPos(i32, i32),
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
        self.emit(UiEvent::Closed);
    }

    fn update_quality_status(&self, _qs: QualityStatus) {}
    fn set_connection_type(&self, _is_secured: bool, _direct: bool, _stream_type: &str) {}
    fn set_fingerprint(&self, _fingerprint: String) {}
    fn job_error(&self, _id: i32, _err: String, _file_num: i32) {}
    fn job_done(&self, _id: i32, _file_num: i32) {}
    fn clear_all_jobs(&self) {}
    fn new_message(&self, _msg: String) {}
    fn update_transfer_list(&self) {}
    fn load_last_job(&self, _cnt: i32, _job_json: &str, _auto_start: bool) {}
    fn update_folder_files(
        &self,
        _id: i32,
        _entries: &Vec<FileEntry>,
        _path: String,
        _is_local: bool,
        _only_count: bool,
    ) {
    }
    fn confirm_delete_files(&self, _id: i32, _i: i32, _name: String) {}
    fn override_file_confirm(
        &self,
        _id: i32,
        _file_num: i32,
        _to: String,
        _is_upload: bool,
        _is_identical: bool,
    ) {
    }
    fn update_block_input_state(&self, _on: bool) {}
    fn job_progress(&self, _id: i32, _file_num: i32, _speed: f64, _finished_size: f64) {}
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

fn show_password_dialog(
    parent: &gtk::Window,
    title: &str,
    message: &str,
    session: &Session<GtkSessionHandler>,
) {
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() {
            "Password Required"
        } else {
            title
        }),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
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

    dialog.show_all();
    let resp = dialog.run();
    let pwd = entry.text().to_string();
    let rem = remember.is_active();
    dialog.close();

    if resp == gtk::ResponseType::Ok {
        session.login(String::new(), String::new(), pwd, rem);
    } else {
        session.close();
        parent.close();
    }
}

fn show_2fa_dialog(parent: &gtk::Window, title: &str, session: &Session<GtkSessionHandler>) {
    let dialog = gtk::Dialog::with_buttons(
        Some(if title.is_empty() {
            "2FA Verification"
        } else {
            title
        }),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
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

    dialog.show_all();
    let resp = dialog.run();
    let code = entry.text().to_string();
    let trust_dev = trust.is_active();
    dialog.close();

    if resp == gtk::ResponseType::Ok {
        session.send2fa(code, trust_dev);
    } else {
        session.close();
        parent.close();
    }
}

fn open_remote_window(peer_id: String, password: Option<String>, open_windows: Rc<Cell<usize>>) {
    let peer_id = peer_id.trim().replace(' ', "");
    if peer_id.is_empty() {
        return;
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("RustDesk - {peer_id}"));
    window.set_default_size(1280, 760);

    open_windows.set(open_windows.get() + 1);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    toolbar.set_margin_top(4);
    toolbar.set_margin_bottom(4);
    toolbar.set_margin_start(8);
    toolbar.set_margin_end(8);

    let status_label = gtk::Label::new(Some(&format!("Connecting to {peer_id}...")));
    status_label.set_halign(gtk::Align::Start);
    toolbar.pack_start(&status_label, true, true, 0);

    let display_combo = gtk::ComboBoxText::new();
    display_combo.set_no_show_all(true);
    toolbar.pack_start(&display_combo, false, false, 0);

    let cad_btn = gtk::Button::with_label("Ctrl+Alt+Del");
    toolbar.pack_start(&cad_btn, false, false, 0);

    let fs_btn = gtk::Button::with_label("Fullscreen");
    toolbar.pack_start(&fs_btn, false, false, 0);

    let disconnect_btn = gtk::Button::with_label("Disconnect");
    toolbar.pack_start(&disconnect_btn, false, false, 0);

    vbox.pack_start(&toolbar, false, false, 0);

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
    vbox.pack_start(&drawing_area, true, true, 0);
    window.add(&vbox);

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
        password,
        None,
        "",
    );

    let viewport = Rc::new(RefCell::new(Viewport::default()));
    let remote_cursor = Rc::new(RefCell::new(Option::<(i32, i32)>::None));
    let is_fullscreen = Rc::new(Cell::new(false));
    let updating_displays = Rc::new(Cell::new(false));

    // Toolbar actions
    {
        let s = session.clone();
        cad_btn.connect_clicked(move |_| {
            s.ctrl_alt_del();
        });
    }
    {
        let win = window.clone();
        let fs = is_fullscreen.clone();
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
        display_combo.connect_changed(move |combo| {
            if updating.get() {
                return;
            }
            if let Some(idx) = combo.active() {
                s.switch_display(idx as i32);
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
        let vp_ref = viewport.clone();
        let cursor_ref = remote_cursor.clone();
        let combo = display_combo.clone();
        let updating = updating_displays.clone();
        let s = session.clone();
        let pid_label = peer_id.clone();

        rx.attach(None, move |ev| {
            match ev {
                UiEvent::FrameReady => {
                    shared.redraw_pending.store(false, Ordering::Release);
                    area.queue_draw();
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
                UiEvent::SetPeerInfo { hostname, username } => {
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
                    status.set_text(&format!("Connected - {pid_label}"));
                    area.grab_focus();
                }
                UiEvent::Closed => {
                    status.set_text("Disconnected");
                }
                UiEvent::CursorPos(x, y) => {
                    *cursor_ref.borrow_mut() = Some((x, y));
                    area.queue_draw();
                }
                UiEvent::CancelMsgBox => {}
                UiEvent::MsgBox {
                    msgtype,
                    title,
                    text,
                    retry,
                } => {
                    if msgtype.contains("password") {
                        show_password_dialog(&win, &title, &text, &s);
                    } else if msgtype.contains("2fa") {
                        show_2fa_dialog(&win, &title, &s);
                    } else if msgtype == "restarting"
                        || msgtype == "waiting"
                        || msgtype == "custom-nocancel"
                    {
                        status.set_text(&format!("{title}: {text}"));
                    } else {
                        status.set_text(&format!("{title}: {text}"));
                        let buttons = if retry {
                            gtk::ButtonsType::OkCancel
                        } else {
                            gtk::ButtonsType::Close
                        };
                        let dlg = gtk::MessageDialog::new(
                            Some(&win),
                            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                            gtk::MessageType::Warning,
                            buttons,
                            &format!("{title}\n\n{text}"),
                        );
                        if retry {
                            if let Some(ok_btn) = dlg.widget_for_response(gtk::ResponseType::Ok) {
                                if let Ok(btn) = ok_btn.downcast::<gtk::Button>() {
                                    btn.set_label("Retry");
                                }
                            }
                        }
                        let resp = dlg.run();
                        dlg.close();
                        if retry && resp == gtk::ResponseType::Ok {
                            status.set_text(&format!("Reconnecting to {pid_label}..."));
                            s.reconnect(false);
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Window close cleanup
    {
        let s = session.clone();
        let count = open_windows.clone();
        window.connect_delete_event(move |_, _| {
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
    window.set_default_size(640, 480);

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
    remote_box.pack_start(&peer_entry, true, true, 0);
    remote_box.pack_start(&connect_btn, false, false, 0);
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
        {
            let id_clone = id.clone();
            let ow = open_windows.clone();
            btn.connect_clicked(move |_| {
                open_remote_window(id_clone.clone(), None, ow.clone());
            });
        }
        row_box.pack_start(&lbl, true, true, 0);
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
        let peer_id = args[1].clone();
        let mut password = None;
        let mut i = 2;
        while i + 1 < args.len() {
            if args[i] == "--password" {
                password = Some(args[i + 1].clone());
                break;
            }
            i += 1;
        }
        open_remote_window(peer_id, password, open_windows);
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
        // Points outside the scaled frame clamp to remote display bounds.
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
}
