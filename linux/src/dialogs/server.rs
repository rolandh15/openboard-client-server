//! Serve this board, or connect to another board's server: the dialog for the three command line
//! verbs the client–server layer is built from — `serve`, `connect` and `sync`.
//!
//! The serve half runs inside this process (the core keeps one per process in a registry), the
//! client half keeps its config and cursors in the store's connector state, so both survive a
//! restart. The tick in `main.rs` syncs on its own every five minutes when auto-sync is on.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::{glib, prelude::*};
use gtk4 as gtk;
use openboard_core::server::{self, DEFAULT_BIND, ServeOptions};
use openboard_core::sync::{self, Report};

use crate::l10n::tr;
use crate::{A, ui};

/// One line about what a sync round did, for the dialog and the tick in `main.rs` alike.
pub(crate) fn report_line(report: &Report) -> String {
    let mut line = tr!("pushed {0} · pulled {1} · applied {2}", report.pushed, report.pulled, report.applied);
    for (count, word) in [
        (report.older, tr!("older")),
        (report.skipped, tr!("skipped")),
        (report.refused, tr!("refused")),
        (report.renumbered, tr!("renumbered")),
    ] {
        if count > 0 {
            line.push_str(&tr!(" · {0} {1}", count, word));
        }
    }
    line
}

/// What the two entries of the connect half hold across redraws, and whether the serve token is
/// shown in full. A redraw rebuilds every widget, so the typing lives here instead.
#[derive(Default)]
struct Drafts {
    url: String,
    token: String,
    revealed: bool,
}

pub(super) fn show(app: &A) {
    let (window, body) = super::modal(app, tr!("Server"), 620);
    let rows = ui::vbox(10);
    body.append(
        &gtk::ScrolledWindow::builder()
            .child(&rows)
            .propagate_natural_height(true)
            .max_content_height(540)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build(),
    );
    let drafts = Rc::new(RefCell::new(Drafts::default()));
    render(app, &rows, &drafts, None);
    // A round may already be in flight (the tick's auto-sync, or a sync from before the dialog
    // closed): watch it so the dialog picks up its report instead of freezing on "Syncing…".
    if app.syncing.get() {
        watch(app, &rows, &drafts);
    }
    window.present();
}

/// Rebuilds the whole dialog from what the store and the registry say now. `note` is what the
/// action just before this one did; without it, the last report or error shows instead.
fn render(app: &A, rows: &gtk::Box, drafts: &Rc<RefCell<Drafts>>, note: Option<String>) {
    ui::clear(rows);
    let app = app.clone();
    let rows = rows.clone();
    let drafts = drafts.clone();
    // Every redraw captures the app and the rows afresh, so the closures below only clone these.
    let (app, rows, drafts) = (app, rows, drafts);

    let Ok(info) = server::info(&app.store) else {
        rows.append(&ui::lbl(tr!("Couldn't read the server settings."), "dim"));
        return;
    };
    let running = info["running"].as_bool().unwrap_or(false);
    let bind = info["bind"].as_str().unwrap_or(DEFAULT_BIND).to_string();
    let token = info["token"].as_str().unwrap_or_default().to_string();

    // ——— Serving ———
    rows.append(&ui::lbl(tr!("Serving"), "strong"));
    let bind_entry = gtk::Entry::builder().text(bind.clone()).placeholder_text(DEFAULT_BIND).build();
    rows.append(&super::field(tr!("Listen on"), &bind_entry));

    let shown = if drafts.borrow().revealed || token.chars().count() <= 4 {
        token.clone()
    } else {
        let head: String = token.chars().take(4).collect();
        format!("{head}…")
    };
    let token_label = ui::lbl(&shown, "dim small");
    token_label.set_selectable(true);
    let token_row = ui::hbox(6);
    token_row.append(&token_label);
    token_row.append(&ui::spacer());
    token_row.append(&ui::text_button(if drafts.borrow().revealed { tr!("Hide") } else { tr!("Show") }, "pill", {
        let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
        move || {
            let next = !drafts.borrow().revealed;
            drafts.borrow_mut().revealed = next;
            render(&app, &rows, &drafts, None);
        }
    }));
    let clipboard = app.win.clipboard();
    let copied = token.clone();
    token_row.append(&ui::text_button(tr!("Copy"), "pill", move || clipboard.set_text(&copied)));
    token_row.append(&ui::text_button(tr!("New token"), "pill", {
        let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
        move || {
            server::regenerate_token(app.store.path());
            drafts.borrow_mut().revealed = true;
            render(&app, &rows, &drafts, None);
        }
    }));
    rows.append(&token_row);
    if running {
        rows.append(&ui::lbl(tr!("A running server keeps the token it started with until it restarts."), "dim small"));
    }

    let status = if running {
        let addr = info["addr"].as_str().unwrap_or_default();
        let health = if info["health"]["ok"].as_bool().unwrap_or(false) {
            match info["health"]["feed"].as_i64() {
                Some(feed) => tr!("healthy · feed {0}", feed),
                None => tr!("healthy").to_string(),
            }
        } else {
            tr!("listening, not answering yet").to_string()
        };
        tr!("Serving on http://{0} · {1}", addr, health)
    } else {
        tr!("Not serving.").to_string()
    };
    rows.append(&ui::lbl(&status, "dim small"));

    let port = bind.rsplit_once(':').map(|(_, port)| port).unwrap_or("4242");
    if bind.starts_with("0.0.0.0") || bind.starts_with("::") || bind.starts_with('*') {
        rows.append(&ui::wrapped(
            &tr!(
                "Listening on every interface, so other devices reach port {0} through the firewall \
                 (for ufw: sudo ufw allow {0}/tcp).",
                port,
                port
            ),
            "dim small",
            62,
        ));
    }

    let actions = ui::hbox(8);
    actions.set_halign(gtk::Align::End);
    if running {
        actions.append(&ui::text_button(tr!("Stop"), "pill", {
            let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
            move || {
                server::server_stop();
                render(&app, &rows, &drafts, None);
            }
        }));
    } else {
        actions.append(&ui::text_button(tr!("Start serving"), "pill primary", {
            let (app, rows, drafts, bind_entry) = (app.clone(), rows.clone(), drafts.clone(), bind_entry.clone());
            move || {
                let bind = bind_entry.text().trim().to_string();
                let bind = if bind.is_empty() { DEFAULT_BIND.to_string() } else { bind };
                if let Err(error) = server::save_bind(&app.store, &bind) {
                    app.error(&error.to_string());
                    return;
                }
                app.store.set_actor("server");
                let token = server::resolve_token(app.store.path(), None);
                if let Err(error) = server::serve_bg(&app.store, ServeOptions { bind, token }) {
                    app.error(&format!("openboard serve: {error}"));
                }
                render(&app, &rows, &drafts, None);
            }
        }));
    }
    rows.append(&actions);
    rows.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    // ——— Connected server ———
    rows.append(&ui::lbl(tr!("Connected server"), "strong"));
    let status = sync::status(&app.store).ok();
    let connected = status.as_ref().is_some_and(|status| status["connected"].as_bool().unwrap_or(false));

    let saved_url = status.as_ref().and_then(|status| status["url"].as_str()).unwrap_or_default().to_string();
    let url_entry = gtk::Entry::builder()
        .text(if drafts.borrow().url.is_empty() { saved_url } else { drafts.borrow().url.clone() })
        .placeholder_text("http://192.168.0.5:4242")
        .build();
    url_entry.connect_changed({
        let drafts = drafts.clone();
        move |entry| drafts.borrow_mut().url = entry.text().to_string()
    });
    rows.append(&super::field(tr!("Server URL"), &url_entry));

    let token_entry = gtk::Entry::builder()
        .text(drafts.borrow().token.clone())
        .visibility(false)
        .placeholder_text(tr!("Token, if the server has one"))
        .build();
    token_entry.connect_changed({
        let drafts = drafts.clone();
        move |entry| drafts.borrow_mut().token = entry.text().to_string()
    });
    rows.append(&super::field(tr!("Token"), &token_entry));

    if let Some(status) = &status {
        let device = status["device"].as_str().unwrap_or("unknown device");
        let push = status["push"].as_i64().unwrap_or(0);
        let pull = status["pull"].as_i64().unwrap_or(0);
        let health = if status["server"]["ok"].as_bool().unwrap_or(false) {
            tr!("server healthy")
        } else {
            tr!("server not answering")
        };
        let masked = status["token"].as_str().unwrap_or_default();
        rows.append(&ui::wrapped(
            &tr!(
                "Connected as {0} · {1} · pushed at {2} · pulled at {3} · token {4}",
                device,
                health,
                push,
                pull,
                masked
            ),
            "dim small",
            62,
        ));
    }

    let sync_row = ui::hbox(8);
    let syncing = app.syncing.get();
    let sync_button = ui::text_button(if syncing { tr!("Syncing…") } else { tr!("Sync now") }, "pill", {
        let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
        move || {
            app.sync_now();
            watch(&app, &rows, &drafts);
            render(&app, &rows, &drafts, None);
        }
    });
    sync_button.set_sensitive(!syncing);
    sync_row.append(&sync_button);
    if connected {
        sync_row.append(&ui::text_button(tr!("Disconnect"), "pill", {
            let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
            move || {
                app.store.set_actor("sync");
                match sync::disconnect(&app.store) {
                    Ok(()) => render(
                        &app,
                        &rows,
                        &drafts,
                        Some(tr!("Disconnected. This board's own items stay.").to_string()),
                    ),
                    Err(error) => app.error(&error.to_string()),
                }
            }
        }));
    }
    rows.append(&sync_row);

    let auto = gtk::CheckButton::with_label(tr!("Sync automatically every five minutes"));
    auto.set_active(app.st.borrow().auto_sync);
    let a = app.clone();
    auto.connect_toggled(move |auto| {
        a.st.borrow_mut().auto_sync = auto.is_active();
        a.save_settings();
    });
    rows.append(&auto);

    let note = note.or_else(|| app.sync_error.borrow().clone()).or_else(|| app.sync_report.borrow().clone());
    if let Some(note) = note {
        rows.append(&ui::lbl(&note, "dim small"));
    }

    // ——— Connect ———
    let connect_row = ui::hbox(8);
    connect_row.set_halign(gtk::Align::End);
    connect_row.append(&ui::text_button(if connected { tr!("Reconnect") } else { tr!("Connect") }, "pill primary", {
        let (app, rows, drafts, url_entry, token_entry) =
            (app.clone(), rows.clone(), drafts.clone(), url_entry.clone(), token_entry.clone());
        move || {
            let url = url_entry.text().trim().to_string();
            if url.is_empty() {
                app.error(tr!("A server URL is required."));
                return;
            }
            let token = token_entry.text().trim().to_string();
            let token = if token.is_empty() { None } else { Some(token) };
            app.store.set_actor("sync");
            match sync::connect(&app.store, &url, token) {
                Ok(answer) => {
                    let mut note = tr!("Connected.").to_string();
                    if answer["bootstrapped"].as_bool().unwrap_or(false) {
                        note.push_str(tr!(" This board was empty, so it filled from the server."));
                    }
                    if answer["reconnected"].as_bool().unwrap_or(false) {
                        note.push_str(tr!(" Welcome back."));
                    }
                    render(&app, &rows, &drafts, Some(note));
                }
                Err(error) => app.error(&error.to_string()),
            }
        }
    }));
    rows.append(&connect_row);
}

/// Redraws once a second while a sync round runs in the background, so the dialog shows its
/// progress and picks up the report when the round ends.
fn watch(app: &A, rows: &gtk::Box, drafts: &Rc<RefCell<Drafts>>) {
    let (app, rows, drafts) = (app.clone(), rows.clone(), drafts.clone());
    glib::timeout_add_seconds_local(1, move || {
        render(&app, &rows, &drafts, None);
        if app.syncing.get() { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
    });
}
