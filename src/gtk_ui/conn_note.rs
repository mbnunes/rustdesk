use std::{rc::Rc, time::Duration};

use gtk::prelude::*;
use hbb_common::{
    config::{self, LocalConfig},
    log,
};
use serde_json::{json, Value};

use super::{
    account::{self, api_request},
    api, tr, GtkSessionHandler,
};
use crate::{ui_interface, ui_session_interface::Session};

pub(crate) const OPTION_ASK_FOR_NOTE: &str = "allow-ask-for-note";
const RETRY_SECS: &[u64] = &[1, 1, 2, 2, 3, 3];

pub(crate) fn ask_for_note_enabled() -> bool {
    LocalConfig::get_option(OPTION_ASK_FOR_NOTE) == "Y"
}

pub(crate) fn set_ask_for_note(v: bool) {
    LocalConfig::set_option(
        OPTION_ASK_FOR_NOTE.to_owned(),
        if v { "Y" } else { "N" }.to_owned(),
    );
}

/// Fetches the audit GUID of the connection that just started, so a note can
/// be attached to it when the user closes the session.
pub(crate) fn query_audit_guid(session: &Session<GtkSessionHandler>, peer_id: &str) {
    if config::is_disable_account() || !ask_for_note_enabled() {
        return;
    }
    if !session.audit_guid.lock().unwrap().is_empty() {
        return;
    }
    let url = session.get_audit_server("conn/active".to_owned());
    if url.is_empty() {
        return;
    }
    let guid_slot = session.audit_guid.clone();
    let lc = session.lc.clone();
    let initial_sid = lc.read().unwrap().session_id;
    let peer_id = peer_id.to_owned();
    std::thread::spawn(move || {
        let token = account::access_token();
        for (attempt, wait) in RETRY_SECS.iter().enumerate() {
            let sid = lc.read().unwrap().session_id;
            if sid != initial_sid {
                return;
            }
            let full = format!(
                "{url}?{}",
                api::query_string(&[
                    ("id", &peer_id),
                    ("session_id", &sid.to_string()),
                    ("conn_type", "0"),
                ])
            );
            let header = json!({
                "Content-Type": "application/json",
                "Authorization": format!("Bearer {token}"),
            })
            .to_string();
            match crate::http_request_sync(full, "GET".to_owned(), None, header) {
                Ok(raw) => {
                    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                    if v["status_code"].as_u64() != Some(200) {
                        log::debug!("Failed to query audit GUID: {}", v["status_code"]);
                        return;
                    }
                    let guid: Option<String> = v["body"]
                        .as_str()
                        .and_then(|b| serde_json::from_str(b).ok());
                    if let Some(guid) = guid.filter(|g| !g.is_empty()) {
                        *guid_slot.lock().unwrap() = guid;
                        return;
                    }
                }
                Err(err) => {
                    log::debug!("Error querying audit GUID (attempt {}): {err}", attempt + 1)
                }
            }
            if attempt + 1 < RETRY_SECS.len() {
                std::thread::sleep(Duration::from_secs(*wait));
            }
        }
    });
}

fn can_ask(session: &Session<GtkSessionHandler>) -> bool {
    ask_for_note_enabled()
        && !session.get_audit_server("conn".to_owned()).is_empty()
        && !session.audit_guid.lock().unwrap().is_empty()
        && session.last_audit_note.lock().unwrap().is_empty()
}

fn update_audit_note(guid: String, note: String) {
    let body = json!({ "guid": guid, "note": note }).to_string();
    match api_request("PUT", "/api/audit", Some(body), true) {
        Ok(r) if r.status == 200 => {}
        Ok(r) => log::warn!("Failed to update audit note: HTTP {}", r.status),
        Err(err) => log::warn!("Error updating audit note: {err}"),
    }
}

/// Before the user closes a session, offers to attach a note to its audit
/// record (the official "ask for note at end of connection"). `close` runs
/// unless the user cancels.
pub(crate) fn confirm_close(
    parent: &gtk::Window,
    session: &Session<GtkSessionHandler>,
    close: Rc<dyn Fn()>,
) {
    if !can_ask(session) {
        close();
        return;
    }
    let fixed = ui_interface::is_option_fixed(OPTION_ASK_FOR_NOTE);
    let dlg = gtk::Dialog::with_buttons(
        Some(&tr("Close")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("OK"), gtk::ResponseType::Ok),
        ],
    );
    dlg.set_default_size(380, -1);
    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(14);
    c.set_margin_end(14);
    let msg = gtk::Label::new(Some(&tr("Are you sure to close the connection?")));
    msg.set_halign(gtk::Align::Start);
    msg.set_line_wrap(true);
    c.pack_start(&msg, false, false, 0);
    let view = gtk::TextView::new();
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_size_request(-1, 120);
    let frame = gtk::Frame::new(Some(&tr("Note")));
    frame.add(&view);
    c.pack_start(&frame, true, true, 0);
    let ask = gtk::CheckButton::with_label(&tr("note-at-conn-end-tip"));
    ask.set_active(ask_for_note_enabled());
    if !fixed {
        c.pack_start(&ask, false, false, 0);
    }
    let session = session.clone();
    dlg.connect_response(move |d, resp| {
        if resp != gtk::ResponseType::Ok {
            d.close();
            return;
        }
        let note = view
            .buffer()
            .and_then(|b| b.text(&b.start_iter(), &b.end_iter(), false))
            .map(|s| s.to_string())
            .unwrap_or_default();
        if !note.is_empty() {
            *session.last_audit_note.lock().unwrap() = note.clone();
            let guid = session.audit_guid.lock().unwrap().clone();
            std::thread::spawn(move || update_audit_note(guid, note));
        }
        if !fixed {
            set_ask_for_note(ask.is_active());
        }
        d.close();
        close();
    });
    dlg.show_all();
}

/// Settings checkbox; enabling it requires a logged-in account, as in the official client.
pub(crate) fn build_option_checkbox(parent: &gtk::Window) -> gtk::CheckButton {
    let chk = gtk::CheckButton::with_label(&tr("note-at-conn-end-tip"));
    chk.set_active(ask_for_note_enabled());
    chk.set_sensitive(!ui_interface::is_option_fixed(OPTION_ASK_FOR_NOTE));
    let parent = parent.clone();
    chk.connect_toggled(move |c| {
        let v = c.is_active();
        if v && !account::is_logged_in() {
            c.set_active(false);
            let c2 = c.clone();
            account::show_login_dialog(
                &parent,
                Rc::new(move || {
                    set_ask_for_note(true);
                    c2.set_active(true);
                }),
            );
            return;
        }
        set_ask_for_note(v);
    });
    chk
}
