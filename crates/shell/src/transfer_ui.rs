//! The drop overlay and the transfers panel.

use leptos::prelude::*;

use crate::files::{files, percent, size_label, Batch, Kind, State};
use crate::i18n::{t, tf};
use crate::icons::{icon, Icon};
use crate::route::Route;
use crate::transfer;
use crate::ui::ui;

/// Mounted once by `App`: it must outlive every page.
#[component]
pub fn TransferLayer() -> impl IntoView {
    let state = files();
    let ui = ui();
    let running = move || {
        state.batches.with(|list| {
            list.iter()
                .filter(|b| b.state.get() == State::Running)
                .count()
        })
    };
    view! {
        <Show when=move || state.dragging.get()>
            <div class="drop-overlay" aria-hidden="true">
                <div class="drop-card">
                    <span class="drop-icon">{icon(Icon::Upload)}</span>
                    <strong>{move || match ui.route.get() {
                        Route::Files(folder) if !folder.is_empty() => tf("Drop to upload to {folder}", &[("folder", folder.rsplit('/').next().unwrap_or_default())]),
                        _ => t("Drop to upload to My files").to_string(),
                    }}</strong>
                    <span class="muted">{t("Folders keep their structure.")}</span>
                </div>
            </div>
        </Show>
        <Show when=move || !state.batches.with(|list| list.is_empty())>
            <section class="transfers" aria-label=t("Transfers") aria-live="polite">
                <header>
                    <button type="button" class="transfers-title" aria-expanded=move || state.panel_open.get().to_string() on:click=move |_| state.panel_open.update(|open| *open = !*open)>
                        <span class="chev" class:open=move || state.panel_open.get()>{icon(Icon::Chevron)}</span>
                        <strong>{t("Transfers")}</strong>
                        <span class="muted">{move || match running() {
                            0 => t("Finished").to_string(),
                            n => tf("{n} in progress", &[("n", &n.to_string())]),
                        }}</span>
                    </button>
                    <Show when=move || running() == 0>
                        <button type="button" class="icon-button" title=t("Clear") aria-label=t("Clear") on:click=move |_| transfer::dismiss_finished()>{icon(Icon::Close)}</button>
                    </Show>
                </header>
                <Show when=move || state.panel_open.get()>
                    <ul class="transfer-list">
                        <For each=move || state.batches.get() key=|b| b.id let(batch)>
                            <BatchRow batch=batch />
                        </For>
                    </ul>
                </Show>
            </section>
        </Show>
    }
}

fn status_line(batch: Batch) -> String {
    let done = batch.files_done.get();
    let total = batch.files_total.get();
    let loaded = batch.bytes_loaded.get();
    let bytes = batch.bytes_total.get();
    match (batch.state.get(), batch.kind) {
        (State::Done, Kind::Upload) => tf(
            "Uploaded {n} files · {size}",
            &[("n", &total.to_string()), ("size", &size_label(bytes))],
        ),
        (State::Done, Kind::Download) => tf(
            "Downloaded · {size}",
            &[("size", &size_label(bytes.max(loaded)))],
        ),
        (State::Failed(message), _) => message,
        (State::Cancelled, _) => t("Cancelled").to_string(),
        (State::Handed, _) => {
            t("Your browser is downloading this. Its download list shows the progress.").to_string()
        }
        (State::Running, Kind::Upload) => tf(
            "{done} of {total} files · {loaded} of {size} · {percent}%",
            &[
                ("done", &done.to_string()),
                ("total", &total.to_string()),
                ("loaded", &size_label(loaded)),
                ("size", &size_label(bytes)),
                ("percent", &percent(loaded, bytes).to_string()),
            ],
        ),
        (State::Running, Kind::Download)
            if batch.indeterminate.get() && total == 0 && loaded <= 0.0 =>
        {
            t("Preparing…").to_string()
        }
        (State::Running, Kind::Download) if batch.indeterminate.get() => {
            if total > 1 {
                tf(
                    "{loaded} received · {n} files, {size} before zipping",
                    &[
                        ("loaded", &size_label(loaded)),
                        ("n", &total.to_string()),
                        ("size", &size_label(bytes)),
                    ],
                )
            } else {
                tf("{loaded} received", &[("loaded", &size_label(loaded))])
            }
        }
        (State::Running, Kind::Download) => tf(
            "{loaded} of {size} · {percent}%",
            &[
                ("loaded", &size_label(loaded)),
                ("size", &size_label(bytes)),
                ("percent", &percent(loaded, bytes).to_string()),
            ],
        ),
    }
}

#[component]
fn BatchRow(batch: Batch) -> impl IntoView {
    let running = move || batch.state.get() == State::Running;
    let width = move || {
        if batch.state.get() == State::Done {
            100
        } else {
            percent(batch.bytes_loaded.get(), batch.bytes_total.get())
        }
    };
    let indeterminate = move || running() && batch.indeterminate.get();
    view! {
        <li class="transfer" class:failed=move || matches!(batch.state.get(), State::Failed(_)) class:ended=move || !running()>
            <span class="transfer-icon">{icon(if batch.kind == Kind::Upload { Icon::Upload } else { Icon::Download })}</span>
            <div class="transfer-main">
                <div class="transfer-title" title=move || batch.title.get()>{move || batch.title.get()}</div>
                <div class="transfer-sub muted">{move || status_line(batch)}</div>
                <Show when=move || matches!(batch.state.get(), State::Running | State::Done | State::Failed(_))>
                    <div class="progress" class:indeterminate=indeterminate role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow=move || width().to_string()>
                        <div class="progress-bar" style:width=move || if indeterminate() { "40%".to_string() } else { format!("{}%", width()) }></div>
                    </div>
                </Show>
                <Show when=move || running() && batch.kind == Kind::Upload>
                    <ul class="transfer-files">
                        <For each=move || batch.active.get() key=|a| a.name.clone() let(active)>
                            <li>
                                <span class="transfer-file-name" title=active.name.clone()>{active.name.clone()}</span>
                                <span class="muted">{move || {
                                    let now = batch.active.with(|list| list.iter().find(|a| a.name == active.name).map(|a| (a.loaded, a.total)));
                                    now.map(|(loaded, total)| format!("{}%", percent(loaded, total))).unwrap_or_default()
                                }}</span>
                            </li>
                        </For>
                    </ul>
                </Show>
                <Show when=move || !batch.errors.get().is_empty() && !running()>
                    <ul class="transfer-errors">
                        {move || {
                            let list = batch.errors.get();
                            let more = list.len().saturating_sub(4);
                            list.into_iter().take(4).map(|e| view! { <li>{e}</li> }).chain((more > 0).then(|| view! { <li>{tf("and {n} more", &[("n", &more.to_string())])}</li> })).collect_view()
                        }}
                    </ul>
                </Show>
            </div>
            <button type="button" class="icon-button" title=move || if running() { t("Cancel") } else { t("Dismiss") } aria-label=move || if running() { t("Cancel") } else { t("Dismiss") }
                on:click=move |_| if running() { transfer::cancel(batch.id) } else { transfer::dismiss(batch.id) }>{icon(Icon::Close)}</button>
        </li>
    }
}
