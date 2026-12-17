//! Storages: where files live (admins only). The server's disk is the built-in storage; buckets
//! on S3-compatible services are added here, live, without SSH. Keys are sealed on the server and
//! never come back to the browser, so editing keeps the saved keys unless new ones are typed.

use artcraft_cloud_types::{AdminStorage, StorageTestResponse, User};
use leptos::prelude::*;

use crate::api;
use crate::i18n::{t, tf};
use crate::icons::{icon, Icon};
use crate::modal::{initials, Dialog};
use crate::ui::{ui, Modal};

#[component]
pub fn StoragesPage() -> impl IntoView {
    let ui = ui();
    let storages = RwSignal::new(Vec::<AdminStorage>::new());
    let users = RwSignal::new(Vec::<User>::new());
    let tick = RwSignal::new(0u32);

    Effect::new(move |_| {
        tick.get();
        ui.tick.get();
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<Vec<AdminStorage>>("/api/admin/storages").await {
                Ok(list) => {
                    let _ = storages.try_set(list);
                }
                Err(err) => ui.say(err),
            }
            match api::get_json::<Vec<User>>("/api/users").await {
                Ok(list) => {
                    let _ = users.try_set(list);
                }
                Err(err) => ui.say(err),
            }
        });
    });
    view! {
        <div class="drive people">
            <header class="toolbar">
                <nav class="crumbs"><span class="crumb">{t("Storages")}</span></nav>
                <div class="tools">
                    <button type="button" class="button primary" on:click=move |_| ui.open_modal(Modal::StorageForm { editing: None })>
                        {icon(Icon::Plus)}<span>{t("Add a storage")}</span>
                    </button>
                </div>
            </header>
            <p class="empty">
                {t("Where files are kept. The server's disk is built in; buckets are added here and used from Drive without SSH. Removing a storage removes its files.")}
            </p>
            <section class="card">
                <h2>{t("Configured storages")}</h2>
                <table class="file-table accounts-table">
                    <thead><tr>
                        <th class="name-col">{t("Name")}</th>
                        <th>{t("Where")}</th>
                        <th>{t("Who may use it")}</th>
                        <th>{t("Status")}</th>
                        <th class="actions-col"><span class="sr-only">{t("Actions")}</span></th>
                    </tr></thead>
                    <tbody>
                        <For each=move || storages.get() key=|s| (s.id, s.name.clone(), s.enabled, s.is_default, s.user_ids.len()) let(storage)>
                            {
                                let id = storage.id;
                                let builtin = storage.builtin;
                                let name = storage.name.clone();
                                let user_count = storage.user_ids.len();
                                let problem = storage.problem.clone();
                                let where_text = if builtin {
                                    storage.free_bytes.map(|free| tf("This server's disk ({free} free)", &[("free", &crate::drive::format_size(free))])).unwrap_or_else(|| t("This server's disk").to_string())
                                } else {
                                    let host = storage.endpoint.trim_start_matches("https://").trim_start_matches("http://");
                                    let mut place = if host.is_empty() { storage.bucket.clone() } else { format!("{host}/{}", storage.bucket) };
                                    if !storage.prefix.is_empty() {
                                        place.push('/');
                                        place.push_str(&storage.prefix);
                                    }
                                    place
                                };
                                view! {
                            <tr class="row">
                                <td class="name-col"><span class="file-name static">
                                    <span class="avatar group">{icon(Icon::Folder)}</span>
                                    <span class="who"><strong>{storage.name.clone()}</strong>
                                        <span class="muted">
                                            {if builtin { t("Built in") } else { t("S3 bucket") }}
                                            {storage.is_default.then(|| view! { <span class="badge">{t("Default")}</span> })}
                                            {(!storage.enabled).then(|| view! { <span class="badge danger">{t("Disabled")}</span> })}
                                        </span>
                                    </span>
                                </span></td>
                                <td>{where_text}</td>
                                <td>{move || {
                                    let total = users.get().len();
                                    if total > 0 && user_count >= total {
                                        t("Everyone").to_string()
                                    } else {
                                        tf("{n} people", &[("n", &user_count.to_string())])
                                    }
                                }}</td>
                                <td class="status-cell">{move || {
                                    if !storage.ok {
                                        view! { <span class="badge danger">{t("Not available")}</span> }.into_any()
                                    } else if storage.enabled {
                                        view! { <span class="muted">{t("Active")}</span> }.into_any()
                                    } else {
                                        view! { <span class="muted">{t("Disabled")}</span> }.into_any()
                                    }
                                }}
                                    {problem.map(|problem| view! { <span class="mail-sync bad" title=problem>{t("storage problem")}</span> })}
                                </td>
                                <td class="row-actions">
                                    <button type="button" class="button" on:click=move |_| {
                                        wasm_bindgen_futures::spawn_local(async move {
                                            match api::json::<StorageTestResponse>("POST", &format!("/api/admin/storages/{id}/test"), &serde_json::json!({})).await {
                                                Ok(result) => ui.say(if result.ok { result.message } else { format!("{}: {}", t("The storage did not answer"), result.message) }),
                                                Err(err) => ui.say(err),
                                            }
                                        });
                                    }>{t("Test")}</button>
                                    <button type="button" class="button" on:click={
                                        let storage = storage.clone();
                                        move |_| ui.open_modal(Modal::StorageForm { editing: Some(storage.clone()) })
                                    }>{t("Edit")}</button>
                                    {(!builtin).then(|| {
                                        view! {
                                            <button type="button" class="icon-button danger" title=t("Remove storage") aria-label=t("Remove storage")
                                                on:click=move |_| ui.open_modal(Modal::DeleteStorage { id, name: name.clone() })>
                                                {icon(Icon::Trash)}
                                            </button>
                                        }
                                    })}
                                </td>
                            </tr>
                                }
                            }
                        </For>
                    </tbody>
                </table>
            </section>
        </div>
    }
}

/// Storages › "Add a storage" / "Edit": the storage form in a dialog, opened from the page header
/// or a row's Edit button. Test and save errors stay in the dialog next to the form, so nothing
/// typed is lost; on success the dialog closes and the storages list reloads.
#[component]
pub fn StorageFormDialog(editing: Option<AdminStorage>) -> impl IntoView {
    let ui = ui();
    let users = RwSignal::new(Vec::<User>::new());
    wasm_bindgen_futures::spawn_local(async move {
        match api::get_json::<Vec<User>>("/api/users").await {
            Ok(list) => {
                let _ = users.try_set(list);
            }
            Err(err) => ui.say(err),
        }
    });

    let is_edit = editing.is_some();
    let editing = RwSignal::new(editing);
    let init = editing.get_untracked();
    let name = RwSignal::new(init.as_ref().map(|s| s.name.clone()).unwrap_or_default());
    let endpoint = RwSignal::new(
        init.as_ref()
            .map(|s| s.endpoint.clone())
            .unwrap_or_default(),
    );
    let region = RwSignal::new(init.as_ref().map(|s| s.region.clone()).unwrap_or_default());
    let bucket = RwSignal::new(init.as_ref().map(|s| s.bucket.clone()).unwrap_or_default());
    let prefix = RwSignal::new(init.as_ref().map(|s| s.prefix.clone()).unwrap_or_default());
    let access_key = RwSignal::new(String::new());
    let secret_key = RwSignal::new(String::new());
    let path_style = RwSignal::new(init.as_ref().is_none_or(|s| s.path_style));
    let enabled = RwSignal::new(init.as_ref().is_none_or(|s| s.enabled));
    let is_default = RwSignal::new(init.as_ref().is_some_and(|s| s.is_default));
    let grant_all = RwSignal::new(!is_edit);
    let access_ids = RwSignal::new(
        init.as_ref()
            .map(|s| s.user_ids.clone())
            .unwrap_or_default(),
    );
    let test = RwSignal::new(None::<StorageTestResponse>);
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let first = NodeRef::<leptos::html::Input>::new();
    crate::modal::focus_on_load(first, false);

    // The request body both Test and Save send; for the built-in disk the S3 fields stay empty
    // and the server ignores them. Keys left out mean "keep the saved ones" when editing.
    let body = move || {
        serde_json::json!({
            "name": name.get_untracked().trim(),
            "endpoint": endpoint.get_untracked().trim(),
            "region": region.get_untracked().trim(),
            "bucket": bucket.get_untracked().trim(),
            "prefix": prefix.get_untracked().trim(),
            "access_key_id": access_key.get_untracked().trim(),
            "secret_access_key": secret_key.get_untracked().trim(),
            "path_style": path_style.get_untracked(),
            "enabled": enabled.get_untracked(),
            "is_default": is_default.get_untracked(),
            "grant_all": grant_all.get_untracked(),
            "user_ids": access_ids.get_untracked(),
        })
    };

    let run_test = move |_| {
        let target = editing
            .get_untracked()
            .map(|s| format!("/api/admin/storages/{}/test", s.id));
        let payload = body();
        error.set(String::new());
        wasm_bindgen_futures::spawn_local(async move {
            let url = target.unwrap_or_else(|| "/api/admin/storages/test".to_string());
            match api::json::<StorageTestResponse>("POST", &url, &payload).await {
                Ok(result) => {
                    let _ = test.try_set(Some(result));
                }
                Err(err) => {
                    let _ = error.try_set(err);
                }
            }
        });
    };

    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let id = editing.get_untracked().map(|s| s.id);
        let payload = body();
        busy.set(true);
        error.set(String::new());
        wasm_bindgen_futures::spawn_local(async move {
            let done = match id {
                Some(id) => {
                    api::call("PUT", &format!("/api/admin/storages/{id}"), Some(&payload)).await
                }
                None => api::call("POST", "/api/admin/storages", Some(&payload)).await,
            };
            match done {
                Ok(()) => {
                    ui.say(if id.is_some() {
                        t("The storage was saved.")
                    } else {
                        t("The storage was added.")
                    });
                    ui.close_modal();
                    ui.refresh();
                    // The Drive picker reads the same list through /api/storages.
                    let _ = crate::storage::refresh().await;
                }
                Err(err) => {
                    let _ = error.try_set(err);
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    let s3_fields = move || !editing.get().is_some_and(|s| s.builtin);
    let keep_keys = move || editing.get().is_some_and(|s| s.kind == "s3" && s.has_keys);
    let can_save = move || {
        let base = !name.get().trim().is_empty();
        if s3_fields() {
            let keys = if editing.get().is_some() {
                access_key.get().trim().is_empty() == secret_key.get().trim().is_empty()
            } else {
                !access_key.get().trim().is_empty() && !secret_key.get().trim().is_empty()
            };
            base && !bucket.get().trim().is_empty() && !endpoint.get().trim().is_empty() && keys
        } else {
            base
        }
    };
    let title = if is_edit {
        t("Edit storage")
    } else {
        t("Add a storage")
    };

    view! {
            <Dialog title=title.into() wide=true>
    <form class="dialog-body admin-form storages-form person-form" on:submit=save>
                            <label class="form-field"><span class="field-label">{t("Name")}</span>
                                <input class="field" node_ref=first placeholder=t("Hetzner bucket") autocomplete="off" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) /></label>
                            <Show when=s3_fields>
                                <label class="form-field"><span class="field-label">{t("Endpoint")}</span>
                                    <input class="field" placeholder=t("s3.example.eu") autocomplete="off" spellcheck="false" prop:value=move || endpoint.get() on:input=move |ev| endpoint.set(event_target_value(&ev)) /></label>
                                <label class="form-field"><span class="field-label">{t("Bucket")}</span>
                                    <input class="field" placeholder=t("my-bucket") autocomplete="off" spellcheck="false" prop:value=move || bucket.get() on:input=move |ev| bucket.set(event_target_value(&ev)) /></label>
                                <label class="form-field"><span class="field-label">{t("Region (optional)")}</span>
                                    <input class="field" placeholder=t("Region (optional)") autocomplete="off" spellcheck="false" prop:value=move || region.get() on:input=move |ev| region.set(event_target_value(&ev)) /></label>
                                <label class="form-field"><span class="field-label">{t("Prefix (optional)")}</span>
                                    <input class="field" placeholder=t("Prefix (optional)") autocomplete="off" spellcheck="false" prop:value=move || prefix.get() on:input=move |ev| prefix.set(event_target_value(&ev)) /></label>
                                <label class="form-field"><span class="field-label">{t("Access key")}</span>
                                    <input class="field" placeholder=move || if keep_keys() { t("Leave out to keep the saved key") } else { t("Access key") } autocomplete="off" spellcheck="false" prop:value=move || access_key.get() on:input=move |ev| access_key.set(event_target_value(&ev)) /></label>
                                <label class="form-field"><span class="field-label">{t("Secret key")}</span>
                                    <input class="field" type="password" placeholder=move || if keep_keys() { t("Leave out to keep the saved key") } else { t("Secret key") } autocomplete="new-password" prop:value=move || secret_key.get() on:input=move |ev| secret_key.set(event_target_value(&ev)) /></label>
                                <label class="check mailbox-check">
                                    <input type="checkbox" prop:checked=move || path_style.get() on:change=move |ev| path_style.set(event_target_checked(&ev)) />
                                    <span>{t("Address buckets in the path (path-style); leave out for most providers")}</span>
                                </label>
                            </Show>
                            <label class="check mailbox-check">
                                <input type="checkbox" prop:checked=move || enabled.get() on:change=move |ev| enabled.set(event_target_checked(&ev)) />
                                <span>{t("Enabled: people may put files here")}</span>
                            </label>
                            <label class="check mailbox-check">
                                <input type="checkbox" prop:checked=move || is_default.get() on:change=move |ev| is_default.set(event_target_checked(&ev)) />
                                <span>{t("New people start here (their home storage)")}</span>
                            </label>
                            <Show when=s3_fields>
                                <label class="check mailbox-check">
                                    <input type="checkbox" prop:checked=move || grant_all.get() on:change=move |ev| grant_all.set(event_target_checked(&ev)) />
                                    <span>{t("Everyone may use this storage")}</span>
                                </label>
                                <Show when=move || !grant_all.get()>
                                    <fieldset class="storages-access">
                                        <legend>{t("Who may use it")}</legend>
                                        <For each=move || users.get() key=|u| u.id let(user)>
                                            <label class="check">
                                                <input type="checkbox" prop:checked=move || access_ids.get().contains(&user.id)
                                                    on:change=move |ev| {
                                                        let checked = event_target_checked(&ev);
                                                        access_ids.update(|ids| {
                                                            if checked { if !ids.contains(&user.id) { ids.push(user.id); } }
                                                            else { ids.retain(|id| *id != user.id); }
                                                        });
                                                    } />
                                                <span class="avatar">{initials(&user.display_name)}</span>
                                                <span>{user.display_name.clone()}<span class="muted">{user.username.clone()}</span></span>
                                            </label>
                                        </For>
                                    </fieldset>
                                </Show>
                            </Show>
                            <footer>
                                <button type="button" class="button" on:click=move |_| ui.close_modal()>{t("Cancel")}</button>
                                <button type="button" class="button" disabled=move || busy.get() on:click=run_test>{t("Test connection")}</button>
                                <button type="submit" class="button primary" disabled=move || busy.get() || !can_save()>
                                    {move || if editing.get().is_some() { ().into_any() } else { icon(Icon::Plus).into_any() }}<span>{move || if editing.get().is_some() { t("Save") } else { t("Add") }}</span>
                                </button>
                            </footer>
                            {move || (!error.get().is_empty()).then(|| view! { <p class="form-error" role="alert">{error.get()}</p> })}
                            {move || test.get().map(|result| {
                                if result.ok {
                                    view! { <p class="muted">{result.message}</p> }.into_any()
                                } else {
                                    view! { <p class="form-error">{tf("The bucket did not answer: {message}", &[("message", &result.message)])}</p> }.into_any()
                                }
                            })}
                        </form>
            </Dialog>
        }
}
