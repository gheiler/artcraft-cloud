//! What the account stores, in the sidebar (and under the title on a phone), and which storage
//! the Drive is looking at right now.

use artcraft_cloud_types::files::Usage;
use artcraft_cloud_types::StorageSummary;
use leptos::prelude::*;

use crate::api;
use crate::drive::format_size;
use crate::i18n::{t, tf};
use crate::route::Route;
use crate::ui::ui;

thread_local! {
    static USAGE: std::cell::Cell<Option<RwSignal<Option<Usage>>>> = const { std::cell::Cell::new(None) };
    static STORAGES: std::cell::Cell<Option<RwSignal<Vec<StorageSummary>>>> = const { std::cell::Cell::new(None) };
    static CURRENT: std::cell::Cell<Option<RwSignal<Option<i64>>>> = const { std::cell::Cell::new(None) };
}

/// Create the shared reading once, from `App`, so no page owns it.
pub fn init() {
    USAGE.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(RwSignal::new(None)));
        }
    });
    STORAGES.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(RwSignal::new(Vec::new())));
        }
    });
    CURRENT.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(RwSignal::new(None)));
        }
    });
}

fn usage() -> RwSignal<Option<Usage>> {
    USAGE
        .with(|slot| slot.get())
        .expect("App creates the storage reading first")
}

/// Every storage the signed-in person may use (the Drive sidebar, the pickers).
pub fn storages() -> RwSignal<Vec<StorageSummary>> {
    STORAGES
        .with(|slot| slot.get())
        .expect("App creates the storage list first")
}

/// The storage the Drive is looking at (`None`: the person's home storage).
pub fn current() -> RwSignal<Option<i64>> {
    CURRENT
        .with(|slot| slot.get())
        .expect("App creates the storage reading first")
}

/// Reads the storages the person may use. After an admin changes them, call again.
pub async fn refresh() -> Result<(), String> {
    let list = api::storages().await?;
    let _ = storages().try_set(list);
    Ok(())
}

/// Appends `storage=` to a files URL when the Drive is not on the home storage.
pub fn with_storage(url: &str) -> String {
    match current().get_untracked() {
        Some(id) => format!(
            "{url}{}storage={id}",
            if url.contains('?') { "&" } else { "?" }
        ),
        None => url.to_string(),
    }
}

/// Puts the Drive's storage into the address bar (`?storage=`), so a reload or a shared link
/// brings the same drive back. Called after the picker changes it.
pub fn sync_url() {
    let href = with_storage(&ui().route.get_untracked().href());
    if let Some(history) = web_sys::window().and_then(|w| w.history().ok()) {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&href));
    }
}

/// Reads `?storage=` back into [`current`]: after signing in, on a reload and on Back and
/// Forward. Anything unknown (no param, another person's storage, the home storage) is the home.
pub fn sync_from_url() {
    let param = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .unwrap_or_default();
    let id = param.trim_start_matches('?').split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == "storage")
            .then(|| value.parse::<i64>().ok())
            .flatten()
    });
    let known = id.is_some_and(|id| {
        storages()
            .get_untracked()
            .iter()
            .any(|s| s.id == id && !s.is_home)
    });
    current().set(if known { id } else { None });
}

/// Share of the room used, in percent: what is stored (trash included, it takes room too) out of
/// what is stored plus what the disk has left. `None` when the server cannot tell the free room.
fn percent(usage: &Usage) -> Option<u32> {
    let free = usage.available?;
    let used = usage.used.saturating_add(usage.trash);
    let total = used.saturating_add(free);
    if total == 0 {
        return Some(0);
    }
    let share = (used as f64 / total as f64 * 100.0).round() as u32;
    // A little is never shown as nothing.
    Some(if used > 0 { share.clamp(1, 100) } else { 0 })
}

/// The storage the Drive is looking at: a select in the toolbar, shown in My files when the
/// person may use more than one storage. `None` in [`current`] means "the home storage", so that
/// is what the select shows until something else is picked.
#[component]
pub fn StoragePicker() -> impl IntoView {
    let ui = ui();
    let select_ref = NodeRef::new();
    let picked = move || {
        current().get().or_else(|| {
            storages()
                .get_untracked()
                .into_iter()
                .find(|s| s.is_home)
                .map(|s| s.id)
        })
    };
    let view = view! {
        <Show when=move || {
            ui.route.get();
            storages().with(|list| list.len() > 1)
        }>
            <select class="field storages-picker" node_ref=select_ref aria-label=t("Storage")
                on:change=move |ev| {
                    let id = event_target_value(&ev).parse::<i64>().ok();
                    // The home storage is `None`, so its URL stays clean.
                    let home = storages().get_untracked().iter().find(|s| s.is_home).map(|s| s.id);
                    current().set(if id == home { None } else { id });
                    // Every storage root starts at the top.
                    if matches!(ui.route.get_untracked(), Route::Files(_)) {
                        ui.go(Route::Files(String::new()));
                        sync_url();
                    }
                }>
                <For each=move || storages().get() key=|s| s.id let:s>
                    {let label = if s.label.is_empty() { s.name.clone() } else { format!("{} · {}", s.name, s.label) };
                    view! { <option value=s.id.to_string()>{label}</option> }}
                </For>
            </select>
        </Show>
    };
    // The value is set after the options: this effect is created last, so it runs after the
    // options exist and a fresh list (after a reload) cannot reset the select to option one.
    Effect::new(move |_| {
        storages().track();
        let value = picked().map(|id| id.to_string()).unwrap_or_default();
        if let Some(select) = select_ref.get() {
            select.set_value(&value);
        }
    });
    view
}

/// `inline` is the copy under a page title; it is only shown on narrow screens, where the
/// sidebar has no room for it. Only the sidebar copy reads from the server.
#[component]
pub fn StorageMeter(#[prop(optional)] inline: bool) -> impl IntoView {
    let ui = ui();
    if !inline {
        Effect::new(move |_| {
            ui.tick.get();
            let route = ui.route.get();
            if route.is_doc() || ui.user.get_untracked().is_none() {
                return;
            }
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(reading) = api::usage().await {
                    let _ = usage().try_set(Some(reading));
                }
            });
        });
    }
    view! {
        <Show when=move || usage().with(Option::is_some)>
            <div class=if inline { "storage inline" } else { "storage nav-label" } aria-label=t("Storage")>
                {move || usage().get().and_then(|u| percent(&u)).map(|pct| view! {
                    <div class="progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct.to_string()>
                        <div class="progress-bar" style:width=format!("{pct}%")></div>
                    </div>
                })}
                <div class="storage-text">
                    <strong>{move || usage().get().map(|u| tf("{size} used", &[("size", &format_size(u.used))])).unwrap_or_default()}</strong>
                    <span class="muted">{move || usage().get().and_then(|u| u.available).map(|free| tf("{size} free on this server", &[("size", &format_size(free))])).unwrap_or_default()}</span>
                    <span class="muted">{move || usage().get().filter(|u| u.trash > 0).map(|u| tf("{size} in the trash", &[("size", &format_size(u.trash))])).unwrap_or_default()}</span>
                </div>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(used: u64, trash: u64, available: Option<u64>) -> Usage {
        Usage {
            used,
            files: 1,
            folders: 0,
            trash,
            available,
            storage_id: 0,
            storage_name: String::new(),
            storage_kind: String::new(),
            storage_label: String::new(),
        }
    }

    #[test]
    fn the_bar_counts_files_and_trash_out_of_what_the_disk_can_hold() {
        assert_eq!(percent(&usage(0, 0, Some(100))), Some(0));
        assert_eq!(percent(&usage(50, 0, Some(50))), Some(50));
        assert_eq!(percent(&usage(25, 25, Some(50))), Some(50));
        assert_eq!(
            percent(&usage(1, 0, Some(10_000_000))),
            Some(1),
            "a little is never shown as nothing"
        );
        assert_eq!(percent(&usage(10, 0, Some(0))), Some(100));
        assert_eq!(percent(&usage(10, 0, None)), None);
    }
}
