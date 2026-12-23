use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use base::{fs as base_fs, message_proto::*};
use gtk::{
    glib::{self, Propagation},
    prelude::*,
};
use hbb_common::rendezvous_proto::ConnType;

use super::{
    format_id, is_non_blocking_status_msgtype, replace_active_dialog, show_2fa_dialog_async,
    show_error_dialog_async, show_insecure_connection_dialog_async, show_password_dialog_async, tr,
    zeroize_secret, GtkSessionHandler, UiEvent,
};
use crate::{client::FileManager, ui_session_interface::Session};

/// Defense-in-depth validator ensuring an entry name from a remote listing or user folder name
/// stays strictly within the target directory (rejects `.`, `..`, path separators, and NUL).
pub(crate) fn is_safe_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

pub(crate) fn format_size(bytes: u64) -> String {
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

pub(crate) fn join_remote_path(dir: &str, name: &str, is_windows: bool) -> String {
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

pub(crate) fn parent_remote_path(dir: &str, is_windows: bool) -> String {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_windows {
        let stripped = trimmed.trim_end_matches(['\\', '/']);
        if stripped.len() == 2 && stripped.ends_with(':') {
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

    for (col_idx, title, expand) in [
        (0, tr("Type"), false),
        (1, tr("Name"), true),
        (2, tr("Size"), false),
    ] {
        let col = gtk::TreeViewColumn::new();
        col.set_title(&title);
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

pub(crate) fn open_file_transfer_window(
    peer_id: String,
    password: Option<String>,
    open_windows: Rc<Cell<usize>>,
) {
    let peer_id = peer_id.trim().replace(' ', "");
    if peer_id.is_empty() {
        return;
    }

    let pid_fmt = format_id(&peer_id);
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("{} - {pid_fmt}", tr("Transfer file")));
    window.set_default_size(1000, 640);

    open_windows.set(open_windows.get() + 1);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_margin_top(10);
    root.set_margin_bottom(10);
    root.set_margin_start(10);
    root.set_margin_end(10);

    let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let status_label = gtk::Label::new(Some(&format!("{} {pid_fmt}...", tr("Connecting"))));
    status_label.set_halign(gtk::Align::Start);
    let hidden_check = gtk::CheckButton::with_label(&tr("Show Hidden Files"));
    let close_btn = gtk::Button::with_label(&tr("Disconnect"));
    top_bar.pack_start(&status_label, true, true, 0);
    top_bar.pack_start(&hidden_check, false, false, 0);
    top_bar.pack_start(&close_btn, false, false, 0);
    root.pack_start(&top_bar, false, false, 0);

    let panes = gtk::Box::new(gtk::Orientation::Horizontal, 8);

    // Local pane
    let local_frame = gtk::Frame::new(Some(&tr("Local Computer")));
    let local_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    local_box.set_margin_top(6);
    local_box.set_margin_bottom(6);
    local_box.set_margin_start(6);
    local_box.set_margin_end(6);

    let local_nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let local_home_btn = gtk::Button::with_label(&tr("Home"));
    let local_up_btn = gtk::Button::with_label("↑");
    let local_path_entry = gtk::Entry::new();
    let local_refresh_btn = gtk::Button::with_label(&tr("Refresh"));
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
    let local_mkdir_btn = gtk::Button::with_label(&tr("Create Folder"));
    let local_del_btn = gtk::Button::with_label(&tr("Delete"));
    let send_btn = gtk::Button::with_label(&format!("{} ->", tr("Send")));
    send_btn.style_context().add_class("rd-primary-btn");
    local_actions.pack_start(&local_mkdir_btn, false, false, 0);
    local_actions.pack_start(&local_del_btn, false, false, 0);
    local_actions.pack_end(&send_btn, false, false, 0);
    local_box.pack_start(&local_actions, false, false, 0);

    local_frame.add(&local_box);

    // Remote pane
    let remote_frame = gtk::Frame::new(Some(&tr("Remote Computer")));
    let remote_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    remote_box.set_margin_top(6);
    remote_box.set_margin_bottom(6);
    remote_box.set_margin_start(6);
    remote_box.set_margin_end(6);

    let remote_nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let remote_home_btn = gtk::Button::with_label(&tr("Home"));
    let remote_up_btn = gtk::Button::with_label("↑");
    let remote_path_entry = gtk::Entry::new();
    let remote_refresh_btn = gtk::Button::with_label(&tr("Refresh"));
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
    let recv_btn = gtk::Button::with_label(&format!("<- {}", tr("Receive")));
    recv_btn.style_context().add_class("rd-primary-btn");
    let remote_mkdir_btn = gtk::Button::with_label(&tr("Create Folder"));
    let remote_del_btn = gtk::Button::with_label(&tr("Delete"));
    remote_actions.pack_start(&recv_btn, false, false, 0);
    remote_actions.pack_end(&remote_del_btn, false, false, 0);
    remote_actions.pack_end(&remote_mkdir_btn, false, false, 0);
    remote_box.pack_start(&remote_actions, false, false, 0);

    remote_frame.add(&remote_box);

    panes.pack_start(&local_frame, true, true, 0);
    panes.pack_start(&remote_frame, true, true, 0);
    root.pack_start(&panes, true, true, 0);

    let transfer_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let transfer_label = gtk::Label::new(Some(&tr("Ready")));
    transfer_label.set_halign(gtk::Align::Start);
    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_show_text(true);
    let cancel_job_btn = gtk::Button::with_label(&tr("Cancel"));
    cancel_job_btn.set_sensitive(false);
    transfer_row.pack_start(&transfer_label, true, true, 0);
    transfer_row.pack_start(&progress_bar, false, false, 0);
    transfer_row.pack_start(&cancel_job_btn, false, false, 0);
    root.pack_start(&transfer_row, false, false, 0);

    window.add(&root);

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
                    t_lbl.set_text(&format!("{}: {err}", tr("Error")));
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

    load_local_dir(base_fs::get_home_as_string());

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
                if is_dir && is_safe_entry_name(&name) {
                    let next = PathBuf::from(dir_ref.borrow().as_str()).join(name);
                    f(next.to_string_lossy().into_owned());
                }
            }
        });
    }

    {
        let f = load_remote_dir.clone();
        remote_home_btn.connect_clicked(move |_| f(String::new()));
    }
    {
        let f = load_remote_dir.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        remote_up_btn.connect_clicked(move |_| {
            f(parent_remote_path(&rdir.borrow(), is_win.get()));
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
                    f(join_remote_path(&rdir.borrow(), &name, is_win.get()));
                }
            }
        });
    }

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
            let Some((name, _)) = selected_tree_item(&lview) else {
                return;
            };
            let remote_base = rdir.borrow().clone();
            if remote_base.trim().is_empty() {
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
            t_lbl.set_text(&format!("{} {name}...", tr("Send")));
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
            let Some((name, _)) = selected_tree_item(&rview) else {
                return;
            };
            if !is_safe_entry_name(&name) {
                t_lbl.set_text(&format!("{}: unsafe file name rejected", tr("Error")));
                return;
            }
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
            t_lbl.set_text(&format!("{} {name}...", tr("Receive")));
            s.send_files(job_id, 0, src, dst, 0, hidden.is_active(), true);
        });
    }

    {
        let s = session.clone();
        let active_job = active_job_id.clone();
        let t_lbl = transfer_label.clone();
        cancel_job_btn.connect_clicked(move |btn| {
            if let Some(job_id) = active_job.take() {
                s.cancel_job(job_id);
                t_lbl.set_text(&tr("Canceled"));
                btn.set_sensitive(false);
            }
        });
    }

    // Local New Folder
    {
        let win = window.clone();
        let ldir = local_dir.clone();
        let lf = load_local_dir.clone();
        let t_lbl = transfer_label.clone();
        local_mkdir_btn.connect_clicked(move |_| {
            let dlg = gtk::Dialog::with_buttons(
                Some(&tr("Create Folder")),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    (&tr("Cancel"), gtk::ResponseType::Cancel),
                    (&tr("OK"), gtk::ResponseType::Ok),
                ],
            );
            dlg.set_default_response(gtk::ResponseType::Ok);
            let entry = gtk::Entry::new();
            entry.set_activates_default(true);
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
                    if !is_safe_entry_name(&name) {
                        t_lbl2.set_text(&format!("{}: invalid folder name", tr("Error")));
                    } else {
                        let full = PathBuf::from(ldir2.borrow().as_str()).join(name);
                        match std::fs::create_dir(&full) {
                            Ok(()) => lf2(ldir2.borrow().clone()),
                            Err(err) => t_lbl2.set_text(&format!("{}: {err}", tr("Error"))),
                        }
                    }
                }
                d.close();
            });
            dlg.show_all();
            entry.grab_focus();
        });
    }

    // Remote New Folder
    {
        let win = window.clone();
        let rdir = remote_dir.clone();
        let is_win = remote_is_windows.clone();
        let s = session.clone();
        remote_mkdir_btn.connect_clicked(move |_| {
            let dlg = gtk::Dialog::with_buttons(
                Some(&tr("Create Folder")),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    (&tr("Cancel"), gtk::ResponseType::Cancel),
                    (&tr("OK"), gtk::ResponseType::Ok),
                ],
            );
            dlg.set_default_response(gtk::ResponseType::Ok);
            let entry = gtk::Entry::new();
            entry.set_activates_default(true);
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

    // Local Delete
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
            if !is_safe_entry_name(&name) {
                t_lbl.set_text(&format!("{}: invalid item name", tr("Error")));
                return;
            }
            let full = PathBuf::from(ldir.borrow().as_str()).join(&name);
            let dlg = gtk::Dialog::with_buttons(
                Some(&tr("Delete")),
                Some(&win),
                gtk::DialogFlags::DESTROY_WITH_PARENT,
                &[
                    (&tr("Cancel"), gtk::ResponseType::Cancel),
                    (&tr("Delete"), gtk::ResponseType::Ok),
                ],
            );
            let c = dlg.content_area();
            c.set_margin_top(10);
            c.set_margin_bottom(10);
            c.set_margin_start(12);
            c.set_margin_end(12);
            let lbl = gtk::Label::new(Some(&format!("{} '{name}'?", tr("Delete"))));
            c.pack_start(&lbl, false, false, 0);
            let ldir2 = ldir.clone();
            let lf2 = lf.clone();
            let t_lbl2 = t_lbl.clone();
            dlg.connect_response(move |d, resp| {
                if resp == gtk::ResponseType::Ok {
                    // Never follow symlinks into remove_dir_all; unlink symlinks directly.
                    let is_symlink = std::fs::symlink_metadata(&full)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false);
                    let res = if is_dir && !is_symlink {
                        std::fs::remove_dir_all(&full)
                    } else {
                        std::fs::remove_file(&full)
                    };
                    match res {
                        Ok(()) => lf2(ldir2.borrow().clone()),
                        Err(err) => t_lbl2.set_text(&format!("{}: {err}", tr("Error"))),
                    }
                }
                d.close();
            });
            dlg.show_all();
        });
    }

    // Remote Delete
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

    {
        let win = window.clone();
        let s = session.clone();
        close_btn.connect_clicked(move |_| {
            s.close();
            win.close();
        });
    }

    let close_win_fn: Rc<dyn Fn()> = {
        let win = window.clone();
        Rc::new(move || win.close())
    };

    // Session events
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
        let pid_label = pid_fmt.clone();

        rx.attach(None, move |ev| {
            match ev {
                UiEvent::Connected | UiEvent::FirstFrameReady => {
                    replace_active_dialog(&act_dlg, None);
                    status.set_text(&format!("{} - {pid_label}", tr("Connected")));
                    rf(rdir.borrow().clone());
                }
                UiEvent::SetPeerInfo {
                    hostname,
                    username,
                    platform,
                } => {
                    is_win.set(platform.eq_ignore_ascii_case("windows"));
                    let title = if !hostname.is_empty() && !username.is_empty() {
                        format!("{} - {username}@{hostname} ({pid_label})", tr("Transfer file"))
                    } else if !hostname.is_empty() {
                        format!("{} - {hostname} ({pid_label})", tr("Transfer file"))
                    } else {
                        format!("{} - {pid_label}", tr("Transfer file"))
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
                } => {
                    let total = totals.borrow().get(&id).copied().unwrap_or(0);
                    if total > 0 {
                        let frac = (finished_size / total as f64).clamp(0.0, 1.0);
                        p_bar.set_fraction(frac);
                        p_bar.set_text(Some(&format!("{:.0}%", frac * 100.0)));
                    }
                    t_lbl.set_text(&format!(
                        "{} ({}/s)",
                        format_size(finished_size.max(0.0) as u64),
                        format_size(speed.max(0.0) as u64)
                    ));
                }
                UiEvent::JobDone { id } => {
                    totals.borrow_mut().remove(&id);
                    if active_job.get() == Some(id) {
                        active_job.set(None);
                        cancel_btn.set_sensitive(false);
                    }
                    p_bar.set_fraction(1.0);
                    p_bar.set_text(Some("100%"));
                    t_lbl.set_text(&tr("Finished"));
                    lf(ldir.borrow().clone());
                    rf(rdir.borrow().clone());
                }
                UiEvent::JobError { id, err } => {
                    totals.borrow_mut().remove(&id);
                    if active_job.get() == Some(id) {
                        active_job.set(None);
                        cancel_btn.set_sensitive(false);
                    }
                    t_lbl.set_text(&format!("{}: {err}", tr("Error")));
                }
                UiEvent::OverrideConfirm {
                    id,
                    file_num,
                    to,
                    is_upload,
                } => {
                    let dlg = gtk::Dialog::with_buttons(
                        Some(&tr("Override")),
                        Some(&win),
                        gtk::DialogFlags::DESTROY_WITH_PARENT,
                        &[
                            (&tr("Skip"), gtk::ResponseType::Cancel),
                            (&tr("Override"), gtk::ResponseType::Ok),
                        ],
                    );
                    let c = dlg.content_area();
                    c.set_spacing(8);
                    c.set_margin_top(12);
                    c.set_margin_bottom(12);
                    c.set_margin_start(12);
                    c.set_margin_end(12);
                    let lbl = gtk::Label::new(Some(&format!("{}\n{to}", tr("Override"))));
                    lbl.set_line_wrap(true);
                    let remember = gtk::CheckButton::with_label(&tr("Do this for all conflicts"));
                    c.pack_start(&lbl, false, false, 0);
                    c.pack_start(&remember, false, false, 0);
                    replace_active_dialog(&act_dlg, Some(dlg.clone()));
                    let s2 = s.clone();
                    let act_ref = act_dlg.clone();
                    // d.close() emits a second response (DeleteEvent); without this guard it would skip the file.
                    let answered = Cell::new(false);
                    dlg.connect_response(move |d, resp| {
                        if answered.replace(true) {
                            return;
                        }
                        s2.set_confirm_override_file(
                            id,
                            file_num,
                            resp == gtk::ResponseType::Ok,
                            remember.is_active(),
                            is_upload,
                        );
                        act_ref.borrow_mut().take();
                        d.close();
                    });
                    dlg.show_all();
                }
                UiEvent::DeleteConfirm { id, file_num, name } => {
                    let dlg = gtk::Dialog::with_buttons(
                        Some(&tr("Delete")),
                        Some(&win),
                        gtk::DialogFlags::DESTROY_WITH_PARENT,
                        &[
                            (&tr("Cancel"), gtk::ResponseType::Cancel),
                            (&tr("Delete"), gtk::ResponseType::Ok),
                        ],
                    );
                    let c = dlg.content_area();
                    c.set_margin_top(12);
                    c.set_margin_bottom(12);
                    c.set_margin_start(12);
                    c.set_margin_end(12);
                    let lbl = gtk::Label::new(Some(&format!("{}\n{name}", tr("Delete"))));
                    lbl.set_line_wrap(true);
                    c.pack_start(&lbl, false, false, 0);
                    replace_active_dialog(&act_dlg, Some(dlg.clone()));
                    let s2 = s.clone();
                    let act_ref = act_dlg.clone();
                    // d.close() emits a second response (DeleteEvent); without this guard it would cancel the job.
                    let answered = Cell::new(false);
                    dlg.connect_response(move |d, resp| {
                        if answered.replace(true) {
                            return;
                        }
                        if resp == gtk::ResponseType::Ok {
                            s2.confirm_delete_files(id, file_num);
                        } else {
                            s2.cancel_job(id);
                        }
                        act_ref.borrow_mut().take();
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
                            close_win_fn.clone(),
                        );
                    } else if msgtype.contains("2fa") {
                        show_2fa_dialog_async(
                            &win,
                            &title,
                            s.clone(),
                            act_dlg.clone(),
                            close_win_fn.clone(),
                        );
                    } else if msgtype.contains("insecure-connection") {
                        show_insecure_connection_dialog_async(
                            &win,
                            &title,
                            &text,
                            s.clone(),
                            act_dlg.clone(),
                        );
                    } else if is_non_blocking_status_msgtype(&msgtype) {
                        status.set_text(&if text.is_empty() { tr(&title) } else { tr(&text) });
                    } else {
                        status.set_text(&format!("{}: {}", tr(&title), tr(&text)));
                        show_error_dialog_async(
                            &win,
                            &title,
                            &text,
                            retry,
                            pid_label.clone(),
                            status.clone(),
                            None,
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

    {
        let s = session.clone();
        let count = open_windows.clone();
        let act_dlg = active_dialog.clone();
        let pw_ref = last_password.clone();
        window.connect_delete_event(move |_, _| {
            replace_active_dialog(&act_dlg, None);
            zeroize_secret(&mut pw_ref.borrow_mut());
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
