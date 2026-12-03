//! What the account stores, in the sidebar (and under the title on a phone).

use artcraft_cloud_types::files::Usage;
use leptos::prelude::*;

use crate::api;
use crate::drive::format_size;
use crate::i18n::{t, tf};
use crate::ui::ui;

thread_local! {
    static USAGE: std::cell::Cell<Option<RwSignal<Option<Usage>>>> = const { std::cell::Cell::new(None) };
}

/// Create the shared reading once, from `App`, so no page owns it.
pub fn init() {
    USAGE.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(RwSignal::new(None)));
        }
    });
}

fn usage() -> RwSignal<Option<Usage>> {
    USAGE.with(|slot| slot.get()).expect("App creates the storage reading first")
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
        Usage { used, files: 1, folders: 0, trash, available }
    }

    #[test]
    fn the_bar_counts_files_and_trash_out_of_what_the_disk_can_hold() {
        assert_eq!(percent(&usage(0, 0, Some(100))), Some(0));
        assert_eq!(percent(&usage(50, 0, Some(50))), Some(50));
        assert_eq!(percent(&usage(25, 25, Some(50))), Some(50));
        assert_eq!(percent(&usage(1, 0, Some(10_000_000))), Some(1), "a little is never shown as nothing");
        assert_eq!(percent(&usage(10, 0, Some(0))), Some(100));
        assert_eq!(percent(&usage(10, 0, None)), None);
    }
}
