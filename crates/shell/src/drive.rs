//! The drive: folders, files, shares and the trash.

use crate::i18n::{t, tf};
use artcraft_cloud_types::{AppStatus, FileEntry, Share, TrashEntry};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;
use crate::catalog::{app_by_id, app_for_name, catalog};
use crate::dropzone;
use crate::editor::{file_name, parent_folder, Launch, SaveKind};
use crate::files::{files, size_label};
use crate::icons::{app_icon, icon, Icon};
use crate::route::Route;
use crate::transfer;
use crate::ui::{ui, Modal};

/// Which app a file belongs to for its icon and the filter. LightCraft backups are zips with a
/// recognisable name; their content is checked when they are opened.
pub fn app_of_name(name: &str) -> Option<&'static str> {
    if let Some(app) = app_for_name(name) {
        return Some(app.id);
    }
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".zip") && lower.contains("lightcraft")).then_some("lightcraft")
}

#[component]
pub fn Drive() -> impl IntoView {
    let ui = ui();
    let entries = RwSignal::new(Vec::<FileEntry>::new());
    let shares_in = RwSignal::new(Vec::<Share>::new());
    let shares_out = RwSignal::new(Vec::<Share>::new());
    let trash = RwSignal::new(Vec::<TrashEntry>::new());
    let public_needs_password = RwSignal::new(false);
    let public_permission = RwSignal::new(String::from("edit"));
    let busy = RwSignal::new(false);
    let filter = RwSignal::new(None::<String>);
    // A folder picker is a file input with the `webkitdirectory` attribute, which the view macro
    // has no name for.
    let folder_input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(input) = folder_input.get() {
            let _ = input.set_attribute("webkitdirectory", "");
        }
    });

    // The selection belongs to one folder: leaving it, or a row that went away, drops it.
    let state = files();
    Effect::new(move |previous: Option<Route>| {
        let current = ui.route.get();
        if previous.is_some_and(|p| p != current) {
            state.clear_selection();
        }
        current
    });
    Effect::new(move |_| {
        let present: std::collections::BTreeSet<String> =
            entries.with(|list| list.iter().map(|e| e.path.clone()).collect());
        state
            .selected
            .update(|set| set.retain(|p| present.contains(p)));
    });

    Effect::new(move |_| {
        ui.tick.get();
        let current = ui.route.get();
        crate::storage::current().track();
        if current.is_doc() {
            return;
        }
        wasm_bindgen_futures::spawn_local(async move {
            let _ = busy.try_set(true);
            let result = load(
                current,
                entries,
                shares_in,
                shares_out,
                trash,
                public_needs_password,
                public_permission,
            )
            .await;
            if let Err(err) = result {
                ui.say(err);
            }
            let _ = busy.try_set(false);
        });
    });

    view! {
        <div class="drive">
            <header class="toolbar">
                <Crumbs />
                <div class="tools">
                    <crate::storage::StoragePicker />
                    <Show when=move || busy.get()><span class="spinner" aria-label=t("Loading")></span></Show>
                    <Show when=move || matches!(ui.route.get(), Route::Files(_))>
                        <NewMenu />
                        <label class="button">
                            {icon(Icon::Upload)}<span>{t("Upload")}</span>
                            <input type="file" class="hidden" multiple on:change=move |ev| {
                                let input = event_target::<web_sys::HtmlInputElement>(&ev);
                                let Some(list) = input.files() else { return };
                                if let Route::Files(folder) = ui.route.get_untracked() {
                                    dropzone::upload_picked_files(list, folder);
                                }
                                input.set_value("");
                            } />
                        </label>
                        <label class="button">
                            {icon(Icon::Folder)}<span>{t("Upload folder")}</span>
                            <input type="file" class="hidden" multiple node_ref=folder_input on:change=move |ev| {
                                let input = event_target::<web_sys::HtmlInputElement>(&ev);
                                let Some(list) = input.files() else { return };
                                if let Route::Files(folder) = ui.route.get_untracked() {
                                    dropzone::upload_picked_folder(list, folder);
                                }
                                input.set_value("");
                            } />
                        </label>
                        <button type="button" class="button" on:click=move |_| {
                            if let Route::Files(dir) = ui.route.get_untracked() {
                                ui.open_modal(Modal::NewFolder { dir });
                            }
                        }>{icon(Icon::FolderPlus)}<span>{t("New folder")}</span></button>
                        <button type="button" class="button" on:click=move |_| ui.go(Route::Connect)>
                            {icon(Icon::Computer)}<span>{t("Connect to your computer")}</span>
                        </button>
                    </Show>
                </div>
            </header>
            <Show when=move || ui.route.with(|r| r.lists_my_files() || matches!(r, Route::Trash))>
                <crate::storage::StorageMeter inline=true />
            </Show>
            <Show when=move || public_needs_password.try_get().unwrap_or(false)>
                <PublicUnlock />
            </Show>
            <Show when=move || matches!(ui.route.get(), Route::Shared)>
                <ShareLists incoming=shares_in outgoing=shares_out />
            </Show>
            <Show when=move || matches!(ui.route.get(), Route::Trash)>
                <TrashList rows=trash />
            </Show>
            <Show when=move || matches!(ui.route.get(), Route::Files(_) | Route::Share(_, _) | Route::Public(_) | Route::Recent | Route::Starred) && !public_needs_password.try_get().unwrap_or(true)>
                <section class="card files">
                    <div class="files-head">
                        <h2>{move || match ui.route.get() {
                            Route::Files(_) => t("Files"),
                            Route::Recent => t("Recent"),
                            Route::Starred => t("Starred"),
                            _ => t("Shared files"),
                        }}</h2>
                        <Filters entries=entries filter=filter />
                    </div>
                    <Show when=move || ui.route.with(Route::lists_my_files)>
                        <BulkBar entries=entries />
                    </Show>
                    <FileTable entries=entries permission=public_permission filter=filter />
                </section>
            </Show>
        </div>
    }
}

#[component]
fn Crumbs() -> impl IntoView {
    let ui = ui();
    move || {
        let route = ui.route.get();
        let (root, root_route, folder, share) = match &route {
            Route::Files(folder) => (
                t("My files"),
                Route::Files(String::new()),
                folder.clone(),
                None,
            ),
            Route::Share(id, folder) => (t("Shared"), Route::Shared, folder.clone(), Some(*id)),
            Route::Shared => (t("Shared"), Route::Shared, String::new(), None),
            Route::Recent => (t("Recent"), Route::Recent, String::new(), None),
            Route::Starred => (t("Starred"), Route::Starred, String::new(), None),
            Route::Trash => (t("Trash"), Route::Trash, String::new(), None),
            Route::People => (t("People"), Route::People, String::new(), None),
            Route::Storages => (t("Storages"), Route::Storages, String::new(), None),
            Route::Settings => (t("Settings"), Route::Settings, String::new(), None),
            Route::Public(_) => (t("Shared link"), route.clone(), String::new(), None),
            _ => (
                t("My files"),
                Route::Files(String::new()),
                String::new(),
                None,
            ),
        };
        let mut parts = Vec::new();
        let mut acc = String::new();
        if let Some(id) = share {
            parts.push((t("Share").to_string(), Route::Share(id, String::new())));
        }
        for segment in folder.split('/').filter(|s| !s.is_empty()) {
            acc = if acc.is_empty() {
                segment.to_string()
            } else {
                format!("{acc}/{segment}")
            };
            let target = match share {
                Some(id) => Route::Share(id, acc.clone()),
                None => Route::Files(acc.clone()),
            };
            parts.push((segment.to_string(), target));
        }
        view! {
            <nav class="crumbs" aria-label=t("Folder")>
                <button type="button" class="crumb" on:click=move |_| ui.go(root_route.clone())>{root}</button>
                {parts.into_iter().map(|(label, target)| view! {
                    <span class="sep">{icon(Icon::Chevron)}</span>
                    <button type="button" class="crumb" on:click=move |_| ui.go(target.clone())>{label}</button>
                }).collect_view()}
            </nav>
        }
    }
}

/// The installed apps that create files on the drive: they have the host bridge (so not
/// MailCraft or a standalone app), and they are ready.
pub fn new_file_apps(apps: &[AppStatus]) -> Vec<AppStatus> {
    apps.iter().filter(|app| app.bridge).cloned().collect()
}

/// "+ New": a menu of the file types the installed apps create. Picking one starts a new
/// document in the folder on screen, as the old app cards did.
#[component]
fn NewMenu() -> impl IntoView {
    let ui = ui();
    let open = RwSignal::new(false);
    let items = move || new_file_apps(&ui.apps.get());
    view! {
        <div class="new-menu-wrap">
            <button type="button" class="button primary new-button" aria-haspopup="menu"
                aria-expanded=move || open.get().to_string()
                on:click=move |ev| { ev.stop_propagation(); open.update(|o| *o = !*o); }>
                {icon(Icon::Plus)}<span>{t("New")}</span>
            </button>
            {move || open.get().then(|| view! {
                <div class="menu-scrim" on:click=move |_| open.set(false)></div>
                <div class="row-menu new-menu" role="menu" aria-label=t("New document")
                    on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Escape" { open.set(false); }>
                    <div class="new-menu-title" aria-hidden="true">{t("New document")}</div>
                    <For each=items key=|app| (app.id.clone(), app.installed) let(app)>
                        <button type="button" class="menu-item new-menu-item" role="menuitem" disabled=!app.installed
                            title=if !app.installed { tf("{app} is still downloading", &[("app", &app.title)]) } else { tf("New {app} document", &[("app", &app.title)]) }
                            on:click={
                                let id = app.id.clone();
                                move |_| {
                                    let Route::Files(folder) = ui.route.get_untracked() else { return };
                                    ui.from_drive.set(true);
                                    ui.go(Route::New { app: id.clone(), folder });
                                }
                            }>
                            {app_icon(&app.id, "new-menu-icon")}
                            <span class="new-menu-name">{app.title.clone()}</span>
                            {app.unverified.then(|| view! { <span class="badge danger">{t("Unverified")}</span> })}
                            {(!app.installed).then(|| view! { <span class="muted">{t("Downloading…")}</span> })}
                        </button>
                    </For>
                </div>
            })}
        </div>
    }
}

/// Filter chips: all files, or the files of one app (only apps with files here are offered).
#[component]
fn Filters(entries: RwSignal<Vec<FileEntry>>, filter: RwSignal<Option<String>>) -> impl IntoView {
    let present = move || {
        let ids: Vec<&'static str> = entries.with(|list| {
            let mut ids: Vec<&'static str> = list
                .iter()
                .filter(|e| !e.is_dir)
                .filter_map(|e| app_of_name(&e.name))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        });
        catalog()
            .iter()
            .filter(|app| ids.contains(&app.id))
            .map(|app| (app.id, app.title))
            .collect::<Vec<_>>()
    };
    view! {
        <div class="chips" role="group" aria-label=t("Filter by app")>
            <button type="button" class="chip" class:on=move || filter.get().is_none() on:click=move |_| filter.set(None)>{t("All")}</button>
            {move || present().into_iter().map(|(id, title)| view! {
                <button type="button" class="chip" class:on=move || filter.get().as_deref() == Some(id)
                    title=title aria-label=title aria-pressed=move || (filter.get().as_deref() == Some(id)).to_string()
                    on:click=move |_| filter.set(if filter.get_untracked().as_deref() == Some(id) { None } else { Some(id.to_string()) })>
                    {app_icon(id, "chip-icon")}<span class="chip-label">{title}</span>
                </button>
            }).collect_view()}
        </div>
    }
}

#[allow(clippy::too_many_arguments)]
async fn load(
    route: Route,
    entries: RwSignal<Vec<FileEntry>>,
    shares_in: RwSignal<Vec<Share>>,
    shares_out: RwSignal<Vec<Share>>,
    trash: RwSignal<Vec<TrashEntry>>,
    needs_password: RwSignal<bool>,
    permission: RwSignal<String>,
) -> Result<(), String> {
    let ui = ui();
    if !matches!(route, Route::Public(_)) {
        if let Ok(list) = api::apps().await {
            crate::catalog::adopt(ui, list);
        }
    }
    match route {
        Route::Files(path) => {
            let listing = api::list_dir(&path, crate::storage::current().get_untracked()).await?;
            let _ = files()
                .starred
                .try_set(listing.starred.into_iter().collect());
            let _ = entries.try_set(sorted(listing.entries));
            let _ = permission.try_set("edit".into());
            let _ = needs_password.try_set(false);
        }
        Route::Share(id, path) => {
            let listing = api::get_json::<artcraft_cloud_types::DirListing>(&format!(
                "/api/shares/{id}/list?path={}",
                api::enc(&path)
            ))
            .await?;
            let _ = entries.try_set(sorted(listing.entries));
            let _ = permission.try_set("edit".into());
            let _ = needs_password.try_set(false);
        }
        Route::Public(token) => {
            #[derive(serde::Deserialize)]
            struct View {
                needs_password: bool,
                permission: String,
                listing: Option<artcraft_cloud_types::DirListing>,
                expired: bool,
                name: String,
                is_dir: Option<bool>,
            }
            let view: View = api::get_json(&format!("/api/public/{token}")).await?;
            if view.expired {
                return Err(t("This link has expired.").into());
            }
            let _ = needs_password.try_set(view.needs_password);
            let _ = permission.try_set(view.permission);
            let mut list = view
                .listing
                .map(|listing| listing.entries)
                .unwrap_or_default();
            if list.is_empty()
                && !view.needs_password
                && view.is_dir != Some(true)
                && !view.name.is_empty()
            {
                list.push(FileEntry {
                    name: view.name.clone(),
                    path: String::new(),
                    is_dir: false,
                    size: 0,
                    etag: String::new(),
                    modified: 0,
                    rev: 0,
                    storage_id: 0,
                    storage_name: None,
                });
            }
            let _ = entries.try_set(list);
        }
        Route::Recent | Route::Starred => {
            let list = if route == Route::Recent {
                api::recent().await?
            } else {
                api::starred().await?
            };
            // The stars of the whole drive, so every row shows its own.
            let stars = if route == Route::Recent {
                api::starred()
                    .await
                    .map(|l| l.into_iter().map(|e| e.path).collect())
                    .unwrap_or_default()
            } else {
                list.iter()
                    .map(|e| e.path.clone())
                    .collect::<std::collections::BTreeSet<_>>()
            };
            let _ = files().starred.try_set(stars);
            // Recent keeps the server's order (newest first); Starred is folders then names.
            let _ = entries.try_set(list);
            let _ = permission.try_set("edit".into());
            let _ = needs_password.try_set(false);
        }
        Route::Shared => {
            let _ = shares_in.try_set(api::shares(true).await?);
            let _ = shares_out.try_set(api::shares(false).await?);
        }
        Route::Trash => {
            let _ = trash.try_set(api::trash().await?);
        }
        Route::People
        | Route::Storages
        | Route::Apps
        | Route::Updates
        | Route::Mail
        | Route::Settings
        | Route::Connect
        | Route::Open { .. }
        | Route::New { .. } => {}
    }
    Ok(())
}

fn sorted(mut entries: Vec<FileEntry>) -> Vec<FileEntry> {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries
}

#[component]
fn FileTable(
    entries: RwSignal<Vec<FileEntry>>,
    permission: RwSignal<String>,
    filter: RwSignal<Option<String>>,
) -> impl IntoView {
    let ui = ui();
    let state = files();
    let visible = move || {
        let filter = filter.get();
        entries
            .get()
            .into_iter()
            .filter(|e| {
                e.is_dir
                    || filter
                        .as_deref()
                        .is_none_or(|id| app_of_name(&e.name) == Some(id))
            })
            .collect::<Vec<_>>()
    };
    // What "select all" selects: the rows on screen, filter applied.
    Effect::new(move |_| {
        let paths: Vec<String> = visible().into_iter().map(|e| e.path).collect();
        let _ = state.visible.try_set(paths);
    });
    let selectable = move || ui.route.with(Route::lists_my_files);
    let all_selected = move || {
        state.visible.with(|rows| {
            !rows.is_empty()
                && state
                    .selected
                    .with(|set| rows.iter().all(|p| set.contains(p)))
        })
    };
    let some_selected = move || state.selected.with(|set| !set.is_empty());
    let colspan = || 4;
    let up = move || match ui.route.get() {
        Route::Files(path) if !path.is_empty() => Some(Route::Files(parent_folder(&path))),
        Route::Share(id, path) if !path.is_empty() => Some(Route::Share(id, parent_folder(&path))),
        _ => None,
    };
    view! {
        <table class="file-table files-table" class:selectable=selectable>
            <thead><tr>
                <th class="name-col">
                    <Show when=selectable>
                        <input type="checkbox" class="row-check" aria-label=t("Select all")
                            prop:checked=all_selected
                            prop:indeterminate=move || some_selected() && !all_selected()
                            on:change=move |ev| {
                                if event_target::<web_sys::HtmlInputElement>(&ev).checked() {
                                    state.select_all();
                                } else {
                                    state.clear_selection();
                                }
                            } />
                    </Show>
                    <span>{t("Name")}</span>
                </th>
                <th>{t("Modified")}</th><th>{t("Size")}</th><th class="actions-col"><span class="sr-only">{t("Actions")}</span></th></tr></thead>
            <tbody>
                {move || up().map(|target| view! {
                    <tr class="row up">
                        <td colspan=colspan()><button type="button" class="file-name" on:click=move |_| ui.go(target.clone())>
                            <span class="file-icon">{icon(Icon::Back)}</span><span>{t("Up one folder")}</span>
                        </button></td>
                    </tr>
                })}
                <For each=visible key=|entry| format!("{}:{}:{}", entry.is_dir, entry.path, entry.etag) let(entry)>
                    <FileRow entry=entry permission=permission />
                </For>
                <Show when=move || visible().is_empty()>
                    <tr><td colspan=colspan() class="empty">{move || if filter.try_get().flatten().is_some() { t("No files of that kind here.") } else { match ui.route.get() {
                        Route::Recent => t("No files yet. The ones you add or change show up here."),
                        Route::Starred => t("Nothing is starred yet. Star a file or folder to find it here."),
                        _ => t("Nothing here yet. Drop files or folders anywhere on this page, or create a document with + New."),
                    } }}</td></tr>
                </Show>
            </tbody>
        </table>
    }
}

/// Bulk star, unstar, move and trash through one request; the answer says what went through.
pub fn run_bulk(op: &'static str, paths: Vec<String>, to_dir: Option<String>) {
    let ui = ui();
    wasm_bindgen_futures::spawn_local(async move {
        let total = paths.len();
        let body = serde_json::json!({"op": op, "paths": paths, "to_dir": to_dir, "storage_id": crate::storage::current().get_untracked()});
        match api::json::<artcraft_cloud_types::files::BulkResult>("POST", "/api/files/bulk", &body)
            .await
        {
            Ok(result) => {
                let failed: std::collections::BTreeSet<&str> =
                    result.failed.iter().map(|f| f.path.as_str()).collect();
                files()
                    .selected
                    .update(|set| set.retain(|p| failed.contains(p.as_str())));
                if let Some(first) = result.failed.first() {
                    ui.say(tf(
                        "{done} done, {failed} failed: {name}: {error}",
                        &[
                            ("done", &result.done.to_string()),
                            ("failed", &result.failed.len().to_string()),
                            ("name", &file_name(&first.path)),
                            ("error", &first.error),
                        ],
                    ));
                } else {
                    let n = total.to_string();
                    ui.say(match (op, total) {
                        ("trash", 1) => t("Moved to the trash.").to_string(),
                        ("trash", _) => tf("Moved {n} items to the trash.", &[("n", &n)]),
                        ("move", 1) => t("Moved.").to_string(),
                        ("move", _) => tf("Moved {n} items.", &[("n", &n)]),
                        ("star", 1) => t("Starred.").to_string(),
                        ("star", _) => tf("Starred {n} items.", &[("n", &n)]),
                        (_, 1) => t("Unstarred.").to_string(),
                        _ => tf("Unstarred {n} items.", &[("n", &n)]),
                    });
                }
            }
            Err(err) => ui.say(err),
        }
        ui.refresh();
    });
}

/// What is ticked, with the actions that work on all of it.
#[component]
fn BulkBar(entries: RwSignal<Vec<FileEntry>>) -> impl IntoView {
    let ui = ui();
    let state = files();
    let count = move || state.selected.with(|set| set.len());
    let any = move || count() > 0;
    let paths = move || {
        state
            .selected
            .get_untracked()
            .into_iter()
            .collect::<Vec<_>>()
    };
    let all_starred = move || {
        state.starred.with(|stars| {
            state
                .selected
                .with(|set| !set.is_empty() && set.iter().all(|p| stars.contains(p)))
        })
    };
    view! {
        <Show when=any>
            <div class="bulk-bar" role="toolbar" aria-label=t("Selected items")>
                <strong class="bulk-count">{move || tf("{n} selected", &[("n", &count().to_string())])}</strong>
                <button type="button" class="button small" on:click=move |_| {
                    // Items of one folder go as one zip (a single plain file as itself). Recent and
                    // Starred mix folders, so each folder's items go on their own.
                    let mut by_folder: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
                    for path in paths() {
                        by_folder.entry(parent_folder(&path)).or_default().push(path);
                    }
                    for (dir, picked) in by_folder {
                        let names: Vec<String> = picked.iter().map(|p| file_name(p)).collect();
                        let single = if picked.len() == 1 {
                            entries.with_untracked(|list| list.iter().find(|e| e.path == picked[0] && !e.is_dir).map(|e| e.size as f64))
                        } else {
                            None
                        };
                        match single {
                            Some(size) => transfer::download_file(crate::storage::with_storage(&api::home_content(&picked[0])), names[0].clone(), size),
                            None => transfer::download_zip(dir, names),
                        }
                    }
                }>{icon(Icon::Download)}<span>{t("Download")}</span></button>
                <button type="button" class="button small" on:click=move |_| run_bulk(if all_starred() { "unstar" } else { "star" }, paths(), None)>
                    <span class="star-icon" class:star-on=all_starred>{icon(Icon::Star)}</span><span>{move || if all_starred() { t("Unstar") } else { t("Star") }}</span>
                </button>
                <button type="button" class="button small" on:click=move |_| ui.open_modal(Modal::MoveMany { paths: paths() })>{icon(Icon::Move)}<span>{t("Move")}</span></button>
                <button type="button" class="button small danger" on:click=move |_| ui.open_modal(Modal::TrashMany { paths: paths() })>{icon(Icon::Trash)}<span>{t("Delete")}</span></button>
                <button type="button" class="icon-button bulk-clear" title=t("Clear selection") aria-label=t("Clear selection") on:click=move |_| state.clear_selection()>{icon(Icon::Close)}</button>
            </div>
        </Show>
    }
}

/// The tick box of a row; shift-click ticks everything between it and the last one ticked.
#[component]
fn RowCheck(path: String, name: String) -> impl IntoView {
    let state = files();
    let checked_path = path.clone();
    view! {
        <input type="checkbox" class="row-check" aria-label=tf("Select {name}", &[("name", &name)])
            prop:checked=move || state.selected.with(|set| set.contains(&checked_path))
            on:click=move |ev: web_sys::MouseEvent| {
                let on = event_target::<web_sys::HtmlInputElement>(&ev).checked();
                state.toggle(&path, on, ev.shift_key());
            } />
    }
}

/// Download one file, or a folder as a zip.
fn download_entry(path: &str, name: &str, is_dir: bool, size: u64) {
    if is_dir {
        transfer::download_zip(parent_folder(path), vec![name.to_string()]);
    } else {
        transfer::download_file(
            download_href(&ui().route.get_untracked(), path),
            name.to_string(),
            size as f64,
        );
    }
}

#[component]
fn RowDownload(path: String, name: String, is_dir: bool, size: u64) -> impl IntoView {
    let label = tf("Download {name}", &[("name", &name)]);
    view! {
        <button type="button" class="icon-button" title=t("Download") aria-label=label on:click=move |_| download_entry(&path, &name, is_dir, size)>{icon(Icon::Download)}</button>
    }
}

#[component]
fn RowStar(path: String, name: String) -> impl IntoView {
    let state = files();
    let starred = {
        let path = path.clone();
        Memo::new(move |_| state.starred.with(|set| set.contains(&path)))
    };
    let label = tf("Star {name}", &[("name", &name)]);
    view! {
        <button type="button" class="icon-button star-icon" class:star-on=starred
            title=move || if starred.get() { t("Remove star") } else { t("Star") }
            aria-pressed=move || starred.get().to_string() aria-label=label
            on:click=move |_| run_bulk(if starred.get() { "unstar" } else { "star" }, vec![path.clone()], None)>{icon(Icon::Star)}</button>
    }
}

#[component]
fn FileRow(entry: FileEntry, permission: RwSignal<String>) -> impl IntoView {
    let ui = ui();
    let FileEntry {
        name,
        path,
        is_dir,
        size,
        modified,
        ..
    } = entry.clone();
    let app = if is_dir { None } else { app_of_name(&name) };
    let opened = entry.clone();
    let (_, is_home) = row_rights(permission);
    // Recent and Starred mix folders: say where each row lives.
    let in_library = move || matches!(ui.route.get(), Route::Recent | Route::Starred);
    let folder = parent_folder(&path);
    let state = files();
    let row_path = path.clone();
    let is_selected = move || state.selected.with(|set| set.contains(&row_path));
    let (check_path, check_name) = (path.clone(), name.clone());
    view! {
        <tr class="row" class:selected=is_selected>
            <td class="name-col"><div class="name-cell">
                <Show when=is_home>
                    <RowCheck path=check_path.clone() name=check_name.clone() />
                </Show>
                <button type="button" class="file-name" on:click=move |_| open_entry(opened.clone())>
                    <span class="file-icon">{match (is_dir, app) {
                        (true, _) => icon(Icon::Folder).into_any(),
                        (false, Some(app)) => app_icon(app, "app-icon").into_any(),
                        (false, None) => icon(Icon::File).into_any(),
                    }}</span>
                    <span class="label">{name.clone()}</span>
                </button>
                <Show when=in_library>
                    <button type="button" class="where" title=t("Show in folder") on:click={
                        let folder = folder.clone();
                        move |_| ui.go(Route::Files(folder.clone()))
                    }>{if folder.is_empty() { t("My files").to_string() } else { folder.clone() }}</button>
                </Show>
            </div></td>
            <td class="muted">{format_date(modified)}</td>
            <td class="muted">{if is_dir { "—".to_string() } else { format_size(size) }}</td>
            <td class="row-actions">
                <Show when=move || ui.mobile.get() fallback={
                    let (path, name) = (path.clone(), name.clone());
                    move || view! { <RowActions path=path.clone() name=name.clone() is_dir=is_dir size=size permission=permission /> }
                }>
                    <RowMenu path=path.clone() name=name.clone() is_dir=is_dir size=size permission=permission />
                </Show>
            </td>
        </tr>
    }
}

/// The row's actions as icon buttons: the desktop layout.
#[component]
fn RowActions(
    path: String,
    name: String,
    is_dir: bool,
    size: u64,
    permission: RwSignal<String>,
) -> impl IntoView {
    let ui = ui();
    let (can_edit, is_home) = row_rights(permission);
    let share_path = path.clone();
    let open_with_path = path.clone();
    let (dl_path, dl_name) = (path.clone(), name.clone());
    let (star_path, star_name) = (path.clone(), name.clone());
    let p = path.clone();
    let action = move |modal: fn(String) -> Modal| {
        let path = p.clone();
        move |_| ui.open_modal(modal(path.clone()))
    };
    view! {
        <Show when=move || !is_dir || is_home()>
            <RowDownload path=dl_path.clone() name=dl_name.clone() is_dir=is_dir size=size />
        </Show>
        <Show when=is_home>
            <RowStar path=star_path.clone() name=star_name.clone() />
        </Show>
        <Show when=move || !is_dir && (is_home() || matches!(ui.route.get(), Route::Share(_, _)))>
            <button type="button" class="icon-button" title=t("Open with…") aria-label=t("Open with") on:click={
                let path = open_with_path.clone();
                move |_| {
                    let share = match ui.route.get_untracked() { Route::Share(id, _) => Some(id), _ => None };
                    ui.open_modal(Modal::OpenWith { path: path.clone(), share });
                }
            }>{icon(Icon::OpenWith)}</button>
        </Show>
        <Show when=can_edit>
            <button type="button" class="icon-button" title=t("Share") aria-label=t("Share") on:click={
                let path = share_path.clone();
                move |_| ui.open_modal(Modal::Share { path: path.clone(), is_dir })
            }>{icon(Icon::Share)}</button>
            <button type="button" class="icon-button" title=t("Rename") aria-label=t("Rename") on:click=action(|path| Modal::Rename { path })>{icon(Icon::Rename)}</button>
            <button type="button" class="icon-button" title=t("Move") aria-label=t("Move") on:click=action(|path| Modal::Transfer { path, copy: false })>{icon(Icon::Move)}</button>
            <button type="button" class="icon-button" title=t("Copy") aria-label=t("Copy") on:click=action(|path| Modal::Transfer { path, copy: true })>{icon(Icon::Copy)}</button>
            <button type="button" class="icon-button danger" title=t("Move to trash") aria-label=t("Move to trash") on:click=action(|path| Modal::Trash { path })>{icon(Icon::Trash)}</button>
        </Show>
    }
}

/// What the viewer may do with a row: (edit, in their own files).
fn row_rights(
    permission: RwSignal<String>,
) -> (impl Fn() -> bool + Copy, impl Fn() -> bool + Copy) {
    let ui = ui();
    // `permission` belongs to the drive, which may be gone by the time a route change reaches
    // this row: read it with try_get.
    let can_edit = move || {
        matches!(ui.route.get(), Route::Files(_))
            && permission.try_get().is_some_and(|p| p != "view")
    };
    let is_home = move || matches!(ui.route.get(), Route::Files(_));
    (can_edit, is_home)
}

/// One menu entry of the phone layout; choosing it closes the menu first.
fn menu_item(glyph: Icon, label: String, danger: bool, run: impl Fn() + 'static) -> impl IntoView {
    view! {
        <button type="button" role="menuitem" class="menu-item" class:danger=danger on:click=move |_| {
            ui().row_menu.set(None);
            run();
        }>{icon(glyph)}<span>{label}</span></button>
    }
}

/// The row's actions behind one "more" button: the phone layout.
#[component]
fn RowMenu(
    path: String,
    name: String,
    is_dir: bool,
    size: u64,
    permission: RwSignal<String>,
) -> impl IntoView {
    let ui = ui();
    let state = files();
    let (can_edit, is_home) = row_rights(permission);
    let up = RwSignal::new(false);
    let open = {
        let path = path.clone();
        Memo::new(move |_| {
            ui.row_menu
                .with(|open| open.as_deref() == Some(path.as_str()))
        })
    };
    let toggle = {
        let path = path.clone();
        move |ev: web_sys::MouseEvent| {
            if open.get() {
                ui.row_menu.set(None);
                return;
            }
            // Open upwards when the menu would run off the bottom of the window.
            let room = ev
                .current_target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .zip(web_sys::window().and_then(|w| w.inner_height().ok()?.as_f64()))
                .map(|(button, height)| height - button.get_bounding_client_rect().bottom());
            up.set(room.is_some_and(|room| room < 340.0));
            ui.row_menu.set(Some(path.clone()));
        }
    };
    let label = tf("More actions for {name}", &[("name", &name)]);
    let (menu_path, menu_name) = (path.clone(), name.clone());
    let items = move || {
        let (path, name) = (menu_path.clone(), menu_name.clone());
        let mut entries = Vec::new();
        if !is_dir || is_home() {
            let (path, name) = (path.clone(), name.clone());
            entries.push(
                menu_item(
                    Icon::Download,
                    t("Download").to_string(),
                    false,
                    move || download_entry(&path, &name, is_dir, size),
                )
                .into_any(),
            );
        }
        if is_home() {
            let path = path.clone();
            let starred = state.starred.with_untracked(|set| set.contains(&path));
            entries.push(
                menu_item(
                    Icon::Star,
                    if starred { t("Remove star") } else { t("Star") }.to_string(),
                    false,
                    move || {
                        run_bulk(
                            if starred { "unstar" } else { "star" },
                            vec![path.clone()],
                            None,
                        )
                    },
                )
                .into_any(),
            );
        }
        if !is_dir && (is_home() || matches!(ui.route.get_untracked(), Route::Share(_, _))) {
            let path = path.clone();
            entries.push(
                menu_item(
                    Icon::OpenWith,
                    t("Open with…").to_string(),
                    false,
                    move || {
                        let share = match ui.route.get_untracked() {
                            Route::Share(id, _) => Some(id),
                            _ => None,
                        };
                        ui.open_modal(Modal::OpenWith {
                            path: path.clone(),
                            share,
                        });
                    },
                )
                .into_any(),
            );
        }
        if can_edit() {
            let modal =
                |label: &str, glyph: Icon, danger: bool, make: fn(String, bool) -> Modal| {
                    let path = path.clone();
                    menu_item(glyph, label.to_string(), danger, move || {
                        ui.open_modal(make(path.clone(), is_dir))
                    })
                    .into_any()
                };
            entries.push(modal(t("Share"), Icon::Share, false, |path, is_dir| {
                Modal::Share { path, is_dir }
            }));
            entries.push(modal(t("Rename"), Icon::Rename, false, |path, _| {
                Modal::Rename { path }
            }));
            entries.push(modal(t("Move"), Icon::Move, false, |path, _| {
                Modal::Transfer { path, copy: false }
            }));
            entries.push(modal(t("Copy"), Icon::Copy, false, |path, _| {
                Modal::Transfer { path, copy: true }
            }));
            entries.push(modal(t("Move to trash"), Icon::Trash, true, |path, _| {
                Modal::Trash { path }
            }));
        }
        entries
    };
    view! {
        <div class="row-menu-wrap">
            <button type="button" class="icon-button" aria-haspopup="menu" aria-expanded=move || open.get().to_string()
                title=t("Actions") aria-label=label on:click=toggle>{icon(Icon::More)}</button>
            {move || open.get().then(|| view! {
                <div class="menu-scrim" on:click=move |_| ui.row_menu.set(None)></div>
                <div class="row-menu" class:up=move || up.get() role="menu" aria-label=t("Actions")>{items()}</div>
            })}
        </div>
    }
}

fn open_entry(entry: FileEntry) {
    let ui = ui();
    let route = ui.route.get_untracked();
    if entry.is_dir {
        match route {
            Route::Files(_) | Route::Recent | Route::Starred => ui.go(Route::Files(entry.path)),
            Route::Share(id, _) => ui.go(Route::Share(id, entry.path)),
            _ => {}
        }
        return;
    }
    ui.from_drive.set(true);
    match route {
        Route::Files(_) | Route::Recent | Route::Starred => ui.go(Route::Open {
            share: None,
            path: entry.path,
            app: None,
        }),
        Route::Share(id, _) => ui.go(Route::Open {
            share: Some(id),
            path: entry.path,
            app: None,
        }),
        Route::Public(token) => open_file(SaveKind::Public(token), entry.path, entry.name, None),
        _ => {}
    }
}

/// Open a drive file full screen in the app for it (`app` overrides the choice by extension).
/// `name` is the file's display name (public links to one file have an empty path).
pub fn open_file(kind: SaveKind, path: String, name: String, app: Option<String>) {
    let ui = ui();
    wasm_bindgen_futures::spawn_local(async move {
        let mut name = name;
        if name.is_empty() {
            // A share of one file: its name comes from the share's listing.
            if let SaveKind::Share(id) = &kind {
                if let Ok(listing) = api::get_json::<artcraft_cloud_types::DirListing>(&format!(
                    "/api/shares/{id}/list?path={}",
                    api::enc(&path)
                ))
                .await
                {
                    name = listing
                        .entries
                        .first()
                        .map(|e| e.name.clone())
                        .unwrap_or_default();
                }
            }
        }
        let mut banner = String::new();
        let mut suggested = None;
        let mut chosen = app
            .clone()
            .or_else(|| app_for_name(&name).map(|app| app.id.to_string()));
        let is_zip = name.to_ascii_lowercase().ends_with(".zip");
        if is_zip
            && matches!(kind, SaveKind::Home)
            && chosen.as_deref().is_none_or(|id| id == "lightcraft")
        {
            if let Ok(found) = api::file_kind(&crate::storage::with_storage(&format!(
                "/api/files/kind?path={}",
                api::enc(&path)
            )))
            .await
            {
                if found.app.as_deref() == Some("lightcraft") {
                    chosen = Some("lightcraft".into());
                }
            }
        }
        let Some(app_id) = chosen else {
            // Nothing opens it by its name: let the user pick an app (or download it).
            let share = match kind {
                SaveKind::Share(id) => Some(id),
                _ => None,
            };
            if ui.route.get_untracked().is_doc() {
                ui.replace(ui.route.get_untracked().home_of());
            }
            ui.open_modal(Modal::OpenWith { path, share });
            return;
        };
        let installed = ui
            .apps
            .with_untracked(|list| list.iter().any(|item| item.id == app_id && item.installed));
        let apps_known = ui.apps.with_untracked(|list| !list.is_empty());
        if apps_known && !installed {
            let title = app_by_id(&app_id).map(|a| a.title).unwrap_or(t("That app"));
            ui.say(format!(
                "{title} is not installed yet. It downloads in the background after startup."
            ));
            if ui.route.get_untracked().is_doc() {
                ui.replace(ui.route.get_untracked().home_of());
            }
            return;
        }
        // A LightCraft backup is restored through LightCraft's own menu, not opened as a photo.
        let restore = app_id == "lightcraft" && is_zip;
        let url = match &kind {
            SaveKind::Home => crate::storage::with_storage(&api::home_content(&path)),
            SaveKind::Share(id) => api::share_content(*id, &path),
            SaveKind::Public(token) => api::public_content(token, &path),
        };
        let (bytes, etag) = if restore {
            banner = "This is a LightCraft library backup. In LightCraft choose File ▸ Restore Library from Backup…; the file picker offers this backup first.".into();
            suggested = Some(path.clone());
            (None, None)
        } else {
            match api::send("GET", &url, None, None, None).await {
                Ok(reply) if reply.status < 400 => (Some(reply.body), reply.etag),
                Ok(reply) => {
                    ui.say(String::from_utf8_lossy(&reply.body).to_string());
                    return;
                }
                Err(err) => {
                    ui.say(err);
                    return;
                }
            }
        };
        let display = if path.is_empty() {
            name.clone()
        } else {
            file_name(&path)
        };
        ui.editor.launch(Launch {
            app: app_id,
            name: display,
            path: if restore { None } else { Some(path.clone()) },
            etag,
            folder: parent_folder(&path),
            kind: Some(kind),
            read_only: false,
            bytes,
            banner,
            suggested,
        });
    });
}

fn download_href(route: &Route, path: &str) -> String {
    match route {
        Route::Files(_) | Route::Recent | Route::Starred => {
            crate::storage::with_storage(&api::home_content(path))
        }
        Route::Share(id, _) => api::share_content(*id, path),
        Route::Public(token) => api::public_content(token, path),
        _ => "#".into(),
    }
}

#[component]
fn ShareLists(incoming: RwSignal<Vec<Share>>, outgoing: RwSignal<Vec<Share>>) -> impl IntoView {
    let ui = ui();
    view! {
        <section class="card">
            <h2>{t("Shared with me")}</h2>
            <Show when=move || incoming.get().is_empty()><p class="empty">{t("Nothing has been shared with you yet.")}</p></Show>
            <ul class="list">
                <For each=move || incoming.get() key=|share| share.id let(share)>
                    <li>
                        <button type="button" class="file-name" on:click=move |_| {
                            if share.is_dir {
                                ui.go(Route::Share(share.id, String::new()));
                            } else {
                                ui.from_drive.set(true);
                                ui.go(Route::Open { share: Some(share.id), path: String::new(), app: app_of_name(&share.path).map(str::to_string) });
                            }
                        }>
                            <span class="file-icon">{if share.is_dir { icon(Icon::Folder).into_any() } else { match app_of_name(&share.path) { Some(app) => app_icon(app, "app-icon").into_any(), None => icon(Icon::File).into_any() } }}</span>
                            <span class="label">{file_name(&share.path)}</span>
                        </button>
                        <span class="muted">{format!("from {}{}", share.owner, share.group.as_deref().map(|g| format!(" · via {g}")).unwrap_or_default())}</span>
                        <span class="badge">{if share.permission == "edit" { t("Can edit") } else { t("Can view") }}</span>
                    </li>
                </For>
            </ul>
        </section>
        <section class="card">
            <h2>{t("Shared by me")}</h2>
            <Show when=move || outgoing.get().is_empty()><p class="empty">{t("You have not shared anything yet.")}</p></Show>
            <ul class="list">
                <For each=move || outgoing.get() key=|share| share.id let(share)>
                    <li>
                        <span class="file-icon">{if share.public { icon(Icon::Link) } else if share.group.is_some() { icon(Icon::People) } else { icon(Icon::Shared) }}</span>
                        <span class="label">{share.path.clone()}</span>
                        <span class="muted">{share_target(&share)}</span>
                        <span class="badge">{if share.permission == "edit" { t("Can edit") } else { t("Can view") }}</span>
                        <button type="button" class="button danger" on:click=move |_| {
                            let id = share.id;
                            wasm_bindgen_futures::spawn_local(async move {
                                if let Err(err) = api::delete(&format!("/api/shares/{id}")).await {
                                    ui.say(err);
                                }
                                ui.refresh();
                            });
                        }>{t("Stop sharing")}</button>
                    </li>
                </For>
            </ul>
        </section>
    }
}

pub fn share_target(share: &Share) -> String {
    if share.public {
        t("Anyone with the link").into()
    } else if let Some(group) = &share.group {
        tf("Group {group}", &[("group", group)])
    } else {
        share.grantee.clone().unwrap_or_default()
    }
}

/// Whole days until `expires_at` (a Unix time), at least 0.
fn days_left(expires_at: i64) -> i64 {
    #[cfg(target_arch = "wasm32")]
    let now = (js_sys::Date::now() / 1000.0) as i64;
    #[cfg(not(target_arch = "wasm32"))]
    let now = 0;
    ((expires_at - now).max(0) + 86_399) / 86_400
}

fn expires_label(expires_at: i64) -> String {
    if expires_at == 0 {
        return String::new();
    }
    match days_left(expires_at) {
        0 => t("Deleted for good today").to_string(),
        1 => t("Deleted for good tomorrow").to_string(),
        n => tf("Deleted for good in {n} days", &[("n", &n.to_string())]),
    }
}

#[component]
fn TrashList(rows: RwSignal<Vec<TrashEntry>>) -> impl IntoView {
    let ui = ui();
    // What the cleanup job does, from the first row (every row carries the same window).
    let retention = move || {
        rows.with(|list| {
            list.first().map(|row| {
                if row.expires_at == 0 {
                    0
                } else {
                    (row.expires_at - row.deleted_at) / 86_400
                }
            })
        })
    };
    view! {
        <section class="card">
            <div class="files-head">
                <h2>{t("Trash")}</h2>
                <Show when=move || !rows.get().is_empty()>
                    <button type="button" class="button danger" on:click=move |_| ui.open_modal(Modal::Purge { id: None })>{icon(Icon::Trash)}<span>{t("Empty trash")}</span></button>
                </Show>
            </div>
            <Show when=move || retention().is_some()>
                <p class="muted trash-note">{move || match retention() {
                    Some(days) if days > 0 => tf("Items stay here for {days} days, then they are deleted for good.", &[("days", &days.to_string())]),
                    _ => t("Items stay here until you delete them.").to_string(),
                }}</p>
            </Show>
            <Show when=move || rows.get().is_empty()><p class="empty">{t("The trash is empty.")}</p></Show>
            <table class="trash-table">
                <tbody>
                    <For each=move || rows.get() key=|row| row.id.clone() let(row)>
                        <tr class="row">
                            <td class="name-col"><span class="file-name static">
                                <span class="file-icon">{if row.is_dir { icon(Icon::Folder).into_any() } else { match app_of_name(&row.name) { Some(app) => app_icon(app, "app-icon").into_any(), None => icon(Icon::File).into_any() } }}</span>
                                <span class="who">
                                    <span class="label">{row.original_path.clone()}</span>
                                    <span class="muted">{tf("Deleted {date}", &[("date", &format_date(row.deleted_at))])}{if row.expires_at > 0 { format!(" · {}", expires_label(row.expires_at)) } else { String::new() }}</span>
                                </span>
                            </span></td>
                            <td class="muted size-col">{if row.is_dir { "—".to_string() } else { format_size(row.size) }}</td>
                            <td class="row-actions">
                                <button type="button" class="icon-button" title=t("Restore") aria-label=tf("Restore {name}", &[("name", &row.name)]) on:click={
                                    let id = row.id.clone();
                                    move |_| {
                                        let id = id.clone();
                                        wasm_bindgen_futures::spawn_local(async move {
                                            match api::json::<FileEntry>("POST", &format!("/api/trash/{id}/restore"), &serde_json::json!({})).await {
                                                Ok(entry) => ui.say(tf("Restored to {path}.", &[("path", &entry.path)])),
                                                Err(err) => ui.say(err),
                                            }
                                            ui.refresh();
                                        });
                                    }
                                }>{icon(Icon::Restore)}</button>
                                <button type="button" class="icon-button danger" title=t("Delete forever") aria-label=tf("Delete {name} forever", &[("name", &row.name)]) on:click={
                                    let id = row.id.clone();
                                    move |_| ui.open_modal(Modal::Purge { id: Some(id.clone()) })
                                }>{icon(Icon::Trash)}</button>
                            </td>
                        </tr>
                    </For>
                </tbody>
            </table>
        </section>
    }
}

#[component]
fn PublicUnlock() -> impl IntoView {
    let ui = ui();
    let password = RwSignal::new(String::new());
    view! {
        <form class="card unlock" on:submit=move |ev| {
            ev.prevent_default();
            let Route::Public(token) = ui.route.get_untracked() else { return };
            let password = password.get_untracked();
            wasm_bindgen_futures::spawn_local(async move {
                match api::post_json::<_, serde_json::Value>(&format!("/api/public/{token}/unlock"), &serde_json::json!({"password": password})).await {
                    Ok(_) => ui.refresh(),
                    Err(err) => ui.say(err),
                }
            });
        }>
            <h2>{t("This link has a password")}</h2>
            <input class="field" type="password" placeholder=t("Password") prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev)) />
            <button type="submit" class="button primary">{t("Unlock")}</button>
        </form>
    }
}

pub fn format_size(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else {
        size_label(size as f64)
    }
}

/// A Unix time as a short local date ("23 Nov 2026").
pub fn format_date(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    #[cfg(target_arch = "wasm32")]
    {
        let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.0));
        let options = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&options, &"day".into(), &"numeric".into());
        let _ = js_sys::Reflect::set(&options, &"month".into(), &"short".into());
        let _ = js_sys::Reflect::set(&options, &"year".into(), &"numeric".into());
        String::from(date.to_locale_date_string("default", &options))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        secs.to_string()
    }
}

pub fn event_target<T: JsCast>(ev: &web_sys::Event) -> T {
    ev.target()
        .and_then(|target| target.dyn_into().ok())
        .expect("event target")
}

/// The apps that can open a file, best first, with whether each is installed.
pub fn apps_for(name: &str, apps: &[AppStatus]) -> Vec<(String, String, bool, bool)> {
    let best = app_of_name(name);
    let mut out: Vec<(String, String, bool, bool)> = catalog()
        .iter()
        .filter(|app| app.bridge)
        .map(|app| {
            let installed = apps.iter().any(|a| a.id == app.id && a.installed);
            (
                app.id.to_string(),
                app.title.to_string(),
                installed,
                Some(app.id) == best,
            )
        })
        .collect();
    out.sort_by_key(|(_, _, installed, best)| (!*best, !*installed));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, title: &str, extensions: &[&str]) -> AppStatus {
        AppStatus {
            id: id.into(),
            title: title.into(),
            extensions: extensions.iter().map(|e| e.to_string()).collect(),
            bridge: true,
            ..AppStatus::default()
        }
    }

    #[test]
    fn new_menu_lists_only_apps_that_save_to_the_drive() {
        let mut mail = app("mailcraft", "MailCraft", &[]);
        mail.bridge = false;
        let mut design = app("designcraft", "DesignCraft", &[]);
        design.bridge = false;
        let list = vec![app("wordcraft", "WordCraft", &["docx"]), mail, design];
        let ids: Vec<String> = new_file_apps(&list).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["wordcraft"]);
    }

    #[test]
    fn files_map_to_app_icons() {
        crate::catalog::set(&[
            app("wordcraft", "WordCraft", &["docx", "txt"]),
            app("gridcraft", "GridCraft", &["xlsx"]),
            app("pdfcraft", "PdfCraft", &["pdf"]),
            app("lightcraft", "LightCraft", &["jpg"]),
        ]);
        assert_eq!(app_of_name("Hola.docx"), Some("wordcraft"));
        assert_eq!(app_of_name("Book1.XLSX"), Some("gridcraft"));
        assert_eq!(
            app_of_name("lightcraft-library-backup-2026-11-23.zip"),
            Some("lightcraft")
        );
        assert_eq!(app_of_name("archive.zip"), None);
        let ordered = apps_for("x.pdf", &[]);
        assert_eq!(ordered[0].0, "pdfcraft");
        assert!(ordered[0].3);
    }
}
