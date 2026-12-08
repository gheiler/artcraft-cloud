//! Updates (super admin): installed and latest versions of artcraftCloud and of every installed
//! app, one Update for all of them (the server backs up the database first) and Roll back. The
//! server does the work and checks everything against the signed registry; this page shows it
//! and polls while an update runs or the server restarts.

use artcraft_cloud_types::{AdminUpdates, AppUpdate, UpdateJob, UpdateRecord};
use leptos::prelude::*;
use wasm_bindgen::{closure::Closure, JsCast};

use crate::api;
use crate::apps_admin::{signature_label, state_label, state_title};
use crate::i18n::{t, tf};
use crate::icons::{app_icon, icon, Icon};
use crate::modal::Dialog;
use crate::ui::ui;

fn after(ms: i32, run: impl FnOnce() + 'static) {
    let callback = Closure::once_into_js(run);
    if let Some(window) = web_sys::window() {
        let _ = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms);
    }
}

fn when(seconds: Option<i64>) -> String {
    match seconds {
        Some(s) if s > 0 => {
            let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(s as f64 * 1000.0));
            String::from(
                date.to_locale_string(crate::i18n::language(), &wasm_bindgen::JsValue::UNDEFINED),
            )
        }
        _ => t("never").to_string(),
    }
}

fn confirm(message: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.confirm_with_message(message).ok())
        .unwrap_or(false)
}

fn size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// Something is running or waiting: ask again soon.
fn busy(view: &AdminUpdates) -> bool {
    view.job.as_ref().is_some_and(|j| !j.done)
        || view.server.pending.is_some()
        || view
            .server
            .status
            .as_ref()
            .is_some_and(|s| s.state == "running")
        || view
            .apps
            .iter()
            .any(|a| a.job.as_ref().is_some_and(|j| !j.done))
}

fn count(view: &AdminUpdates) -> usize {
    view.apps.iter().filter(|a| a.update.is_some()).count()
        + usize::from(view.server.update.is_some())
}

fn job_text(job: &UpdateJob) -> String {
    let detail = job.detail.clone().unwrap_or_default();
    match job.phase.as_str() {
        "backup" => t("Backing up the database…").to_string(),
        "apps" if job.action == "rollback" => t("Rolling back the apps…").to_string(),
        "apps" if job.action == "auto" => t("Applying auto-updates…").to_string(),
        "apps" => tf("Updating {app}…", &[("app", &detail)]),
        "server" => tf(
            "artcraftCloud restarts with {version} in about a minute. This page reloads when it is back.",
            &[("version", &detail)],
        ),
        "failed" => tf(
            "The update stopped: {error}",
            &[("error", job.error.as_deref().unwrap_or(""))],
        ),
        _ => match &job.error {
            Some(err) => tf("Finished with problems: {error}", &[("error", err)]),
            None if job.action == "rollback" => t("The last update was rolled back.").to_string(),
            None if job.action == "auto" => t("Auto-updates finished.").to_string(),
            None => t("The update finished.").to_string(),
        },
    }
}

#[component]
pub fn UpdatesPage() -> impl IntoView {
    let ui = ui();
    let data = RwSignal::new(None::<AdminUpdates>);
    let checking = RwSignal::new(false);
    let polling = RwSignal::new(false);
    let restore_data = RwSignal::new(false);
    // The server version this page was loaded with: a different one after a restart means reload.
    let seen_version = RwSignal::new(None::<String>);

    let adopt = move |view: AdminUpdates| {
        match seen_version.get_untracked() {
            Some(before) if before != view.server.installed => {
                ui.say(tf(
                    "artcraftCloud {version} is running.",
                    &[("version", &view.server.installed)],
                ));
                // The shell itself changed: load it again.
                if let Some(window) = web_sys::window() {
                    let _ = window.location().reload();
                }
            }
            None => seen_version.set(Some(view.server.installed.clone())),
            _ => {}
        }
        let _ = data.try_set(Some(view));
    };
    let load = move || {
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<AdminUpdates>("/api/admin/updates").await {
                Ok(view) => adopt(view),
                // While the server restarts, failing requests are expected.
                Err(err) if !data.with_untracked(|d| d.as_ref().is_some_and(busy)) => ui.say(err),
                Err(_) => {}
            }
        });
    };
    Effect::new(move |_| {
        let waiting = data.with(|d| d.as_ref().is_some_and(busy));
        if waiting && !polling.get_untracked() {
            polling.set(true);
            after(2000, move || {
                let _ = polling.try_set(false);
                if data.try_with_untracked(|_| ()).is_some() {
                    load();
                }
            });
        }
    });
    load();

    let versions_for = RwSignal::new(None::<String>);
    let install_app = move |id: String, version: Option<String>| {
        let _ = versions_for.try_set(None);
        wasm_bindgen_futures::spawn_local(async move {
            match api::json::<artcraft_cloud_types::AdminApps>(
                "POST",
                &format!("/api/admin/apps/{}/install", api::enc(&id)),
                &serde_json::json!({ "version": version }),
            )
            .await
            {
                Ok(_) => load(),
                Err(err) => ui.say(err),
            }
        });
    };
    let set_auto = move |id: String, on: bool| {
        wasm_bindgen_futures::spawn_local(async move {
            match api::json::<artcraft_cloud_types::AdminApps>(
                "PUT",
                &format!("/api/admin/apps/{}/settings", api::enc(&id)),
                &serde_json::json!({ "auto_update": on }),
            )
            .await
            {
                Ok(_) => load(),
                Err(err) => ui.say(err),
            }
        });
    };
    let roll_app = move |app: AppUpdate| {
        let previous = app.previous.clone().unwrap_or_default();
        if !confirm(&tf(
            "Roll {app} back to {version}?",
            &[("app", &app.title), ("version", &previous)],
        )) {
            return;
        }
        wasm_bindgen_futures::spawn_local(async move {
            match api::json::<artcraft_cloud_types::AdminApps>(
                "POST",
                &format!("/api/admin/apps/{}/rollback", api::enc(&app.id)),
                &serde_json::json!({}),
            )
            .await
            {
                Ok(_) => {
                    ui.say(tf(
                        "{app} is back on {version}.",
                        &[("app", &app.title), ("version", &previous)],
                    ));
                    load();
                }
                Err(err) => ui.say(err),
            }
        });
    };

    let post = move |url: &'static str, body: serde_json::Value, done: Option<String>| {
        wasm_bindgen_futures::spawn_local(async move {
            match api::json::<AdminUpdates>("POST", url, &body).await {
                Ok(view) => {
                    adopt(view);
                    if let Some(message) = done {
                        ui.say(message);
                    }
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let check = move |_| {
        checking.set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let result = api::json::<AdminUpdates>(
                "POST",
                "/api/admin/updates/check",
                &serde_json::json!({}),
            )
            .await;
            let _ = checking.try_set(false);
            match result {
                Ok(view) => {
                    ui.say(match count(&view) {
                        0 => t("Everything is up to date.").to_string(),
                        n => tf("Updates available: {count}", &[("count", &n.to_string())]),
                    });
                    adopt(view);
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let update_all = move |_| {
        let server = data.with_untracked(|d| {
            d.as_ref().and_then(|d| {
                d.server
                    .update
                    .clone()
                    .filter(|_| d.server.mode == "compose")
            })
        });
        let question = match server {
            Some(version) => tf("Update artcraftCloud to {version} and every app now? The database is backed up first, and artcraftCloud restarts by itself (about a minute).", &[("version", &version)]),
            None => t("Update every app now? The database is backed up first.").to_string(),
        };
        if confirm(&question) {
            post("/api/admin/updates/apply", serde_json::json!({}), None);
        }
    };
    let roll_back = move |_| {
        if confirm(t("Roll back the last update?")) {
            post(
                "/api/admin/updates/rollback",
                serde_json::json!({ "restore_data": restore_data.get_untracked() }),
                None,
            );
        }
    };
    let back_up = move |_| {
        post(
            "/api/admin/updates/backup",
            serde_json::json!({}),
            Some(t("Backed up.").to_string()),
        )
    };

    let hero = move || {
        data.get().map(|d| {
            let n = count(&d);
            let running = d.job.as_ref().is_some_and(|j| !j.done) || d.server.pending.is_some();
            let server_here = d.server.update.is_some() && d.server.mode == "compose";
            let job = d.job.clone();
            let last_id = d.last.as_ref().map(|r| r.id.clone());
            let host = d.server.status.clone().filter(|s| (s.state == "failed" || s.state == "reverted") && Some(&s.id) == last_id.as_ref());
            let host_alert = host.clone();
            view! {
                <section class="card settings-card update-hero" class:has-updates={n > 0}>
                    <div class="update-hero-head">
                        <span class="update-hero-icon">{icon(if n > 0 { Icon::Update } else { Icon::Shield })}</span>
                        <div class="update-hero-text">
                            <h2>{if n == 0 { t("Everything is up to date.").to_string() } else { tf("Updates available: {count}", &[("count", &n.to_string())]) }}</h2>
                            <p class="muted">{tf("Last checked: {when}", &[("when", &when(d.registry.last_fetch))])}</p>
                        </div>
                        <div class="update-hero-actions">
                            <button type="button" class="button" disabled=move || checking.get() || running on:click=check>{move || if checking.get() { t("Checking…") } else { t("Check now") }}</button>
                            <button type="button" class="button primary" disabled=n == 0 || running on:click=update_all>{icon(Icon::Update)}<span>{if server_here || d.server.update.is_none() { t("Update everything") } else { t("Update the apps") }}</span></button>
                        </div>
                    </div>
                    {job.map(|j| {
                        let bad = j.error.is_some();
                        let pending = d.server.pending.is_some();
                        let active = !j.done || (j.phase == "server" && pending);
                        // Once the host is through, its own status (below) or "finished" replaces "restarts".
                        let text = if j.phase == "server" && j.done && !pending {
                            host.is_none().then(|| t("The update finished.").to_string())
                        } else {
                            Some(job_text(&j))
                        };
                        view! {
                            {active.then(|| view! { <div class="progress indeterminate"><div class="progress-bar" style="width: 30%"></div></div> })}
                            {text.map(|text| view! { <p class="test-result" class:bad=bad class:ok=!bad && !active role="status">{text}</p> })}
                        }
                    })}
                    {d.server.pending.clone().filter(|_| d.job.is_none()).map(|v| view! {
                        <div class="progress indeterminate"><div class="progress-bar" style="width: 30%"></div></div>
                        <p class="test-result" role="status">{tf("artcraftCloud restarts with {version} in about a minute. This page reloads when it is back.", &[("version", &v)])}</p>
                    })}
                    {host_alert.map(|s| view! { <p class="test-result bad" role="alert">{tf("The last server update did not go through: {message}", &[("message", &s.message)])}</p> })}
                    <p class="muted small">{t("Only releases listed in the signed app registry are installed: apps with the publisher's signature and checksum, artcraftCloud as the official image by its digest.")}</p>
                </section>
            }
        })
    };

    let status_badge = move |update: Option<String>, latest: Option<String>, pending: bool| {
        if pending {
            view! { <span class="badge">{t("Restarting…")}</span> }.into_any()
        } else if let Some(v) = update {
            view! { <span class="badge primary">{tf("Update available: {version}", &[("version", &v)])}</span> }.into_any()
        } else if latest.is_some() {
            view! { <span class="badge ok">{t("Up to date")}</span> }.into_any()
        } else {
            view! { <span class="badge">{t("Not listed yet")}</span> }.into_any()
        }
    };
    let app_row = move |app: AppUpdate| {
        let job = app.job.clone().filter(|j| !j.done);
        let can_versions = app.in_registry || app.has_source;
        let auto_ok = can_versions;
        let id_auto = app.id.clone();
        let id_upd = app.id.clone();
        let id_ver = app.id.clone();
        let update = app.update.clone();
        let rollback = app.clone();
        view! {
            <tr>
                <td><div class="update-name">{app_icon(&app.id, "app-row-icon small")}<span>{app.title.clone()}</span></div></td>
                <td>{app.installed.clone().unwrap_or_default()}</td>
                <td>{app.latest.clone().unwrap_or_else(|| "—".into())}</td>
                <td>{match job {
                    Some(_) => view! { <span class="badge">{t("Updating…")}</span> }.into_any(),
                    None => status_badge(app.update.clone(), app.latest.clone(), false).into_any(),
                }}</td>
                <td class="update-actions-cell">
                    <div class="update-actions">
                        <label class="check" title=t("Install new allowed versions on its own. Checked when the server starts, every 6 hours, and when you press Check now.")>
                            <input type="checkbox" prop:checked=app.auto_update disabled=!auto_ok on:change=move |ev| set_auto(id_auto.clone(), event_target_checked(&ev)) />
                            <span>{t("Auto-update")}</span>
                        </label>
                        {update.map(|v| view! { <button type="button" class="button primary small" on:click=move |_| install_app(id_upd.clone(), Some(v.clone()))>{t("Update")}</button> })}
                        {can_versions.then(move || view! { <button type="button" class="button small" on:click=move |_| versions_for.set(Some(id_ver.clone()))>{t("Versions…")}</button> })}
                        {app.can_roll_back.then(move || view! { <button type="button" class="button small" on:click=move |_| roll_app(rollback.clone())>{tf("Roll back to {version}", &[("version", rollback.previous.as_deref().unwrap_or(""))])}</button> })}
                    </div>
                </td>
            </tr>
        }
    };
    let versions = move || {
        data.get().map(|d| {
            let s = d.server.clone();
            view! {
                <section class="card settings-card">
                    <h2>{t("Versions")}</h2>
                    <p class="muted">{t("Auto-update is per app and off until you turn it on. artcraftCloud itself is only updated when you press Update everything, not automatically.")}</p>
                    <div class="table-scroll">
                        <table class="update-table">
                            <thead><tr><th>{t("Name")}</th><th>{t("Installed")}</th><th>{t("Latest")}</th><th>{t("Status")}</th><th>{t("Actions")}</th></tr></thead>
                            <tbody>
                                <tr class="server-row">
                                    <td><div class="update-name"><span class="update-server-icon">{icon(Icon::Shield)}</span><span><strong>"artcraftCloud"</strong><br /><span class="muted small">{t("Server and this web interface")}</span></span></div></td>
                                    <td>{s.installed.clone()}</td>
                                    <td>{s.latest.clone().unwrap_or_else(|| "—".into())}</td>
                                    <td>{status_badge(s.update.clone(), s.latest.clone(), s.pending.is_some())}</td>
                                    <td class="update-actions-cell"><span class="muted small">{t("Use Update everything")}</span></td>
                                </tr>
                                {d.apps.into_iter().map(app_row).collect_view()}
                            </tbody>
                        </table>
                    </div>
                </section>
            }
        })
    };

    // Kubernetes and hand-made setups: the exact command, after a backup.
    let by_hand = move || {
        data.get().and_then(|d| {
            let s = d.server;
            let (version, reference) = (s.update.clone()?, s.reference.clone()?);
            (s.mode != "compose").then(|| {
                let tag = reference.split_once(':').map(|(_, t)| t.to_string()).unwrap_or_default();
                let commands = if s.mode == "kubernetes" {
                    format!("helm upgrade artcraft-cloud deploy/helm/artcraft-cloud --reuse-values --set image.tag={tag}\n# or, with the plain manifest:\nkubectl -n artcraft-cloud set image deployment/artcraft-cloud artcraft-cloud={reference}")
                } else {
                    format!("# in .env next to compose.yaml:\nARTCRAFT_IMAGE={reference}\n# then:\ndocker compose up -d artcraft-cloud")
                };
                view! {
                    <section class="card settings-card">
                        <h2>{tf("Installing artcraftCloud {version}", &[("version", &version)])}</h2>
                        <p class="muted">{if s.mode == "kubernetes" { t("This server runs on Kubernetes, so Update everything updates the apps only. Take a backup, then run one of these:") } else { t("This server was not set up with the artcraftCloud recipe, so Update everything updates the apps only. Take a backup, then run:") }}</p>
                        <pre class="command"><code>{commands}</code></pre>
                        <div><button type="button" class="button" on:click=back_up>{t("Back up now")}</button></div>
                    </section>
                }
            })
        })
    };

    let last_card = move || {
        data.get().map(|d| {
            let installed = d.server.installed.clone();
            let last: Option<UpdateRecord> = d.last.clone();
            let running = d.job.as_ref().is_some_and(|j| !j.done) || d.server.pending.is_some();
            view! {
                <section class="card settings-card">
                    <h2>{t("Last update")}</h2>
                    {match last {
                        None => view! { <p class="empty">{t("No update has been made from this page yet.")}</p> }.into_any(),
                        Some(r) => {
                            let server_back = r.server_to.as_deref() == Some(installed.as_str()) && !r.rolled_back;
                            let mut lines: Vec<String> = Vec::new();
                            if let Some(to) = &r.server_to {
                                lines.push(format!("artcraftCloud: {} → {to}", r.server_from));
                            }
                            lines.extend(r.apps.iter().map(|a| format!("{}: {} → {}", a.title, a.from.clone().unwrap_or_default(), a.to)));
                            view! {
                                <p class="muted">{tf("{when} by {who}", &[("when", &when(Some(r.at))), ("who", &r.by)])}</p>
                                <ul class="change-list">{lines.into_iter().map(|l| view! { <li>{l}</li> }).collect_view()}</ul>
                                {if r.rolled_back {
                                    view! { <p class="test-result">{t("The last update was rolled back.")}</p> }.into_any()
                                } else {
                                    view! {
                                        {server_back.then(|| view! {
                                            <label class="check">
                                                <input type="checkbox" prop:checked=move || restore_data.get() on:change=move |ev| restore_data.set(event_target_checked(&ev)) />
                                                <span>{t("Also put back the database from the backup taken before the update. Changes made since are lost.")}</span>
                                            </label>
                                        })}
                                        <div><button type="button" class="button" disabled=running on:click=roll_back>{icon(Icon::Restore)}<span>{t("Roll back")}</span></button></div>
                                    }.into_any()
                                }}
                            }.into_any()
                        }
                    }}
                </section>
            }
        })
    };

    let backups_card = move || {
        data.get().map(|d| {
            view! {
                <section class="card settings-card">
                    <div class="files-head">
                        <h2>{t("Backups")}</h2>
                        <button type="button" class="button small" on:click=back_up>{t("Back up now")}</button>
                    </div>
                    <p class="muted">{t("A copy of the database is taken before every update. The newest 5 are kept on the server, in data/backups; files people stored are not part of it, because updates do not change them.")}</p>
                    <Show when={ let empty = d.backups.is_empty(); move || !empty } fallback=|| view! { <p class="empty">{t("No backups yet.")}</p> }>
                        <ul class="change-list">
                            {d.backups.iter().map(|b| view! { <li>{when(Some(b.at))}" · artcraftCloud "{b.version.clone()}" · "{size(b.bytes)}</li> }).collect_view()}
                        </ul>
                    </Show>
                </section>
            }
        })
    };

    let versions_dialog = move || {
        let id = versions_for.get()?;
        let app = data.with(|d| d.as_ref()?.apps.iter().find(|a| a.id == id).cloned())?;
        let close = Callback::new(move |_| versions_for.set(None));
        let installed = app.installed.clone();
        let title = app.title.clone();
        Some(view! {
            <Dialog title=tf("{app} versions", &[("app", &title)]) wide=true on_close=close>
                <div class="dialog-body">
                    <div class="files-head">
                        <p class="muted">{if app.unverified { t("Versions from the connected source. Updates stay off until you turn auto-update on.") } else { t("Only versions the app registry allows can be installed. Each is checked against the registry's checksum and the publisher's signature.") }}</p>
                        {app.has_source.then(|| {
                            let id = id.clone();
                            view! { <button type="button" class="button small" on:click=move |_| {
                                let id = id.clone();
                                wasm_bindgen_futures::spawn_local(async move {
                                    match api::json::<artcraft_cloud_types::AdminApps>("POST", &format!("/api/admin/apps/{}/check", api::enc(&id)), &serde_json::json!({})).await {
                                        Ok(_) => load(),
                                        Err(err) => ui.say(err),
                                    }
                                });
                            }>{t("Check for versions")}</button> }
                        })}
                    </div>
                    <ul class="version-list">
                        {app.versions.iter().map(|v| {
                            let current = installed.as_deref() == Some(v.version.as_str());
                            let id = id.clone();
                            let version = v.version.clone();
                            view! {
                                <li class="version-row">
                                    <strong>{v.version.clone()}</strong>
                                    {v.recommended.then(|| view! { <span class="badge primary">{t("Recommended")}</span> })}
                                    {current.then(|| view! { <span class="badge">{t("Installed")}</span> })}
                                    <span class="badge" class:danger=v.status != "ok" title=state_title(&v.status)>{state_label(&v.status)}</span>
                                    <span class="muted">{v.reason.clone().unwrap_or_else(|| signature_label(&v.signed))}</span>
                                    <span class="grow"></span>
                                    {(v.installable && !current).then(|| view! {
                                        <button type="button" class="button small" on:click=move |_| install_app(id.clone(), Some(version.clone()))>{t("Install")}</button>
                                    })}
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                </div>
            </Dialog>
        })
    };

    view! {
        <section class="drive settings-page updates-page">
            <header class="toolbar"><nav class="crumbs"><span class="crumb">{t("Updates")}</span></nav></header>
            <p class="muted intro">{t("Keep artcraftCloud and its apps up to date in one step. The database is backed up first, and the last update can be rolled back.")}</p>
            <Show when=move || data.with(Option::is_some) fallback=|| view! { <div class="boot"><span class="spinner"></span></div> }>
                {hero}
                {versions}
                {by_hand}
                {last_card}
                {backups_card}
                {versions_dialog}
            </Show>
        </section>
    }
}
