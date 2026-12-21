use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::atomic::Ordering,
};

use gtk::{
    cairo,
    gdk::{EventMask, ModifierType, ScrollDirection},
    glib::{self, translate::IntoGlib, Propagation},
    prelude::*,
};
use hbb_common::{rendezvous_proto::ConnType, SessionID};

use super::{
    append_bounded_chat_line, format_id, gtk_button_to_mask, is_non_blocking_status_msgtype,
    is_stale_modifier_keyval, lock_modes_from_state, modifiers_from_state,
    open_file_transfer_window, replace_active_dialog, show_2fa_dialog_async,
    show_error_dialog_async, show_insecure_connection_dialog_async, show_password_dialog_async, tr,
    zeroize_secret, GtkSessionHandler, UiEvent, Viewport,
};
use crate::{
    common::input::{MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL},
    ui_session_interface::Session,
};

struct ChatPanel {
    window: gtk::Window,
    buffer: gtk::TextBuffer,
    text_view: gtk::TextView,
    unread: Rc<Cell<usize>>,
    unread_badge: gtk::Label,
}

impl ChatPanel {
    fn new(
        parent: &gtk::Window,
        peer_id: &str,
        session: Session<GtkSessionHandler>,
        unread_badge: gtk::Label,
    ) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(&format!("{} - {}", tr("Chat"), format_id(peer_id)));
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
        entry.set_placeholder_text(Some(&tr("Type a message")));
        let send_btn = gtk::Button::with_label(&tr("Send"));
        send_btn.style_context().add_class("rd-primary-btn");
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
            unread_badge,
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
                p.append_line(&tr("Me"), &msg, false);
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
            self.unread_badge.hide();
            self.window.show_all();
            self.window.present();
        }
    }

    fn append_line(&self, sender: &str, text: &str, is_incoming: bool) {
        append_bounded_chat_line(&self.buffer, &self.text_view, sender, text);
        if is_incoming && !self.window.is_visible() {
            let n = self.unread.get() + 1;
            self.unread.set(n);
            self.unread_badge.set_text(&n.to_string());
            self.unread_badge.show();
        }
    }

    fn destroy(&self) {
        self.window.close();
    }
}

fn make_toolbar_icon_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    let img = gtk::Image::from_icon_name(Some(icon_name), gtk::IconSize::Button);
    btn.set_image(Some(&img));
    btn.set_always_show_image(true);
    btn.set_tooltip_text(Some(tooltip));
    btn
}

fn make_toolbar_menu_icon_button(icon_name: &str, tooltip: &str) -> gtk::MenuButton {
    let btn = gtk::MenuButton::new();
    let img = gtk::Image::from_icon_name(Some(icon_name), gtk::IconSize::Button);
    btn.set_image(Some(&img));
    btn.set_tooltip_text(Some(tooltip));
    btn
}

fn make_menu_section_label(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.set_halign(gtk::Align::Start);
    lbl.set_margin_top(4);
    lbl.style_context().add_class("rd-section-title");
    lbl
}

fn make_menu_button_item(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_relief(gtk::ReliefStyle::None);
    if let Some(child) = btn.child() {
        child.set_halign(gtk::Align::Start);
    }
    btn
}

struct WorkspaceInner {
    window: gtk::Window,
    notebook: gtk::Notebook,
    is_fullscreen: Rc<Cell<bool>>,
    cleanups: Rc<RefCell<Vec<(gtk::Widget, Rc<dyn Fn()>)>>>,
}

#[derive(Clone)]
pub(crate) struct RemoteWorkspace {
    open_windows: Rc<Cell<usize>>,
    inner: Rc<RefCell<Option<WorkspaceInner>>>,
}

impl RemoteWorkspace {
    pub(crate) fn new(open_windows: Rc<Cell<usize>>) -> Self {
        Self {
            open_windows,
            inner: Rc::new(RefCell::new(None)),
        }
    }

    fn ensure_window(&self) -> (gtk::Window, gtk::Notebook, Rc<Cell<bool>>, Rc<RefCell<Vec<(gtk::Widget, Rc<dyn Fn()>)>>>) {
        if let Some(ws) = self.inner.borrow().as_ref() {
            return (
                ws.window.clone(),
                ws.notebook.clone(),
                ws.is_fullscreen.clone(),
                ws.cleanups.clone(),
            );
        }

        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(&crate::get_app_name());
        window.set_default_size(1280, 780);

        let notebook = gtk::Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_show_border(false);
        window.add(&notebook);

        let is_fullscreen = Rc::new(Cell::new(false));
        let cleanups: Rc<RefCell<Vec<(gtk::Widget, Rc<dyn Fn()>)>>> =
            Rc::new(RefCell::new(Vec::new()));

        self.open_windows.set(self.open_windows.get() + 1);

        {
            let inner_ref = self.inner.clone();
            let count = self.open_windows.clone();
            let cleanups_ref = cleanups.clone();
            window.connect_delete_event(move |_, _| {
                let items: Vec<_> = cleanups_ref.borrow_mut().drain(..).collect();
                for (_, cleanup) in items {
                    cleanup();
                }
                inner_ref.borrow_mut().take();
                let remaining = count.get().saturating_sub(1);
                count.set(remaining);
                if remaining == 0 {
                    gtk::main_quit();
                }
                Propagation::Proceed
            });
        }

        *self.inner.borrow_mut() = Some(WorkspaceInner {
            window: window.clone(),
            notebook: notebook.clone(),
            is_fullscreen: is_fullscreen.clone(),
            cleanups: cleanups.clone(),
        });

        window.show_all();
        (window, notebook, is_fullscreen, cleanups)
    }

    pub(crate) fn open_session(&self, peer_id: String, password: Option<String>) {
        let peer_id = peer_id.trim().replace(' ', "");
        if peer_id.is_empty() {
            return;
        }

        let (window, notebook, is_fullscreen, cleanups) = self.ensure_window();

        let overlay = gtk::Overlay::new();

        // ScrolledWindow enables both Adaptive (fit) and Original (1:1) view styles
        let scrolled = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);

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
        scrolled.add(&drawing_area);
        overlay.add(&scrolled);

        // ===== CENTERED COLLAPSIBLE FLOATING TOP TOOLBAR =====
        let top_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top_holder.set_halign(gtk::Align::Center);
        top_holder.set_valign(gtk::Align::Start);

        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        revealer.set_transition_duration(180);
        revealer.set_reveal_child(true);

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar.style_context().add_class("rd-floating-bar");

        let status_label = gtk::Label::new(Some(&format_id(&peer_id)));
        status_label.set_margin_end(4);
        status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status_label.set_max_width_chars(22);
        toolbar.pack_start(&status_label, false, false, 0);

        // Fixed-width quality pill prevents the floating bar from jittering as FPS/ms changes.
        let quality_label = gtk::Label::new(None);
        quality_label.set_no_show_all(true);
        quality_label.set_width_chars(26);
        quality_label.set_max_width_chars(26);
        quality_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        quality_label.set_xalign(0.5);
        quality_label.set_size_request(210, -1);
        quality_label.style_context().add_class("rd-quality-pill");
        toolbar.pack_start(&quality_label, false, false, 0);

        let rec_badge = gtk::Label::new(Some("REC"));
        rec_badge.set_no_show_all(true);
        rec_badge.style_context().add_class("rd-rec-badge");
        toolbar.pack_start(&rec_badge, false, false, 0);

        toolbar.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            2,
        );

        // Menu 1: Display / Quality / Codec
        let display_menu_btn =
            make_toolbar_menu_icon_button("video-display-symbolic", &tr("Display"));
        let display_popover = gtk::Popover::new(Some(&display_menu_btn));
        let display_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        display_pop_box.set_margin_top(8);
        display_pop_box.set_margin_bottom(8);
        display_pop_box.set_margin_start(10);
        display_pop_box.set_margin_end(10);
        display_popover.add(&display_pop_box);
        display_menu_btn.set_popover(Some(&display_popover));
        toolbar.pack_start(&display_menu_btn, false, false, 0);

        // Menu 2: Actions
        let actions_menu_btn =
            make_toolbar_menu_icon_button("emblem-system-symbolic", &tr("Actions"));
        let actions_popover = gtk::Popover::new(Some(&actions_menu_btn));
        let actions_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        actions_pop_box.set_margin_top(8);
        actions_pop_box.set_margin_bottom(8);
        actions_pop_box.set_margin_start(10);
        actions_pop_box.set_margin_end(10);
        actions_popover.add(&actions_pop_box);
        actions_menu_btn.set_popover(Some(&actions_popover));
        toolbar.pack_start(&actions_menu_btn, false, false, 0);

        // Menu 3: Input / Audio / Clipboard
        let input_menu_btn =
            make_toolbar_menu_icon_button("input-keyboard-symbolic", &tr("Keyboard"));
        let input_popover = gtk::Popover::new(Some(&input_menu_btn));
        let input_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        input_pop_box.set_margin_top(8);
        input_pop_box.set_margin_bottom(8);
        input_pop_box.set_margin_start(10);
        input_pop_box.set_margin_end(10);
        input_popover.add(&input_pop_box);
        input_menu_btn.set_popover(Some(&input_popover));
        toolbar.pack_start(&input_menu_btn, false, false, 0);

        // Chat icon button with optional unread badge
        let chat_btn = gtk::Button::new();
        chat_btn.set_tooltip_text(Some(&tr("Chat")));
        let chat_btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let chat_icon =
            gtk::Image::from_icon_name(Some("chat-message-new-symbolic"), gtk::IconSize::Button);
        let chat_unread_badge = gtk::Label::new(None);
        chat_unread_badge.set_no_show_all(true);
        chat_unread_badge.style_context().add_class("rd-unread-badge");
        chat_btn_box.pack_start(&chat_icon, false, false, 0);
        chat_btn_box.pack_start(&chat_unread_badge, false, false, 0);
        chat_btn.add(&chat_btn_box);
        toolbar.pack_start(&chat_btn, false, false, 0);

        let files_btn = make_toolbar_icon_button("network-transmit-receive-symbolic", &tr("Transfer file"));
        toolbar.pack_start(&files_btn, false, false, 0);

        let fs_btn = make_toolbar_icon_button("view-fullscreen-symbolic", &tr("Fullscreen"));
        toolbar.pack_start(&fs_btn, false, false, 0);

        let disconnect_btn =
            make_toolbar_icon_button("window-close-symbolic", &tr("Disconnect"));
        disconnect_btn.style_context().add_class("rd-disconnect-btn");
        toolbar.pack_start(&disconnect_btn, false, false, 0);

        revealer.add(&toolbar);

        let toggle_bar_btn = gtk::Button::with_label("^");
        toggle_bar_btn.set_tooltip_text(Some("Collapse / Expand toolbar"));
        toggle_bar_btn.set_halign(gtk::Align::Center);
        toggle_bar_btn.style_context().add_class("rd-toggle-tab");

        top_holder.pack_start(&revealer, false, false, 0);
        top_holder.pack_start(&toggle_bar_btn, false, false, 0);
        overlay.add_overlay(&top_holder);

        // Non-blocking centered status banner
        let banner_label =
            gtk::Label::new(Some(&format!("{} {}...", tr("Connecting"), format_id(&peer_id))));
        banner_label.set_halign(gtk::Align::Center);
        banner_label.set_valign(gtk::Align::Center);
        banner_label.style_context().add_class("rd-status-banner");
        overlay.add_overlay(&banner_label);

        // ===== SESSION INIT =====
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
        let pressed_keys: Rc<RefCell<HashMap<i32, i32>>> = Rc::new(RefCell::new(HashMap::new()));
        let original_size_mode = Rc::new(Cell::new(session.get_view_style() == "original"));
        let current_display = Rc::new(Cell::new(0i32));
        let last_password = Rc::new(RefCell::new(password));
        let active_dialog = Rc::new(RefCell::new(Option::<gtk::Dialog>::None));
        let chat_panel = ChatPanel::new(&window, &peer_id, session.clone(), chat_unread_badge);

        let release_all_pressed_keys: Rc<dyn Fn()> = {
            let s = session.clone();
            let pk = pressed_keys.clone();
            Rc::new(move || {
                let held: Vec<(i32, i32)> = pk.borrow_mut().drain().collect();
                if held.is_empty() {
                    return;
                }
                let kb_mode = s.get_keyboard_mode();
                for (hwcode, keyval) in held {
                    s.handle_flutter_raw_key_event(
                        session_id, &kb_mode, "", keyval, hwcode, 0, false,
                    );
                }
            })
        };

        let reconcile_stale_modifiers: Rc<dyn Fn(ModifierType)> = {
            let s = session.clone();
            let pk = pressed_keys.clone();
            Rc::new(move |state: ModifierType| {
                let stale: Vec<(i32, i32)> = {
                    let mut map = pk.borrow_mut();
                    let stale_keys: Vec<(i32, i32)> = map
                        .iter()
                        .filter(|(_, &keyval)| is_stale_modifier_keyval(keyval, state))
                        .map(|(&hw, &kv)| (hw, kv))
                        .collect();
                    for (hw, _) in &stale_keys {
                        map.remove(hw);
                    }
                    stale_keys
                };
                if stale.is_empty() {
                    return;
                }
                let kb_mode = s.get_keyboard_mode();
                let locks = lock_modes_from_state(state);
                for (hwcode, keyval) in stale {
                    s.handle_flutter_raw_key_event(
                        session_id, &kb_mode, "", keyval, hwcode, locks, false,
                    );
                }
            })
        };

        // ===== TAB HEADER =====
        let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let tab_label = gtk::Label::new(Some(&format_id(&peer_id)));
        let tab_close_btn = gtk::Button::with_label("×");
        tab_close_btn.set_relief(gtk::ReliefStyle::None);
        tab_box.pack_start(&tab_label, false, false, 0);
        tab_box.pack_start(&tab_close_btn, false, false, 0);
        tab_box.show_all();

        let page_widget: gtk::Widget = overlay.clone().upcast();
        let page_idx = notebook.append_page(&overlay, Some(&tab_box));
        overlay.show_all();
        notebook.set_current_page(Some(page_idx));
        window.present();

        // Tab close helper
        let cleanup_tab: Rc<dyn Fn()> = {
            let s = session.clone();
            let act_dlg = active_dialog.clone();
            let cp = chat_panel.clone();
            let pw_ref = last_password.clone();
            let release_keys = release_all_pressed_keys.clone();
            Rc::new(move || {
                release_keys();
                replace_active_dialog(&act_dlg, None);
                zeroize_secret(&mut pw_ref.borrow_mut());
                cp.destroy();
                s.close();
            })
        };
        cleanups
            .borrow_mut()
            .push((page_widget.clone(), cleanup_tab.clone()));

        let close_this_tab: Rc<dyn Fn()> = {
            let nb = notebook.clone();
            let win = window.clone();
            let pw = page_widget.clone();
            let cleanups_ref = cleanups.clone();
            let cleanup_fn = cleanup_tab.clone();
            Rc::new(move || {
                cleanup_fn();
                cleanups_ref.borrow_mut().retain(|(w, _)| w != &pw);
                if let Some(num) = nb.page_num(&pw) {
                    nb.remove_page(Some(num));
                }
                if nb.n_pages() == 0 {
                    win.close();
                }
            })
        };

        {
            let (close_fn, win, s) = (close_this_tab.clone(), window.clone(), session.clone());
            tab_close_btn
                .connect_clicked(move |_| super::conn_note::confirm_close(&win, &s, close_fn.clone()));
        }
        {
            let (close_fn, win, s) = (close_this_tab.clone(), window.clone(), session.clone());
            disconnect_btn
                .connect_clicked(move |_| super::conn_note::confirm_close(&win, &s, close_fn.clone()));
        }

        // ===== POPULATE DISPLAY POPOVER =====
        let monitors_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        display_pop_box.pack_start(&monitors_box, false, false, 0);

        display_pop_box.pack_start(&make_menu_section_label(&tr("View Mode")), false, false, 0);
        let view_fit_btn = gtk::RadioButton::with_label(&tr("Shrink"));
        let view_orig_btn =
            gtk::RadioButton::with_label_from_widget(&view_fit_btn, &tr("Original"));
        if original_size_mode.get() {
            view_orig_btn.set_active(true);
        } else {
            view_fit_btn.set_active(true);
        }
        {
            let s = session.clone();
            let orig = original_size_mode.clone();
            let area = drawing_area.clone();
            let vp = viewport.clone();
            let pop = display_popover.clone();
            view_fit_btn.connect_toggled(move |rb| {
                if rb.is_active() {
                    orig.set(false);
                    s.save_view_style("shrink".to_owned());
                    area.set_size_request(-1, -1);
                    let _ = vp.borrow();
                    area.queue_draw();
                    pop.popdown();
                }
            });
        }
        {
            let s = session.clone();
            let orig = original_size_mode.clone();
            let area = drawing_area.clone();
            let vp = viewport.clone();
            let pop = display_popover.clone();
            view_orig_btn.connect_toggled(move |rb| {
                if rb.is_active() {
                    orig.set(true);
                    s.save_view_style("original".to_owned());
                    let v = *vp.borrow();
                    if v.remote_w > 0 && v.remote_h > 0 {
                        area.set_size_request(v.remote_w, v.remote_h);
                    }
                    area.queue_draw();
                    pop.popdown();
                }
            });
        }
        display_pop_box.pack_start(&view_fit_btn, false, false, 0);
        display_pop_box.pack_start(&view_orig_btn, false, false, 0);

        display_pop_box.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
        display_pop_box.pack_start(&make_menu_section_label(&tr("Image Quality")), false, false, 0);
        let cur_quality = session.get_image_quality();
        let q_best = gtk::RadioButton::with_label(&tr("Good image quality"));
        let q_bal = gtk::RadioButton::with_label_from_widget(&q_best, &tr("Balanced"));
        let q_low =
            gtk::RadioButton::with_label_from_widget(&q_best, &tr("Optimize reaction time"));
        match cur_quality.as_str() {
            "best" => q_best.set_active(true),
            "low" => q_low.set_active(true),
            _ => q_bal.set_active(true),
        }
        for (rb, val) in [(&q_best, "best"), (&q_bal, "balanced"), (&q_low, "low")] {
            let s = session.clone();
            let pop = display_popover.clone();
            rb.connect_toggled(move |b| {
                if b.is_active() {
                    s.save_image_quality(val.to_owned());
                    pop.popdown();
                }
            });
            display_pop_box.pack_start(rb, false, false, 0);
        }

        display_pop_box.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
        display_pop_box.pack_start(&make_menu_section_label(&tr("Codec")), false, false, 0);
        let codec_combo = gtk::ComboBoxText::new();
        for c in ["auto", "vp9", "vp8", "av1", "h264", "h265"] {
            codec_combo.append(Some(c), &c.to_uppercase());
        }
        let cur_codec = session.get_option("codec-preference".to_owned());
        if !codec_combo.set_active_id(Some(if cur_codec.is_empty() { "auto" } else { &cur_codec }))
        {
            codec_combo.set_active_id(Some("auto"));
        }
        {
            let s = session.clone();
            let pop = display_popover.clone();
            codec_combo.connect_changed(move |combo| {
                if let Some(id) = combo.active_id() {
                    s.set_option("codec-preference".to_owned(), id.to_string());
                    s.update_supported_decodings();
                    pop.popdown();
                }
            });
        }
        display_pop_box.pack_start(&codec_combo, false, false, 0);

        display_pop_box.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
        let cursor_chk = gtk::CheckButton::with_label(&tr("Show remote cursor"));
        cursor_chk.set_active(session.get_toggle_option("show-remote-cursor".to_owned()));
        {
            let s = session.clone();
            cursor_chk.connect_toggled(move |_| {
                s.toggle_option("show-remote-cursor".to_owned());
            });
        }
        display_pop_box.pack_start(&cursor_chk, false, false, 0);

        let refresh_video_btn = make_menu_button_item(&tr("Refresh"));
        {
            let s = session.clone();
            let cur_disp = current_display.clone();
            let pop = display_popover.clone();
            refresh_video_btn.connect_clicked(move |_| {
                s.refresh_video(cur_disp.get());
                pop.popdown();
            });
        }
        display_pop_box.pack_start(&refresh_video_btn, false, false, 0);
        display_pop_box.show_all();

        // ===== POPULATE ACTIONS POPOVER =====
        let cad_item = make_menu_button_item(&tr("Insert Ctrl + Alt + Del"));
        {
            let s = session.clone();
            let pop = actions_popover.clone();
            let area = drawing_area.clone();
            cad_item.connect_clicked(move |_| {
                s.ctrl_alt_del();
                pop.popdown();
                area.grab_focus();
            });
        }
        actions_pop_box.pack_start(&cad_item, false, false, 0);

        let lock_item = make_menu_button_item(&tr("Insert Lock"));
        {
            let s = session.clone();
            let pop = actions_popover.clone();
            let area = drawing_area.clone();
            lock_item.connect_clicked(move |_| {
                s.lock_screen();
                pop.popdown();
                area.grab_focus();
            });
        }
        actions_pop_box.pack_start(&lock_item, false, false, 0);

        let restart_item = make_menu_button_item(&tr("Restart Remote Device"));
        {
            let s = session.clone();
            let win = window.clone();
            let pop = actions_popover.clone();
            restart_item.connect_clicked(move |_| {
                pop.popdown();
                let dlg = gtk::Dialog::with_buttons(
                    Some(&tr("Restart Remote Device")),
                    Some(&win),
                    gtk::DialogFlags::DESTROY_WITH_PARENT,
                    &[
                        (&tr("Cancel"), gtk::ResponseType::Cancel),
                        (&tr("OK"), gtk::ResponseType::Ok),
                    ],
                );
                let c = dlg.content_area();
                c.set_margin_top(12);
                c.set_margin_bottom(12);
                c.set_margin_start(14);
                c.set_margin_end(14);
                let lbl = gtk::Label::new(Some(&tr("Are you sure you want to restart the remote device?")));
                c.pack_start(&lbl, false, false, 0);
                let s2 = s.clone();
                dlg.connect_response(move |d, resp| {
                    if resp == gtk::ResponseType::Ok {
                        s2.restart_remote_device();
                    }
                    d.close();
                });
                dlg.show_all();
            });
        }
        actions_pop_box.pack_start(&restart_item, false, false, 0);

        let screenshot_item = make_menu_button_item(&tr("Take Screenshot"));
        {
            let s = session.clone();
            let cur_disp = current_display.clone();
            let pop = actions_popover.clone();
            screenshot_item.connect_clicked(move |_| {
                s.take_screenshot(cur_disp.get(), SessionID::new_v4().to_string());
                pop.popdown();
            });
        }
        actions_pop_box.pack_start(&screenshot_item, false, false, 0);

        let record_item = make_menu_button_item(&tr("Start session recording"));
        let is_recording = Rc::new(Cell::new(false));
        {
            let s = session.clone();
            let rec = is_recording.clone();
            let pop = actions_popover.clone();
            record_item.connect_clicked(move |_| {
                s.record_screen(!rec.get());
                pop.popdown();
            });
        }
        actions_pop_box.pack_start(&record_item, false, false, 0);

        actions_pop_box.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);

        let block_input_chk = gtk::CheckButton::with_label(&tr("Block user input"));
        let block_input_updating = Rc::new(Cell::new(false));
        {
            let s = session.clone();
            let updating = block_input_updating.clone();
            block_input_chk.connect_toggled(move |chk| {
                if updating.get() {
                    return;
                }
                if chk.is_active() {
                    s.toggle_option("block-input".to_owned());
                } else {
                    s.toggle_option("unblock-input".to_owned());
                }
            });
        }
        actions_pop_box.pack_start(&block_input_chk, false, false, 0);

        let privacy_chk = gtk::CheckButton::with_label(&tr("Privacy mode"));
        privacy_chk.set_active(session.get_toggle_option("privacy-mode".to_owned()));
        {
            let s = session.clone();
            privacy_chk.connect_toggled(move |_| {
                s.toggle_option("privacy-mode".to_owned());
            });
        }
        actions_pop_box.pack_start(&privacy_chk, false, false, 0);

        let view_only_chk = gtk::CheckButton::with_label(&tr("View only"));
        view_only_chk.set_active(session.get_toggle_option("view-only".to_owned()));
        {
            let s = session.clone();
            view_only_chk.connect_toggled(move |_| {
                s.toggle_option("view-only".to_owned());
            });
        }
        actions_pop_box.pack_start(&view_only_chk, false, false, 0);

        let lock_end_chk = gtk::CheckButton::with_label(&tr("Lock after session end"));
        lock_end_chk.set_active(session.get_toggle_option("lock-after-session-end".to_owned()));
        {
            let s = session.clone();
            lock_end_chk.connect_toggled(move |_| {
                s.toggle_option("lock-after-session-end".to_owned());
            });
        }
        actions_pop_box.pack_start(&lock_end_chk, false, false, 0);
        actions_pop_box.show_all();

        // ===== POPULATE INPUT / AUDIO / CLIPBOARD POPOVER =====
        input_pop_box.pack_start(&make_menu_section_label(&tr("Keyboard mode")), false, false, 0);
        let cur_kb = session.get_keyboard_mode();
        let kb_map = gtk::RadioButton::with_label(&tr("Map mode"));
        let kb_trans = gtk::RadioButton::with_label_from_widget(&kb_map, &tr("Translate mode"));
        let kb_legacy = gtk::RadioButton::with_label_from_widget(&kb_map, &tr("Legacy mode"));
        match cur_kb.as_str() {
            "translate" => kb_trans.set_active(true),
            "legacy" => kb_legacy.set_active(true),
            _ => kb_map.set_active(true),
        }
        for (rb, mode) in [
            (&kb_map, "map"),
            (&kb_trans, "translate"),
            (&kb_legacy, "legacy"),
        ] {
            let s = session.clone();
            let pop = input_popover.clone();
            rb.connect_toggled(move |b| {
                if b.is_active() {
                    s.save_keyboard_mode(mode.to_owned());
                    pop.popdown();
                }
            });
            input_pop_box.pack_start(rb, false, false, 0);
        }

        input_pop_box.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
        let mute_chk = gtk::CheckButton::with_label(&tr("Mute"));
        mute_chk.set_active(session.get_toggle_option("disable-audio".to_owned()));
        {
            let s = session.clone();
            mute_chk.connect_toggled(move |_| {
                s.toggle_option("disable-audio".to_owned());
            });
        }
        input_pop_box.pack_start(&mute_chk, false, false, 0);

        let clip_chk = gtk::CheckButton::with_label(&tr("Enable clipboard"));
        clip_chk.set_active(!session.get_toggle_option("disable-clipboard".to_owned()));
        {
            let s = session.clone();
            clip_chk.connect_toggled(move |_| {
                s.toggle_option("disable-clipboard".to_owned());
            });
        }
        input_pop_box.pack_start(&clip_chk, false, false, 0);
        input_pop_box.show_all();

        // ===== DIRECT TOOLBAR ACTIONS =====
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
            let ow = self.open_windows.clone();
            files_btn.connect_clicked(move |_| {
                open_file_transfer_window(pid.clone(), pw.borrow().clone(), ow.clone());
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
                    let img = gtk::Image::from_icon_name(
                        Some("view-fullscreen-symbolic"),
                        gtk::IconSize::Button,
                    );
                    btn.set_image(Some(&img));
                    btn.set_tooltip_text(Some(&tr("Fullscreen")));
                } else {
                    win.fullscreen();
                    fs.set(true);
                    let img = gtk::Image::from_icon_name(
                        Some("view-restore-symbolic"),
                        gtk::IconSize::Button,
                    );
                    btn.set_image(Some(&img));
                    btn.set_tooltip_text(Some(&tr("Exit Fullscreen")));
                }
                area.grab_focus();
            });
        }

        // ===== VIDEO RENDERING =====
        {
            let shared = handler.shared.clone();
            let vp_ref = viewport.clone();
            let cursor_ref = remote_cursor.clone();
            let orig_mode = original_size_mode.clone();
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
                        let (scale, ox, oy) = if orig_mode.get() {
                            (
                                1.0,
                                ((aw - w as f64) * 0.5).max(0.0),
                                ((ah - h as f64) * 0.5).max(0.0),
                            )
                        } else {
                            let s = (aw / w as f64).min(ah / h as f64);
                            ((s), (aw - w as f64 * s) * 0.5, (ah - h as f64 * s) * 0.5)
                        };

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
                                    cr.arc(
                                        lx,
                                        ly,
                                        4.0 / scale.max(0.25),
                                        0.0,
                                        std::f64::consts::TAU,
                                    );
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

        // ===== INPUT EVENTS =====
        {
            let s = session.clone();
            let vp_ref = viewport.clone();
            let reconcile = reconcile_stale_modifiers.clone();
            drawing_area.connect_motion_notify_event(move |_, ev| {
                reconcile(ev.state());
                let (wx, wy) = ev.position();
                if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                    let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                    s.send_mouse(MOUSE_TYPE_MOVE, rx, ry, alt, ctrl, shift, cmd);
                }
                Propagation::Stop
            });
        }
        {
            let s = session.clone();
            let vp_ref = viewport.clone();
            let reconcile = reconcile_stale_modifiers.clone();
            drawing_area.connect_button_press_event(move |area, ev| {
                area.grab_focus();
                reconcile(ev.state());
                if let Some(btn_mask) = gtk_button_to_mask(ev.button()) {
                    let (wx, wy) = ev.position();
                    if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                        let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                        s.send_mouse(
                            (btn_mask << 3) | MOUSE_TYPE_DOWN,
                            rx,
                            ry,
                            alt,
                            ctrl,
                            shift,
                            cmd,
                        );
                    }
                }
                Propagation::Stop
            });
        }
        {
            let s = session.clone();
            let vp_ref = viewport.clone();
            drawing_area.connect_button_release_event(move |_, ev| {
                if let Some(btn_mask) = gtk_button_to_mask(ev.button()) {
                    let (wx, wy) = ev.position();
                    if let Some((rx, ry)) = vp_ref.borrow().map_point(wx, wy) {
                        let (alt, ctrl, shift, cmd) = modifiers_from_state(ev.state());
                        s.send_mouse(
                            (btn_mask << 3) | MOUSE_TYPE_UP,
                            rx,
                            ry,
                            alt,
                            ctrl,
                            shift,
                            cmd,
                        );
                    }
                }
                Propagation::Stop
            });
        }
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
        {
            let s = session.clone();
            let pk = pressed_keys.clone();
            let reconcile = reconcile_stale_modifiers.clone();
            drawing_area.connect_key_press_event(move |_, ev| {
                let state = ev.state();
                reconcile(state);
                let keyval = ev.keyval().into_glib() as i32;
                let hwcode = ev.hardware_keycode() as i32;
                let locks = lock_modes_from_state(state);
                pk.borrow_mut().insert(hwcode, keyval);
                let kb_mode = s.get_keyboard_mode();
                s.handle_flutter_raw_key_event(session_id, &kb_mode, "", keyval, hwcode, locks, true);
                Propagation::Stop
            });
        }
        {
            let s = session.clone();
            let pk = pressed_keys.clone();
            drawing_area.connect_key_release_event(move |_, ev| {
                let keyval = ev.keyval().into_glib() as i32;
                let hwcode = ev.hardware_keycode() as i32;
                let locks = lock_modes_from_state(ev.state());
                pk.borrow_mut().remove(&hwcode);
                let kb_mode = s.get_keyboard_mode();
                s.handle_flutter_raw_key_event(
                    session_id, &kb_mode, "", keyval, hwcode, locks, false,
                );
                Propagation::Stop
            });
        }
        {
            let release_keys = release_all_pressed_keys.clone();
            drawing_area.connect_focus_out_event(move |_, _| {
                release_keys();
                Propagation::Proceed
            });
        }

        // ===== SESSION EVENT PUMP =====
        {
            let area = drawing_area.clone();
            let shared = handler.shared.clone();
            let win = window.clone();
            let status = status_label.clone();
            let q_lbl = quality_label.clone();
            let rec_lbl = rec_badge.clone();
            let rec_btn = record_item.clone();
            let rec_flag = is_recording.clone();
            let blk_chk = block_input_chk.clone();
            let blk_upd = block_input_updating.clone();
            let banner = banner_label.clone();
            let vp_ref = viewport.clone();
            let orig_mode = original_size_mode.clone();
            let cursor_ref = remote_cursor.clone();
            let cur_disp = current_display.clone();
            let mon_box = monitors_box.clone();
            let disp_pop = display_popover.clone();
            let t_lbl = tab_label.clone();
            let last_pw = last_password.clone();
            let act_dlg = active_dialog.clone();
            let cp = chat_panel.clone();
            let close_fn = close_this_tab.clone();
            let s = session.clone();
            let note_peer_id = peer_id.clone();
            let pid_fmt = format_id(&peer_id);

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
                            status.set_text(&format!("{pid_fmt} ({}x{})", vp.remote_w, vp.remote_h));
                        } else {
                            status.set_text(&pid_fmt);
                        }
                        area.grab_focus();
                    }
                    UiEvent::SetDisplay { x, y, w, h } => {
                        let mut vp = vp_ref.borrow_mut();
                        vp.remote_x = x;
                        vp.remote_y = y;
                        vp.remote_w = w;
                        vp.remote_h = h;
                        drop(vp);
                        if orig_mode.get() && w > 0 && h > 0 {
                            area.set_size_request(w, h);
                        }
                        status.set_text(&format!("{pid_fmt} ({w}x{h})"));
                        area.queue_draw();
                    }
                    UiEvent::SetDisplays(displays) => {
                        for child in mon_box.children() {
                            mon_box.remove(&child);
                        }
                        if displays.len() > 1 {
                            mon_box.pack_start(
                                &make_menu_section_label(&tr("Display")),
                                false,
                                false,
                                0,
                            );
                            for (i, d) in displays.iter().take(32).enumerate() {
                                let btn = make_menu_button_item(&format!(
                                    "{} {} ({}x{})",
                                    tr("Display"),
                                    i + 1,
                                    d.width,
                                    d.height
                                ));
                                let s2 = s.clone();
                                let pop = disp_pop.clone();
                                let area2 = area.clone();
                                btn.connect_clicked(move |_| {
                                    s2.switch_display(i as i32);
                                    pop.popdown();
                                    area2.grab_focus();
                                });
                                mon_box.pack_start(&btn, false, false, 0);
                            }
                            mon_box.pack_start(
                                &gtk::Separator::new(gtk::Orientation::Horizontal),
                                false,
                                false,
                                2,
                            );
                            mon_box.show_all();
                        }
                    }
                    UiEvent::SetCurrentDisplay(idx) => {
                        if idx >= 0 {
                            cur_disp.set(idx);
                        }
                    }
                    UiEvent::SetPeerInfo {
                        hostname, username, ..
                    } => {
                        super::conn_note::query_audit_guid(&s, &note_peer_id);
                        let short = if !hostname.is_empty() {
                            format!("{hostname} ({pid_fmt})")
                        } else {
                            pid_fmt.clone()
                        };
                        t_lbl.set_text(&short);
                        let title = if !hostname.is_empty() && !username.is_empty() {
                            format!("{} - {username}@{hostname} ({pid_fmt})", crate::get_app_name())
                        } else {
                            format!("{} - {short}", crate::get_app_name())
                        };
                        win.set_title(&title);
                    }
                    UiEvent::Connected => {
                        replace_active_dialog(&act_dlg, None);
                        status.set_text(&pid_fmt);
                        area.grab_focus();
                    }
                    UiEvent::QualityUpdate {
                        fps,
                        delay,
                        codec,
                        speed,
                    } => {
                        let mut parts = Vec::new();
                        if let Some(c) = codec {
                            parts.push(c);
                        }
                        if let Some(f) = fps {
                            parts.push(format!("{f} FPS"));
                        }
                        if let Some(d) = delay {
                            parts.push(format!("{d} ms"));
                        }
                        if let Some(sp) = speed {
                            if !sp.is_empty() {
                                parts.push(sp);
                            }
                        }
                        if !parts.is_empty() {
                            q_lbl.set_text(&parts.join(" · "));
                            q_lbl.show();
                        }
                    }
                    UiEvent::RecordStatus(start) => {
                        rec_flag.set(start);
                        if start {
                            rec_lbl.show();
                            rec_btn.set_label(&tr("Stop session recording"));
                        } else {
                            rec_lbl.hide();
                            rec_btn.set_label(&tr("Start session recording"));
                        }
                    }
                    UiEvent::BlockInputState(on) => {
                        blk_upd.set(true);
                        blk_chk.set_active(on);
                        blk_upd.set(false);
                    }
                    UiEvent::ScreenshotResp(msg) => {
                        if !msg.is_empty() {
                            status.set_text(&msg);
                        }
                    }
                    UiEvent::CursorPos(x, y) => {
                        *cursor_ref.borrow_mut() = Some((x, y));
                        area.queue_draw();
                    }
                    UiEvent::ChatMessage(msg) => {
                        cp.append_line(&tr("Remote"), &msg, true);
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
                                close_fn.clone(),
                            );
                        } else if msgtype.contains("2fa") {
                            banner.hide();
                            show_2fa_dialog_async(
                                &win,
                                &title,
                                s.clone(),
                                act_dlg.clone(),
                                close_fn.clone(),
                            );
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
                                tr(&title)
                            } else {
                                tr(&text)
                            };
                            status.set_text(&msg);
                            banner.set_text(&msg);
                            banner.show();
                        } else {
                            banner.hide();
                            status.set_text(&format!("{}: {}", tr(&title), tr(&text)));
                            show_error_dialog_async(
                                &win,
                                &title,
                                &text,
                                retry,
                                pid_fmt.clone(),
                                status.clone(),
                                Some(banner.clone()),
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

        drawing_area.grab_focus();
        session.reconnect(false);
    }
}
