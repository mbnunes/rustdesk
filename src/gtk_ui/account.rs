use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use base::config::keys;
use gtk::{gdk, gdk_pixbuf, glib, prelude::*};
use hbb_common::{
    bail,
    config::{self, LocalConfig},
    log,
    tokio::sync::oneshot,
    ResultType,
};
use serde_json::{json, Map, Value};

use super::tr;
use crate::{hbbs_http::account::OidcSession, ui_interface};

const ACCESS_TOKEN: &str = "access_token";
const USER_INFO: &str = "user_info";
const OP_PASSWORD: &str = "rustdesk";
const REQUESTING_ACCOUNT_AUTH: &str = "Requesting account auth";
const WAITING_ACCOUNT_AUTH: &str = "Waiting account auth";
const BAD_RESPONSE: &str = "Failed, bad response from server";
const VERIFICATION_CODE_LEN: usize = 6;
const AVATAR_SIZE: i32 = 40;

const OIDC_ICONS: &[(&str, &[u8])] = &[
    (
        "apple",
        include_bytes!("../../flutter/assets/auth-apple.svg"),
    ),
    (
        "auth0",
        include_bytes!("../../flutter/assets/auth-auth0.svg"),
    ),
    (
        "facebook",
        include_bytes!("../../flutter/assets/auth-facebook.svg"),
    ),
    (
        "github",
        include_bytes!("../../flutter/assets/auth-github.svg"),
    ),
    (
        "gitlab",
        include_bytes!("../../flutter/assets/auth-gitlab.svg"),
    ),
    (
        "google",
        include_bytes!("../../flutter/assets/auth-google.svg"),
    ),
    (
        "microsoft",
        include_bytes!("../../flutter/assets/auth-microsoft.svg"),
    ),
    ("okta", include_bytes!("../../flutter/assets/auth-okta.svg")),
];
const OIDC_DEFAULT_ICON: &[u8] = include_bytes!("../../flutter/assets/auth-default.svg");

thread_local! {
    static ACTIVE_LOGIN_DIALOG: RefCell<Option<gtk::Dialog>> = RefCell::new(None);
    static ACCOUNT_LISTENERS: RefCell<Vec<Rc<dyn Fn()>>> = RefCell::new(Vec::new());
}

/// Registers a callback run on the GTK thread whenever the account logs in or out.
pub(crate) fn add_account_listener(f: Rc<dyn Fn()>) {
    ACCOUNT_LISTENERS.with(|l| l.borrow_mut().push(f));
}

fn notify_account_changed() {
    let listeners = ACCOUNT_LISTENERS.with(|l| l.borrow().clone());
    for f in listeners {
        f();
    }
}

/// The server rejected the stored token: drop it locally, as the official client does on 401.
pub(crate) fn handle_unauthorized() {
    reset_local_account();
    notify_account_changed();
}

/// The stored token belongs to `old_api`; once the API server changes, drop it as the official
/// client does, or every connection keeps waiting for a key exchange an OSS hbbs never sends.
pub(crate) fn handle_api_server_changed(old_api: &str) {
    if old_api.is_empty() || old_api == ui_interface::get_api_server() || access_token().is_empty()
    {
        return;
    }
    handle_unauthorized();
}

/// Runs `work` on a plain thread (the HTTP helpers build their own runtime)
/// and hands the result to `done` on the GTK main loop.
pub(crate) fn run_in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    glib::MainContext::default().spawn_local(async move {
        if let Ok(v) = rx.await {
            done(v);
        }
    });
}

pub(crate) struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Calls `{api_server}{path}`, with the stored access token when `with_token`.
pub(crate) fn api_request(
    method: &str,
    path: &str,
    body: Option<String>,
    with_token: bool,
) -> ResultType<HttpResponse> {
    let api = ui_interface::get_api_server();
    if api.trim().is_empty() {
        bail!("No API server is configured");
    }
    let mut headers = Map::new();
    headers.insert("Content-Type".to_owned(), json!("application/json"));
    if with_token {
        headers.insert(
            "Authorization".to_owned(),
            json!(format!("Bearer {}", access_token())),
        );
    }
    let raw = crate::http_request_sync(
        format!("{api}{path}"),
        method.to_owned(),
        body,
        Value::Object(headers).to_string(),
    )?;
    let v: Value = serde_json::from_str(&raw)?;
    Ok(HttpResponse {
        status: v["status_code"].as_u64().unwrap_or(0) as u16,
        body: v["body"].as_str().unwrap_or_default().to_owned(),
    })
}

pub(crate) fn device_body() -> Value {
    json!({ "id": crate::ipc::get_id(), "uuid": ui_interface::get_uuid() })
}

pub(crate) fn access_token() -> String {
    LocalConfig::get_option(ACCESS_TOKEN)
}

pub(crate) fn is_logged_in() -> bool {
    !access_token().is_empty() && !local_user_name().is_empty()
}

fn local_user_info() -> Value {
    serde_json::from_str(&LocalConfig::get_option(USER_INFO)).unwrap_or(Value::Null)
}

fn user_field(user: &Value, key: &str) -> String {
    user[key].as_str().unwrap_or_default().trim().to_owned()
}

pub(crate) fn local_user_name() -> String {
    user_field(&local_user_info(), "name")
}

/// `Display (@name)`, or just the name when there is no distinct display name.
pub(crate) fn account_label() -> String {
    let user = local_user_info();
    let name = user_field(&user, "name");
    let display = user_field(&user, "display_name");
    if name.is_empty() || display.is_empty() || display == name {
        name
    } else {
        format!("{display} (@{name})")
    }
}

fn store_user(user: &Value) {
    let status = match user["status"].as_i64() {
        Some(0) => 0,
        Some(-1) => -1,
        _ => 1,
    };
    let info = json!({
        "name": user_field(user, "name"),
        "display_name": user_field(user, "display_name"),
        "avatar": user_field(user, "avatar"),
        "status": status,
    });
    LocalConfig::set_option(USER_INFO.to_owned(), info.to_string());
}

fn reset_local_account() {
    LocalConfig::set_option(ACCESS_TOKEN.to_owned(), String::new());
    LocalConfig::set_option(USER_INFO.to_owned(), String::new());
}

/// Re-validates the stored token against `/api/currentUser` and updates the
/// cached profile, as the official client does at startup.
pub(crate) fn refresh_current_user(on_done: impl FnOnce() + 'static) {
    if config::is_disable_account() || access_token().is_empty() {
        return;
    }
    run_in_background(
        || match api_request(
            "POST",
            "/api/currentUser",
            Some(device_body().to_string()),
            true,
        ) {
            Ok(r) if r.status == 401 || r.status == 400 => reset_local_account(),
            Ok(r) => match serde_json::from_str::<Value>(&r.body) {
                Ok(v) if v.get("error").is_none() && v["name"].is_string() => store_user(&v),
                Ok(v) => log::warn!("currentUser failed: {}", v["error"]),
                Err(err) => log::warn!("currentUser returned invalid JSON: {err}"),
            },
            Err(err) => log::warn!("currentUser request failed: {err}"),
        },
        move |_| {
            on_done();
            notify_account_changed();
        },
    );
}

fn logout() {
    if let Err(err) = api_request("POST", "/api/logout", Some(device_body().to_string()), true) {
        log::warn!("logout request failed: {err}");
    }
    reset_local_account();
}

enum LoginOutcome {
    Done,
    Verify {
        user: Value,
        secret: String,
        email_verification: bool,
    },
}

fn handle_auth_body(body: &Value, store_token: bool) -> Result<LoginOutcome, String> {
    match body["type"].as_str() {
        Some("access_token") => {
            let Some(token) = body["access_token"].as_str().filter(|t| !t.is_empty()) else {
                return Err(BAD_RESPONSE.to_owned());
            };
            if store_token {
                LocalConfig::set_option(ACCESS_TOKEN.to_owned(), token.to_owned());
            }
            if body["user"].is_object() {
                store_user(&body["user"]);
            }
            Ok(LoginOutcome::Done)
        }
        Some("email_check") => {
            let email_verification = match body["tfa_type"].as_str() {
                None | Some("") | Some("email_check") => true,
                Some("tfa_check") => false,
                Some(_) => return Err("Failed, bad tfa type from server".to_owned()),
            };
            Ok(LoginOutcome::Verify {
                user: body["user"].clone(),
                secret: body["secret"].as_str().unwrap_or_default().to_owned(),
                email_verification,
            })
        }
        _ => Err(BAD_RESPONSE.to_owned()),
    }
}

fn login_request(mut req: Map<String, Value>) -> Result<LoginOutcome, String> {
    req.insert("id".to_owned(), json!(crate::ipc::get_id()));
    req.insert("uuid".to_owned(), json!(ui_interface::get_uuid()));
    req.insert(
        "deviceInfo".to_owned(),
        serde_json::to_value(ui_interface::get_login_device_info()).unwrap_or(json!({})),
    );
    let resp = api_request(
        "POST",
        "/api/login",
        Some(Value::Object(req).to_string()),
        false,
    )
    .map_err(|e| e.to_string())?;
    let body: Value = match serde_json::from_str(&resp.body) {
        Ok(v) => v,
        Err(err) if resp.status != 200 => return Err(format!("HTTP {}: {err}", resp.status)),
        Err(err) => return Err(err.to_string()),
    };
    if let Some(err) = body["error"].as_str() {
        return Err(tr(err));
    }
    if resp.status != 200 {
        return Err(format!("HTTP {}", resp.status));
    }
    handle_auth_body(&body, true)
}

fn password_login(username: String, password: String) -> Result<LoginOutcome, String> {
    let mut req = Map::new();
    req.insert("username".to_owned(), json!(username));
    req.insert("password".to_owned(), json!(password));
    req.insert("autoLogin".to_owned(), json!(true));
    req.insert("type".to_owned(), json!("account"));
    login_request(req)
}

fn verify_code(
    username: String,
    code: String,
    secret: String,
    email_verification: bool,
) -> Result<(), String> {
    let mut req = Map::new();
    req.insert("verificationCode".to_owned(), json!(code));
    if !email_verification {
        req.insert("tfaCode".to_owned(), json!(code));
    }
    req.insert("secret".to_owned(), json!(secret));
    req.insert("username".to_owned(), json!(username));
    req.insert("autoLogin".to_owned(), json!(true));
    req.insert("type".to_owned(), json!("email_code"));
    match login_request(req)? {
        LoginOutcome::Done => Ok(()),
        LoginOutcome::Verify { .. } => Err(BAD_RESPONSE.to_owned()),
    }
}

struct OidcOption {
    name: String,
    icon: Option<String>,
}

fn query_login_options() -> ResultType<Vec<OidcOption>> {
    let resp = api_request("GET", "/api/login-options", None, false)?;
    if !(200..300).contains(&resp.status) {
        bail!("HTTP {}", resp.status);
    }
    let ops: Vec<String> = serde_json::from_str(&resp.body)?;
    for item in &ops {
        if let Some(rest) = item.strip_prefix("common-oidc/") {
            let list: Vec<Value> = serde_json::from_str(rest)?;
            return Ok(list
                .iter()
                .filter_map(|e| {
                    Some(OidcOption {
                        name: e["name"].as_str()?.to_owned(),
                        icon: e["icon"].as_str().map(str::to_owned),
                    })
                })
                .collect());
        }
    }
    Ok(ops
        .iter()
        .filter_map(|i| i.strip_prefix("oidc/"))
        .map(|name| OidcOption {
            name: name.to_owned(),
            icon: None,
        })
        .collect())
}

fn oidc_branding(op: &str) -> (String, String) {
    let lower = op.to_lowercase();
    match lower.as_str() {
        "azure" => ("Microsoft".to_owned(), "microsoft".to_owned()),
        "github" => ("GitHub".to_owned(), lower),
        "gitlab" => ("GitLab".to_owned(), lower),
        _ => {
            let mut chars = op.chars();
            let label = match chars.next() {
                Some(c) => c.to_uppercase().chain(chars).collect(),
                None => String::new(),
            };
            (label, lower)
        }
    }
}

fn pixbuf_from_bytes(bytes: &[u8], size: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    loader.set_size(size, size);
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

fn oidc_icon(icon_key: &str, custom_svg: Option<&str>) -> Option<gtk::Image> {
    let bytes = match custom_svg {
        Some(svg) => svg.as_bytes(),
        None => OIDC_ICONS
            .iter()
            .find(|(k, _)| *k == icon_key)
            .map(|(_, b)| *b)
            .unwrap_or(OIDC_DEFAULT_ICON),
    };
    pixbuf_from_bytes(bytes, 20).map(|p| gtk::Image::from_pixbuf(Some(&p)))
}

pub(crate) fn error_label() -> gtk::Label {
    let lbl = gtk::Label::new(None);
    lbl.set_halign(gtk::Align::Start);
    lbl.set_line_wrap(true);
    lbl.set_selectable(true);
    lbl.style_context().add_class("rd-status-error");
    lbl.set_no_show_all(true);
    lbl
}

pub(crate) fn set_error(lbl: &gtk::Label, msg: &str) {
    lbl.set_text(msg);
    lbl.set_visible(!msg.is_empty());
}

pub(crate) fn open_url(parent: &gtk::Window, url: &str) {
    if let Err(err) = gtk::show_uri_on_window(Some(parent), url, 0) {
        log::warn!("Failed to open the OIDC authentication URL: {err}");
    }
}

struct LoginState {
    dialog: gtk::Dialog,
    on_login: Rc<dyn Fn()>,
    // "" when idle, OP_PASSWORD for username/password, otherwise the OIDC op.
    busy_op: RefCell<String>,
    attempt: Cell<u64>,
    closed: Cell<bool>,
    controls: RefCell<Vec<gtk::Widget>>,
    oidc_status: gtk::Label,
    oidc_url_box: gtk::Box,
    oidc_url: gtk::Label,
    oidc_error: gtk::Label,
}

impl LoginState {
    fn set_busy(&self, op: &str) {
        *self.busy_op.borrow_mut() = op.to_owned();
        let idle = op.is_empty();
        for w in self.controls.borrow().iter() {
            w.set_sensitive(idle);
        }
    }

    fn is_busy(&self) -> bool {
        !self.busy_op.borrow().is_empty()
    }

    fn finish(&self) {
        self.dialog.close();
        (self.on_login)();
        notify_account_changed();
    }
}

/// Opens the account login dialog, or raises the one already open.
pub(crate) fn show_login_dialog(parent: &gtk::Window, on_login: Rc<dyn Fn()>) {
    if let Some(dlg) = ACTIVE_LOGIN_DIALOG.with(|d| d.borrow().clone()) {
        dlg.present();
        return;
    }
    let hide_password_login =
        ui_interface::get_builtin_option(keys::OPTION_HIDE_ACCOUNT_PASSWORD_LOGIN) == "Y";

    let dlg = gtk::Dialog::with_buttons(
        Some(&tr("Login")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&tr("Cancel"), gtk::ResponseType::Cancel)],
    );
    dlg.set_default_size(420, -1);
    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(16);
    c.set_margin_end(16);

    let oidc_status = gtk::Label::new(None);
    oidc_status.set_line_wrap(true);
    oidc_status.set_no_show_all(true);
    let oidc_url_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    oidc_url_box.set_no_show_all(true);
    let oidc_url = gtk::Label::new(None);
    oidc_url.set_selectable(true);
    oidc_url.set_line_wrap(true);
    oidc_url.set_line_wrap_mode(gtk::pango::WrapMode::Char);

    let state = Rc::new(LoginState {
        dialog: dlg.clone(),
        on_login,
        busy_op: RefCell::new(String::new()),
        attempt: Cell::new(0),
        closed: Cell::new(false),
        controls: RefCell::new(Vec::new()),
        oidc_status: oidc_status.clone(),
        oidc_url_box: oidc_url_box.clone(),
        oidc_url: oidc_url.clone(),
        oidc_error: error_label(),
    });

    if !hide_password_login {
        build_password_form(&c, &state);
    }

    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    c.pack_start(&options_box, false, false, 0);

    let fallback = gtk::Label::new(Some(&tr(
        "Browser didn't open? Use the url below to sign in.",
    )));
    fallback.set_line_wrap(true);
    let url_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let copy_btn = gtk::Button::with_label(&tr("Copy to clipboard"));
    {
        let url = oidc_url.clone();
        copy_btn.connect_clicked(move |_| {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&url.text());
        });
    }
    url_actions.pack_end(&copy_btn, false, false, 0);
    oidc_url_box.pack_start(&fallback, false, false, 0);
    oidc_url_box.pack_start(&oidc_url, false, false, 0);
    oidc_url_box.pack_start(&url_actions, false, false, 0);
    c.pack_start(&oidc_status, false, false, 0);
    c.pack_start(&oidc_url_box, false, false, 0);
    c.pack_start(&state.oidc_error, false, false, 0);

    fetch_login_options(&options_box, &state, hide_password_login);

    dlg.connect_response(|d, _| d.close());
    {
        let state = state.clone();
        dlg.connect_destroy(move |_| {
            ACTIVE_LOGIN_DIALOG.with(|d| d.borrow_mut().take());
            state.closed.set(true);
            state.attempt.set(state.attempt.get().wrapping_add(1));
            let op = state.busy_op.borrow().clone();
            if !op.is_empty() && op != OP_PASSWORD {
                run_in_background(OidcSession::auth_cancel, |_| {});
            }
        });
    }
    ACTIVE_LOGIN_DIALOG.with(|d| *d.borrow_mut() = Some(dlg.clone()));
    dlg.show_all();
}

fn build_password_form(c: &gtk::Box, state: &Rc<LoginState>) {
    let username = gtk::Entry::new();
    username.set_placeholder_text(Some(&tr("Username")));
    username.set_text(&local_user_name());
    let user_err = error_label();
    let password = gtk::Entry::new();
    password.set_placeholder_text(Some(&tr("Password")));
    password.set_visibility(false);
    password.set_input_purpose(gtk::InputPurpose::Password);
    let pass_err = error_label();
    let spinner = gtk::Spinner::new();
    spinner.set_no_show_all(true);
    let login_btn = gtk::Button::with_label(&tr("Login"));
    login_btn.style_context().add_class("rd-primary-btn");

    c.pack_start(&username, false, false, 0);
    c.pack_start(&user_err, false, false, 0);
    c.pack_start(&password, false, false, 0);
    c.pack_start(&pass_err, false, false, 0);
    c.pack_start(&spinner, false, false, 0);
    c.pack_start(&login_btn, false, false, 4);
    state.controls.borrow_mut().extend([
        username.clone().upcast::<gtk::Widget>(),
        password.clone().upcast(),
        login_btn.clone().upcast(),
    ]);
    {
        let e = user_err.clone();
        username.connect_changed(move |_| set_error(&e, ""));
        let e = pass_err.clone();
        password.connect_changed(move |_| set_error(&e, ""));
    }

    let on_login: Rc<dyn Fn()> = {
        let state = state.clone();
        let (username, password) = (username.clone(), password.clone());
        let (user_err, pass_err) = (user_err.clone(), pass_err.clone());
        Rc::new(move || {
            if state.is_busy() {
                return;
            }
            let name = username.text().to_string();
            let pass = password.text().to_string();
            if name.is_empty() {
                set_error(&user_err, &tr("Username missed"));
                return;
            }
            if pass.is_empty() {
                set_error(&pass_err, &tr("Password missed"));
                return;
            }
            state.set_busy(OP_PASSWORD);
            spinner.show();
            spinner.start();
            let state = state.clone();
            let spinner = spinner.clone();
            let pass_err = pass_err.clone();
            let verify_name = name.clone();
            run_in_background(
                move || password_login(name, pass),
                move |res| {
                    spinner.stop();
                    spinner.hide();
                    state.set_busy("");
                    if state.closed.get() {
                        return;
                    }
                    match res {
                        Ok(LoginOutcome::Done) => state.finish(),
                        Ok(LoginOutcome::Verify {
                            user,
                            secret,
                            email_verification,
                        }) => {
                            let name = match user_field(&user, "name") {
                                n if n.is_empty() => verify_name,
                                n => n,
                            };
                            let state_c = state.clone();
                            show_verification_dialog(
                                state.dialog.upcast_ref(),
                                name,
                                user_field(&user, "email"),
                                secret,
                                email_verification,
                                Rc::new(move || state_c.finish()),
                            );
                        }
                        Err(err) => set_error(&pass_err, &err),
                    }
                },
            );
        })
    };
    {
        let f = on_login.clone();
        login_btn.connect_clicked(move |_| f());
    }
    {
        let f = on_login.clone();
        password.connect_activate(move |_| f());
    }
    username.connect_activate(move |_| on_login());
}

fn fetch_login_options(options_box: &gtk::Box, state: &Rc<LoginState>, hide_password_login: bool) {
    for child in options_box.children() {
        options_box.remove(&child);
    }
    let spinner = gtk::Spinner::new();
    spinner.start();
    options_box.pack_start(&spinner, false, false, 0);
    options_box.show_all();

    let options_box = options_box.clone();
    let state = state.clone();
    run_in_background(query_login_options, move |res| {
        if state.closed.get() {
            return;
        }
        for child in options_box.children() {
            options_box.remove(&child);
        }
        match res {
            Err(err) => {
                log::warn!("queryOidcLoginOptions failed: {err}");
                let tip = gtk::Label::new(Some(&tr("network_error_tip")));
                tip.set_line_wrap(true);
                let retry = gtk::Button::with_label(&tr("Retry"));
                let detail = error_label();
                set_error(&detail, &err.to_string());
                {
                    let (ob, st) = (options_box.clone(), state.clone());
                    retry.connect_clicked(move |_| {
                        fetch_login_options(&ob, &st, hide_password_login)
                    });
                }
                options_box.pack_start(&tip, false, false, 0);
                options_box.pack_start(&retry, false, false, 0);
                options_box.pack_start(&detail, false, false, 0);
            }
            Ok(ops) if ops.is_empty() => {
                if hide_password_login {
                    let lbl =
                        gtk::Label::new(Some(&tr("username-login-disabled-oidc-unavailable")));
                    lbl.set_line_wrap(true);
                    options_box.pack_start(&lbl, false, false, 0);
                }
            }
            Ok(ops) => {
                if !hide_password_login {
                    options_box.pack_start(&gtk::Label::new(Some(&tr("or"))), false, false, 4);
                }
                for op in ops {
                    let btn = build_oidc_button(&op, &state);
                    state.controls.borrow_mut().push(btn.clone().upcast());
                    btn.set_sensitive(!state.is_busy());
                    options_box.pack_start(&btn, false, false, 0);
                }
            }
        }
        options_box.show_all();
    });
}

fn build_oidc_button(op: &OidcOption, state: &Rc<LoginState>) -> gtk::Button {
    let (label, icon_key) = oidc_branding(&op.name);
    let btn = gtk::Button::with_label(&tr(&format!("Continue with {{{label}}}")));
    if let Some(img) = oidc_icon(&icon_key, op.icon.as_deref()) {
        btn.set_image(Some(&img));
        btn.set_always_show_image(true);
    }
    let op = op.name.clone();
    let state = state.clone();
    btn.connect_clicked(move |_| start_oidc(&state, op.clone()));
    btn
}

fn start_oidc(state: &Rc<LoginState>, op: String) {
    if state.is_busy() {
        return;
    }
    state.set_busy(&op);
    let attempt = state.attempt.get().wrapping_add(1);
    state.attempt.set(attempt);
    set_error(&state.oidc_error, "");
    state.oidc_url.set_text("");
    state.oidc_url_box.hide();
    state.oidc_status.set_text(&tr(WAITING_ACCOUNT_AUTH));
    state.oidc_status.show();

    let api = ui_interface::get_api_server();
    let (id, uuid) = (crate::ipc::get_id(), ui_interface::get_uuid());
    let state = state.clone();
    run_in_background(
        move || {
            OidcSession::auth_cancel();
            OidcSession::account_auth(api, op, id, uuid, true);
        },
        move |_| {
            if state.closed.get() || state.attempt.get() != attempt {
                return;
            }
            poll_oidc(&state, attempt);
            glib::timeout_add_local(Duration::from_secs(1), move || {
                if poll_oidc(&state, attempt) {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        },
    );
}

/// Returns whether polling should continue.
fn poll_oidc(state: &Rc<LoginState>, attempt: u64) -> bool {
    if state.closed.get() || state.attempt.get() != attempt {
        return false;
    }
    let res = OidcSession::get_result();
    if let Some(body) = res.auth_body {
        state.set_busy("");
        // The access token and profile are already stored by OidcSession.
        let outcome = serde_json::to_value(&body)
            .map_err(|e| e.to_string())
            .and_then(|v| handle_auth_body(&v, false));
        let parent = state.dialog.transient_for();
        state.finish();
        match outcome {
            Ok(LoginOutcome::Verify {
                user,
                secret,
                email_verification,
            }) => {
                if let Some(parent) = parent {
                    let on_login = state.on_login.clone();
                    show_verification_dialog(
                        &parent,
                        user_field(&user, "name"),
                        user_field(&user, "email"),
                        secret,
                        email_verification,
                        on_login,
                    );
                }
            }
            Ok(LoginOutcome::Done) => {}
            Err(err) => log::warn!("Failed to parse the OIDC login body: {err}"),
        }
        return false;
    }
    let url = res.url.unwrap_or_default();
    let status = if res.state_msg == REQUESTING_ACCOUNT_AUTH && url.is_empty() {
        WAITING_ACCOUNT_AUTH.to_owned()
    } else {
        res.state_msg
    };
    if !res.failed_msg.is_empty() {
        state.oidc_status.hide();
        state.oidc_url_box.hide();
        set_error(&state.oidc_error, &tr(&res.failed_msg));
        state.set_busy("");
        return false;
    }
    state.oidc_status.set_text(&tr(&status));
    if !url.is_empty() && state.oidc_url.text() != url {
        state.oidc_url.set_text(&url);
        state.oidc_url_box.show_all();
        open_url(state.dialog.upcast_ref(), &url);
    }
    true
}

fn show_verification_dialog(
    parent: &gtk::Window,
    username: String,
    email: String,
    secret: String,
    email_verification: bool,
    on_success: Rc<dyn Fn()>,
) {
    let dlg = gtk::Dialog::with_buttons(
        Some(&tr("Verification code")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&tr("Cancel"), gtk::ResponseType::Cancel),
            (&tr("Verify"), gtk::ResponseType::Ok),
        ],
    );
    dlg.set_default_size(320, -1);
    dlg.set_default_response(gtk::ResponseType::Ok);
    dlg.set_response_sensitive(gtk::ResponseType::Ok, false);
    let c = dlg.content_area();
    c.set_spacing(8);
    c.set_margin_top(12);
    c.set_margin_bottom(12);
    c.set_margin_start(16);
    c.set_margin_end(16);

    if email_verification && !email.is_empty() {
        let email_entry = gtk::Entry::new();
        email_entry.set_text(&email);
        email_entry.set_editable(false);
        c.pack_start(&gtk::Label::new(Some(&tr("Email"))), false, false, 0);
        c.pack_start(&email_entry, false, false, 0);
    }
    let code = gtk::Entry::new();
    code.set_max_length(VERIFICATION_CODE_LEN as i32);
    code.set_activates_default(true);
    code.set_placeholder_text(Some(&if email_verification {
        tr("Verification code")
    } else {
        tr("2FA code")
    }));
    if !email_verification {
        code.set_input_purpose(gtk::InputPurpose::Digits);
    }
    let err = error_label();
    let spinner = gtk::Spinner::new();
    spinner.set_no_show_all(true);
    c.pack_start(&code, false, false, 0);
    c.pack_start(&err, false, false, 0);
    c.pack_start(&spinner, false, false, 0);

    let is_ready = move |text: &str| {
        text.chars().count() == VERIFICATION_CODE_LEN
            && (email_verification || text.chars().all(|c| c.is_ascii_digit()))
    };
    let busy = Rc::new(Cell::new(false));
    let submit: Rc<dyn Fn()> = {
        let (dlg, code, err, spinner, busy) = (
            dlg.clone(),
            code.clone(),
            err.clone(),
            spinner.clone(),
            busy.clone(),
        );
        Rc::new(move || {
            let text = code.text().to_string();
            if busy.get() || !is_ready(&text) {
                return;
            }
            busy.set(true);
            spinner.show();
            spinner.start();
            dlg.set_response_sensitive(gtk::ResponseType::Ok, false);
            let (dlg, code, err, spinner, busy) = (
                dlg.clone(),
                code.clone(),
                err.clone(),
                spinner.clone(),
                busy.clone(),
            );
            let on_success = on_success.clone();
            let (username, secret) = (username.clone(), secret.clone());
            run_in_background(
                move || verify_code(username, text, secret, email_verification),
                move |res| {
                    busy.set(false);
                    spinner.stop();
                    spinner.hide();
                    match res {
                        Ok(()) => {
                            dlg.close();
                            on_success();
                            notify_account_changed();
                        }
                        Err(e) => {
                            set_error(&err, &e);
                            dlg.set_response_sensitive(
                                gtk::ResponseType::Ok,
                                is_ready(&code.text()),
                            );
                        }
                    }
                },
            );
        })
    };
    {
        let (dlg, err, submit, busy) = (dlg.clone(), err.clone(), submit.clone(), busy.clone());
        code.connect_changed(move |e| {
            set_error(&err, "");
            let ready = is_ready(&e.text());
            dlg.set_response_sensitive(gtk::ResponseType::Ok, ready && !busy.get());
            if ready {
                submit();
            }
        });
    }
    dlg.connect_response(move |d, resp| {
        if resp == gtk::ResponseType::Ok {
            submit();
        } else {
            d.close();
        }
    });
    dlg.show_all();
}

fn show_logout_confirm(parent: &gtk::Window, on_logout: Rc<dyn Fn()>) {
    let dlg = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        &tr("logout_tip"),
    );
    dlg.add_button(&tr("Cancel"), gtk::ResponseType::Cancel);
    dlg.add_button(&tr("OK"), gtk::ResponseType::Ok);
    dlg.set_default_response(gtk::ResponseType::Ok);
    dlg.connect_response(move |d, resp| {
        d.close();
        if resp == gtk::ResponseType::Ok {
            on_logout();
        }
    });
    dlg.show_all();
}

fn load_avatar(image: &gtk::Image, avatar: String) {
    image.hide();
    if avatar.is_empty() {
        return;
    }
    let url = ui_interface::resolve_avatar_url(avatar);
    let image = image.clone();
    run_in_background(
        move || -> ResultType<Vec<u8>> {
            if let Some(data) = url.strip_prefix("data:") {
                let (_, b64) = data.split_once(";base64,").unwrap_or(("", ""));
                return Ok(crate::decode64(b64)?);
            }
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("unsupported avatar URL");
            }
            let client = crate::hbbs_http::create_http_client_with_url(&url);
            Ok(client
                .get(&url)
                .send()?
                .error_for_status()?
                .bytes()?
                .to_vec())
        },
        move |res| match res {
            Ok(bytes) => {
                if let Some(p) = pixbuf_from_bytes(&bytes, AVATAR_SIZE) {
                    image.set_from_pixbuf(Some(&p));
                    image.show();
                }
            }
            Err(err) => log::debug!("Failed to load avatar: {err}"),
        },
    );
}

pub(crate) fn build_account_tab(parent: &gtk::Window) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    let heading = gtk::Label::new(Some(&tr("Account")));
    heading.set_halign(gtk::Align::Start);
    heading.style_context().add_class("rd-section-title");
    vbox.pack_start(&heading, false, false, 0);

    let action_btn = gtk::Button::new();
    action_btn.set_halign(gtk::Align::Start);
    vbox.pack_start(&action_btn, false, false, 0);

    let info = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    info.style_context().add_class("rd-card");
    info.set_no_show_all(true);
    let avatar = gtk::Image::new();
    avatar.set_no_show_all(true);
    let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let display = gtk::Label::new(None);
    display.set_halign(gtk::Align::Start);
    display.style_context().add_class("rd-title");
    let handle = gtk::Label::new(None);
    handle.set_halign(gtk::Align::Start);
    handle.set_selectable(true);
    handle.style_context().add_class("rd-section-title");
    names.pack_start(&display, false, false, 0);
    names.pack_start(&handle, false, false, 0);
    info.pack_start(&avatar, false, false, 0);
    info.pack_start(&names, true, true, 0);
    vbox.pack_start(&info, false, false, 0);
    vbox.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        4,
    );
    vbox.pack_start(
        &super::conn_note::build_option_checkbox(parent),
        false,
        false,
        0,
    );

    let refresh: Rc<dyn Fn()> = {
        let (btn, info, avatar, display, handle, names) = (
            action_btn.clone(),
            info.clone(),
            avatar.clone(),
            display.clone(),
            handle.clone(),
            names.clone(),
        );
        Rc::new(move || {
            btn.set_sensitive(true);
            if is_logged_in() {
                btn.set_label(&format!("{} ({})", tr("Logout"), account_label()));
                let user = local_user_info();
                let name = user_field(&user, "name");
                let disp = user_field(&user, "display_name");
                display.set_text(if disp.is_empty() { &name } else { &disp });
                handle.set_text(&format!("@{name}"));
                load_avatar(&avatar, user_field(&user, "avatar"));
                names.show_all();
                info.show();
            } else {
                btn.set_label(&tr("Login"));
                info.hide();
            }
        })
    };
    refresh();
    {
        let refresh = refresh.clone();
        let parent = parent.clone();
        action_btn.connect_clicked(move |btn| {
            if is_logged_in() {
                let (btn, refresh) = (btn.clone(), refresh.clone());
                show_logout_confirm(
                    &parent,
                    Rc::new(move || {
                        btn.set_sensitive(false);
                        btn.set_label(&tr("Waiting"));
                        let refresh = refresh.clone();
                        run_in_background(logout, move |_| {
                            refresh();
                            notify_account_changed();
                        });
                    }),
                );
            } else {
                show_login_dialog(&parent, refresh.clone());
            }
        });
    }
    scroll.add(&vbox);
    scroll
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_branding_matches_official_labels() {
        assert_eq!(
            oidc_branding("azure"),
            ("Microsoft".into(), "microsoft".into())
        );
        assert_eq!(oidc_branding("github"), ("GitHub".into(), "github".into()));
        assert_eq!(
            oidc_branding("keycloak"),
            ("Keycloak".into(), "keycloak".into())
        );
    }

    #[test]
    fn auth_body_email_and_tfa_checks_request_verification() {
        let email = json!({"type": "email_check", "secret": "s", "user": {"name": "a"}});
        assert!(matches!(
            handle_auth_body(&email, false),
            Ok(LoginOutcome::Verify {
                email_verification: true,
                ..
            })
        ));
        let tfa = json!({"type": "email_check", "tfa_type": "tfa_check", "secret": "s"});
        assert!(matches!(
            handle_auth_body(&tfa, false),
            Ok(LoginOutcome::Verify {
                email_verification: false,
                ..
            })
        ));
        assert!(handle_auth_body(&json!({"type": "nope"}), false).is_err());
    }
}
