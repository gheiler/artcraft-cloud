//! Mail: the Stalwart server the super admin connects (Mail page), each person's email address and
//! mailbox (People › Email), and the signed-in person's own account (Settings › Account).
//!
//! The server keeps the admin credential and every mailbox password sealed; none of them reaches
//! this page. MailCraft gets a short-lived token instead (`/api/mail/mailcraft.js`).

use artcraft_cloud_types::{
    MailClient, MailConfig, MailDomain, MailSetupStatus, MailTest, PasswordChanged, User, UserMail,
};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;
use crate::i18n::{t, tf};
use crate::icons::{icon, Icon};
use crate::modal::Dialog;
use crate::route::Route;
use crate::ui::ui;

/// The part after `@`, lower case, when `email` looks like an address.
pub fn domain_of(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    (!local.is_empty() && domain.contains('.')).then(|| domain.to_ascii_lowercase())
}

/// Domain names the mail server serves (admins see names only).
pub fn served_domains() -> RwSignal<Vec<String>> {
    let served = RwSignal::new(Vec::<String>::new());
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(list) = api::get_json::<Vec<MailDomain>>("/api/mail/domains").await {
            let _ = served.try_set(list.into_iter().map(|d| d.name).collect());
        }
    });
    served
}

#[component]
pub fn MailPage() -> impl IntoView {
    let ui = ui();
    let config = RwSignal::new(MailConfig::default());
    let base_url = RwSignal::new(String::new());
    let auth = RwSignal::new(String::from("bearer"));
    let create_key = RwSignal::new(true);
    let public_host = RwSignal::new(String::new());
    let username = RwSignal::new(String::new());
    let secret = RwSignal::new(String::new());
    let test = RwSignal::new(None::<MailTest>);
    let testing = RwSignal::new(false);
    let domains = RwSignal::new(Vec::<MailDomain>::new());
    let new_domain = RwSignal::new(String::new());
    let tick = RwSignal::new(0u32);
    let setup = RwSignal::new(None::<MailSetupStatus>);
    let confirm = RwSignal::new(false);
    let load_setup = move || {
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(status) = api::get_json::<MailSetupStatus>("/api/mail/setup").await {
                let _ = setup.try_set(Some(status));
            }
        });
    };
    let reload_config = RwSignal::new(0u32);
    let load_domains = move || {
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<Vec<MailDomain>>("/api/mail/domains").await {
                Ok(list) => {
                    let _ = domains.try_set(list);
                }
                Err(err) => {
                    let _ = domains.try_set(Vec::new());
                    if config.with_untracked(|c| !c.base_url.is_empty()) {
                        ui.say(err);
                    }
                }
            }
        });
    };
    Effect::new(move |_| {
        tick.get();
        reload_config.get();
        load_setup();
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<MailConfig>("/api/mail/config").await {
                Ok(c) => {
                    let _ = base_url.try_set(c.base_url.clone());
                    let _ = public_host.try_set(c.public_host.clone());
                    let _ = auth.try_set(if c.auth.is_empty() {
                        "bearer".into()
                    } else {
                        c.auth.clone()
                    });
                    let _ = username.try_set(c.username.clone());
                    let configured = !c.base_url.is_empty();
                    let _ = config.try_set(c);
                    if configured {
                        load_domains();
                    }
                }
                Err(err) => ui.say(err),
            }
        });
    });
    let run_test = move || {
        let _ = testing.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let result =
                api::json::<MailTest>("POST", "/api/mail/test", &serde_json::json!({})).await;
            let _ = testing.try_set(false);
            match result {
                Ok(result) => {
                    let _ = test.try_set(Some(result));
                }
                Err(err) => {
                    let _ = test.try_set(Some(MailTest {
                        ok: false,
                        message: err,
                        ..MailTest::default()
                    }));
                }
            }
        });
    };
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let body = serde_json::json!({
            "base_url": base_url.get_untracked().trim(),
            "auth": auth.get_untracked(),
            "username": username.get_untracked().trim(),
            "secret": Some(secret.get_untracked()).filter(|s| !s.is_empty()),
            "create_api_key": auth.get_untracked() == "basic" && create_key.get_untracked(),
            "public_host": public_host.get_untracked().trim(),
        });
        let made_key = auth.get_untracked() == "basic" && create_key.get_untracked();
        wasm_bindgen_futures::spawn_local(async move {
            match api::json::<MailConfig>("PUT", "/api/mail/config", &body).await {
                Ok(saved) => {
                    let _ = secret.try_set(String::new());
                    if made_key && saved.auth == "bearer" {
                        ui.say(t(
                            "API key created and stored. The admin password was not kept.",
                        ));
                    } else {
                        ui.say(t("Mail server saved."));
                    }
                    let _ = tick.try_update(|n| *n += 1);
                    run_test();
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let disconnect = move |_| {
        wasm_bindgen_futures::spawn_local(async move {
            match api::delete("/api/mail/config").await {
                Ok(()) => {
                    let _ = test.try_set(None);
                    let _ = domains.try_set(Vec::new());
                    ui.say(t("Disconnected. Mailboxes stay on the mail server; people keep their email addresses."));
                    let _ = tick.try_update(|n| *n += 1);
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let add_domain = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let name = new_domain.get_untracked();
        wasm_bindgen_futures::spawn_local(async move {
            match api::post_json::<_, MailDomain>(
                "/api/mail/domains",
                &serde_json::json!({"name": name.trim()}),
            )
            .await
            {
                Ok(domain) => {
                    let _ = new_domain.try_set(String::new());
                    ui.say(tf(
                        "{domain} added. Publish its DNS records below.",
                        &[("domain", &domain.name)],
                    ));
                    load_domains();
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let configured = move || config.with(|c| !c.base_url.is_empty());
    // A stored secret counts only for the sign-in kind it was saved with.
    let stored = move || config.with(|c| c.has_secret && c.auth == auth.get());
    let suggested = move || config.with(|c| c.suggested_url.clone());
    view! {
        <section class="drive settings-page mail-page">
            <header class="toolbar"><nav class="crumbs"><span class="crumb">{t("Mail")}</span></nav></header>
            <p class="muted intro">{t("Connect a Stalwart mail server. People whose email address is on one of its domains can get a mailbox there. MailCraft opens it without asking for a password, and other mail apps sign in with the address and the artcraftCloud password.")}</p>

            <Show when=move || config.with(|c| c.base_url.is_empty())>
                <AddMail setup=setup confirm=confirm tick=tick reload_config=reload_config />
            </Show>
            <Show when=move || config.with(|c| !c.base_url.is_empty()) && setup.with(|s| s.as_ref().is_some_and(|s| s.helper == "host"))>
                <TurnOffMail setup=setup tick=tick reload_config=reload_config />
            </Show>

            <form class="card settings-card" on:submit=save>
                <h2>{t("Mail server")}</h2>
                <div class="setting">
                    <div class="setting-text"><strong>{t("Server address")}</strong><span class="muted">{t("Stalwart's web address as this server reaches it, e.g. http://stalwart:8080 with the compose mail profile.")}</span></div>
                    <input class="field" type="url" required placeholder=move || { let s = suggested(); if s.is_empty() { "https://mail.example.com".to_string() } else { s } }
                        prop:value=move || base_url.get() on:input=move |ev| base_url.set(event_target_value(&ev)) />
                </div>
                <Show when=move || !suggested().is_empty() && base_url.get() != suggested()>
                    <div class="reaches">
                        <span class="muted">{move || tf("This server was started with ARTCRAFT_MAIL_URL={url}.", &[("url", &suggested())])}</span>
                        <button type="button" class="button small" on:click=move |_| base_url.set(suggested())>{t("Use it")}</button>
                    </div>
                </Show>
                <div class="setting">
                    <div class="setting-text"><strong>{t("Sign in with")}</strong><span class="muted">{t("An API key from Stalwart is recommended: in Stalwart's admin open Account › Credentials › API Keys, create one with the permissions set to Inherit, and paste it. Or sign in once with Stalwart's administrator and let artcraftCloud make the key. With the cloud-init recipe this is already done.")}</span></div>
                    <select class="field narrow" aria-label=t("Sign in with") on:change=move |ev| auth.set(event_target_value(&ev))>
                        <option value="bearer" prop:selected=move || auth.get() == "bearer">{t("API key (recommended)")}</option>
                        <option value="basic" prop:selected=move || auth.get() == "basic">{t("Admin account (fallback)")}</option>
                    </select>
                </div>
                <Show when=move || auth.get() == "basic">
                    <div class="setting">
                        <div class="setting-text"><strong>{t("Admin account")}</strong><span class="muted">{t("Stalwart's own administrator, e.g. admin@example.com. It is not your artcraftCloud login: the two are separate accounts. The cloud-init recipe saves it in /root/artcraft-mail-admin.txt.")}</span></div>
                        <input class="field" autocomplete="off" required placeholder="admin@example.com" prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev)) />
                    </div>
                    <label class="check key-check">
                        <input type="checkbox" prop:checked=move || create_key.get() on:change=move |ev| create_key.set(event_target_checked(&ev)) />
                        <span>{t("Use this login once to create an API key, and store only the key (recommended)")}</span>
                    </label>
                    <Show when=move || !create_key.get()>
                        <p class="muted fallback-note">{t("The admin password is then kept on this server (encrypted). An API key can be revoked on its own without changing the admin password.")}</p>
                    </Show>
                </Show>
                <div class="setting">
                    <div class="setting-text">
                        <strong>{move || if auth.get() == "basic" { t("Password") } else { t("API key") }}</strong>
                        <span class="muted">{move || if auth.get() == "basic" && create_key.get() { t("Used once to create the API key, then forgotten.") } else if stored() { t("Stored encrypted and never shown. Leave empty to keep it.") } else { t("Stored encrypted on this server and never shown again.") }}</span>
                    </div>
                    <input class="field" type="password" autocomplete="new-password"
                        placeholder=move || if stored() { "••••••••••" } else { "" }
                        prop:value=move || secret.get() on:input=move |ev| secret.set(event_target_value(&ev)) />
                </div>
                <div class="setting">
                    <div class="setting-text"><strong>{t("Mail host for other apps")}</strong><span class="muted">{t("What people enter as IMAP and SMTP server in other mail apps. Leave empty to use the MX host of their domain.")}</span></div>
                    <input class="field" autocomplete="off" placeholder="mail.example.com" prop:value=move || public_host.get() on:input=move |ev| public_host.set(event_target_value(&ev)) />
                </div>
                <div class="form-actions">
                    <Show when=configured>
                        // On a recipe server, "Turn off mail" above also stops the mail server.
                        <Show when=move || !setup.with(|s| s.as_ref().is_some_and(|s| s.helper == "host"))>
                            <button type="button" class="button danger" on:click=disconnect>{t("Disconnect")}</button>
                        </Show>
                        <button type="button" class="button" disabled=move || testing.get() on:click=move |_| run_test()>{move || if testing.get() { t("Testing…") } else { t("Test connection") }}</button>
                    </Show>
                    <button type="submit" class="button primary" disabled=move || base_url.get().trim().is_empty() || (!stored() && secret.get().is_empty())>{t("Save")}</button>
                </div>
                {move || test.get().map(|result| view! {
                    <p class="test-result" class:ok=result.ok class:bad=!result.ok role="status">
                        <strong>{if result.ok { t("Connected.") } else { t("Not connected.") }}</strong>" "{result.message.clone()}
                    </p>
                })}
            </form>

            <section class="card settings-card">
                <div class="files-head">
                    <h2>{t("Domains")}</h2>
                    <form class="form-row" on:submit=add_domain>
                        <input class="field" placeholder="example.com" disabled=move || !configured() prop:value=move || new_domain.get() on:input=move |ev| new_domain.set(event_target_value(&ev)) />
                        <button type="submit" class="button" disabled=move || !configured() || !new_domain.get().contains('.')>{icon(Icon::Plus)}<span>{t("Add domain")}</span></button>
                    </form>
                </div>
                <Show when=move || domains.get().is_empty()>
                    <p class="empty">{move || if configured() { t("The mail server has no domains yet. Add the one your addresses end in.") } else { t("Connect a mail server first.") }}</p>
                </Show>
                <For each=move || domains.get() key=|d| (d.id.clone(), d.records.len()) let(domain)>
                    <details class="domain">
                        <summary><strong>{domain.name.clone()}</strong><span class="muted">{tf("{count} DNS records", &[("count", &domain.records.len().to_string())])}</span></summary>
                        <p class="muted">{t("Publish these at your DNS provider so mail reaches this server and is trusted by others.")}</p>
                        {dns_table(domain.records.iter().filter(|r| !r.purpose.is_empty()).cloned().collect())}
                        {
                            let rest: Vec<_> = domain.records.iter().filter(|r| r.purpose.is_empty()).cloned().collect();
                            (!rest.is_empty()).then(|| view! {
                                <details class="dns-more">
                                    <summary class="muted">{tf("{count} optional records (autoconfig, SRV, MTA-STS…)", &[("count", &rest.len().to_string())])}</summary>
                                    {dns_table(rest)}
                                </details>
                            })
                        }
                    </details>
                </For>
            </section>

            <section class="card settings-card">
                <h2>{t("Mailboxes")}</h2>
                <p class="muted">{t("Give someone an email address in People. When its domain is on this server, artcraftCloud creates the mailbox with the person's artcraftCloud password, so they can use other mail apps too, and changes it whenever they change theirs. MailCraft gets in with a separate app password that this server keeps sealed. Disabling a person suspends the mailbox, so no mail app can sign in or send until they are enabled again, while mail sent to them still arrives; removing a mailbox unlinks it unless you choose to delete it.")}</p>
                <p class="muted">{t("Everyone gets a mailbox by themselves: new people when they are made (their user name at the mail domain), everyone else at their next sign-in or the first time they open MailCraft. Set an email elsewhere in People to opt someone out.")}</p>
                <button type="button" class="button" on:click=move |_| ui.go(Route::People)>{icon(Icon::People)}<span>{t("Open People")}</span></button>
            </section>
        </section>
    }
}

/// Messages from older host scripts ended with "details: /var/log/artcraft-mail.log"; the page
/// offers "View details" instead, so the path is not shown.
fn without_log_path(message: &str) -> String {
    let Some(at) = message.find("details: /") else {
        return message.to_string();
    };
    let mut text = message[..at]
        .trim_end()
        .trim_end_matches([':', ';', ','])
        .trim_end()
        .to_string();
    if !text.is_empty() && !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

/// The failed state of adding or turning off mail: the error, "View details" (when the host
/// saved a log excerpt) and nothing else; the retry button follows below.
#[component]
fn MailError(setup: RwSignal<Option<MailSetupStatus>>, details: RwSignal<bool>) -> impl IntoView {
    view! {
        <p class="mail-note bad" role="alert">
            <strong>{move || if setup.with(|s| s.as_ref().is_some_and(|s| s.action == "disable")) {
                t("Mail could not be turned off.")
            } else {
                t("Mail could not be set up.")
            }}</strong>
            " "
            {move || setup.with(|s| s.as_ref().map(|s| without_log_path(&s.message)).unwrap_or_default())}
            {move || setup.with(|s| s.as_ref().is_some_and(|s| s.details)).then(|| view! {
                " "
                <button type="button" class="link-button mail-details" on:click=move |_| details.set(true)>{t("View details")}</button>
            })}
        </p>
    }
}

/// "View details": the log excerpt of the failed run, with Copy. Escape, the × or a click beside
/// the card closes it.
#[component]
fn MailLogDialog(details: RwSignal<bool>) -> impl IntoView {
    let log = RwSignal::new(None::<String>);
    let copied = RwSignal::new(false);
    Effect::new(move |_| {
        if details.get() {
            let _ = copied.try_set(false);
            wasm_bindgen_futures::spawn_local(async move {
                let text =
                    api::get_json::<artcraft_cloud_types::MailSetupLog>("/api/mail/setup/log")
                        .await
                        .map(|l| l.log)
                        .unwrap_or_default();
                let _ = log.try_set(Some(text));
            });
        }
    });
    let close = move || {
        let _ = details.try_set(false);
    };
    let escape = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() == "Escape" && details.try_get_untracked() == Some(true) {
            close();
        }
    });
    on_cleanup(move || escape.remove());
    let copy = move |_| {
        if let Some(text) = log.get_untracked() {
            crate::modal::copy_text(&text);
            let _ = copied.try_set(true);
            after(2000, move || {
                let _ = copied.try_set(false);
            });
        }
    };
    view! {
        <Show when=move || details.get()>
            <div class="overlay" on:mousedown=move |ev| {
                if ev.target() == ev.current_target() {
                    close();
                }
            }>
                <div class="dialog wide mail-log-dialog" role="dialog" aria-modal="true" aria-label=t("Mail log")>
                    <header>
                        <h2>{t("Mail log")}</h2>
                        <button type="button" class="icon-button" aria-label=t("Close") on:click=move |_| close()>{icon(Icon::Close)}</button>
                    </header>
                    <div class="dialog-body">
                        <p class="muted">{t("The end of the log of the last try, with passwords and keys removed.")}</p>
                        <pre class="mail-log" tabindex="0">{move || match log.get() {
                            None => t("Loading").to_string(),
                            Some(text) if text.trim().is_empty() => t("No details were saved for this error.").to_string(),
                            Some(text) => text,
                        }}</pre>
                        <footer>
                            <button type="button" class="button" on:click=copy disabled=move || log.get().is_none_or(|l| l.trim().is_empty())>
                                {move || if copied.get() { t("Copied") } else { t("Copy") }}
                            </button>
                            <button type="button" class="button primary" on:click=move |_| close()>{t("Close")}</button>
                        </footer>
                    </div>
                </div>
            </div>
        </Show>
    }
}

/// Asks the host every few seconds while it adds or turns off mail, and reloads the page's mail
/// server state when a run ends.
fn poll_setup(
    setup: RwSignal<Option<MailSetupStatus>>,
    tick: RwSignal<u32>,
    reload_config: RwSignal<u32>,
) {
    let polling = RwSignal::new(false);
    let again = StoredValue::new(None::<Callback<()>>);
    let check_later_again = move || {
        if let Some(cb) = again.try_get_value().flatten() {
            cb.run(());
        }
    };
    let check_later = move || {
        if polling.get_untracked() {
            return;
        }
        let _ = polling.try_set(true);
        after(3000, move || {
            let _ = polling.try_set(false);
            if setup.is_disposed() {
                return;
            }
            wasm_bindgen_futures::spawn_local(async move {
                let status = api::get_json::<MailSetupStatus>("/api/mail/setup")
                    .await
                    .ok();
                if setup.is_disposed() {
                    return;
                }
                let Some(status) = status else {
                    // The server may be restarting; keep asking while it says it works.
                    if setup.try_with_untracked(|s| {
                        s.as_ref()
                            .is_some_and(|s| matches!(s.state.as_str(), "queued" | "running"))
                    }) == Some(true)
                    {
                        check_later_again();
                    }
                    return;
                };
                let ended = matches!(status.state.as_str(), "done" | "failed");
                let working = matches!(status.state.as_str(), "queued" | "running");
                let _ = setup.try_set(Some(status));
                if ended {
                    let _ = reload_config.try_update(|n| *n += 1);
                    let _ = tick.try_update(|n| *n += 1);
                }
                if working {
                    check_later_again();
                }
            });
        });
    };
    let _ = again.try_set_value(Some(Callback::new(move |()| check_later())));
    Effect::new(move |_| {
        if setup.with(|s| {
            s.as_ref()
                .is_some_and(|s| matches!(s.state.as_str(), "queued" | "running"))
        }) {
            check_later_again();
        }
    });
}

/// "Add mail to this server": on a server set up with the recipe, a button asks the host to set
/// mail up in the background; elsewhere the short manual steps.
#[component]
fn AddMail(
    setup: RwSignal<Option<MailSetupStatus>>,
    confirm: RwSignal<bool>,
    tick: RwSignal<u32>,
    reload_config: RwSignal<u32>,
) -> impl IntoView {
    let ui = ui();
    let starting = RwSignal::new(false);
    let details = RwSignal::new(false);
    let confirm_off = RwSignal::new(false);
    let state = move || setup.with(|s| s.as_ref().map(|s| s.state.clone()).unwrap_or_default());
    let busy = move || matches!(state().as_str(), "queued" | "running");
    poll_setup(setup, tick, reload_config);
    let start = move |_| {
        let _ = starting.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let result =
                api::json::<MailSetupStatus>("POST", "/api/mail/setup", &serde_json::json!({}))
                    .await;
            let _ = starting.try_set(false);
            let _ = confirm.try_set(false);
            match result {
                Ok(status) => {
                    let _ = setup.try_set(Some(status));
                }
                Err(err) => {
                    ui.say(err);
                    let _ = reload_config.try_update(|n| *n += 1);
                }
            }
        });
    };
    let turn_off = move |_| {
        let _ = starting.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let result =
                api::json::<MailSetupStatus>("DELETE", "/api/mail/setup", &serde_json::json!({}))
                    .await;
            let _ = starting.try_set(false);
            let _ = confirm_off.try_set(false);
            match result {
                Ok(status) => {
                    let _ = setup.try_set(Some(status));
                }
                Err(err) => ui.say(err),
            }
        });
    };
    let docs = "https://github.com/gheiler/artcraft-cloud/blob/main/docs/mail.md";
    view! {
        <section class="card settings-card mail-later">
            <h2>{t("Add mail to this server")}</h2>
            {move || {
                let status = setup.get()?;
                let host = status.helper == "host";
                let working = matches!(status.state.as_str(), "queued" | "running");
                let failed = status.state == "failed";
                let off_failed = failed && status.action == "disable";
                // Mail was turned on (or turning it off did not finish): offer to turn it off.
                let can_turn_off = host && (status.enabled || off_failed) && !status.connected;
                let domain = status.domain.clone();
                Some(view! {
                    <p class="muted">{t("No mail server is connected yet. You can add one at any time. Before you start, read the notes on spam in docs/mail.md: sending needs a static IP with reverse DNS and port 25 open.")}</p>
                    {host.then(|| view! {
                        {(!status.domain_ok).then(|| view! {
                            <p class="mail-note bad" role="status">{if domain.is_empty() {
                                t("Mail needs your own domain, and this server has none (ARTCRAFT_DOMAIN). Set a domain for this server first; then you can add mail here.").to_string()
                            } else {
                                tf("Mail needs your own domain. This server uses {domain}, which is not one, so mail cannot be added here.", &[("domain", &domain)])
                            }}</p>
                        })}
                        {working.then(|| view! {
                            <p class="mail-note" role="status">
                                {if status.action == "disable" {
                                    if status.message.is_empty() { t("Turning off mail… This can take a minute. You can leave this page.").to_string() } else { status.message.clone() }
                                } else if status.message.is_empty() { t("Setting up mail… This can take a few minutes. You can leave this page.").to_string() } else { status.message.clone() }}
                            </p>
                        })}
                        {(status.state == "done" && status.action == "disable").then(|| view! {
                            <p class="mail-note" role="status">{t("Mail is turned off. The mailboxes stay on this server; Add mail turns it on again.")}</p>
                        })}
                        {(failed && !working).then(|| view! { <MailError setup=setup details=details /> })}
                        <Show when=move || !busy() && !confirm.get() && !confirm_off.get()>
                            <div class="mail-buttons">
                                <button type="button" class="button primary" disabled=move || !setup.with(|s| s.as_ref().is_some_and(|s| s.domain_ok)) || starting.get()
                                    on:click=move |_| confirm.set(true)>{icon(Icon::Mail)}<span>{move || if state() == "failed" && setup.with(|s| s.as_ref().is_none_or(|s| s.action != "disable")) { t("Try again") } else { t("Add mail") }}</span></button>
                                {can_turn_off.then(|| view! {
                                    <button type="button" class="button danger" disabled=move || starting.get()
                                        on:click=move |_| confirm_off.set(true)>{move || if off_failed { t("Try again") } else { t("Turn off mail") }}</button>
                                })}
                            </div>
                        </Show>
                        <Show when=move || confirm.get() && !busy()>
                            <div class="mail-confirm" role="group" aria-label=t("Add mail to this server?")>
                                <strong>{t("Add mail to this server?")}</strong>
                                <p class="muted">{t("The mail server is started and set up in the background, and the mail ports (25, 465, 993) are opened. Everyone then gets a mailbox.")}</p>
                                <p class="muted">{t("Mail sent from a new or dynamic IP often lands in spam: use a static IP with reverse DNS, and make sure your provider allows port 25.")}
                                    " "<a href=docs target="_blank" rel="noopener noreferrer">{t("Read more in docs/mail.md")}</a></p>
                                <div class="form-actions">
                                    <button type="button" class="button" on:click=move |_| confirm.set(false)>{t("Cancel")}</button>
                                    <button type="button" class="button primary" disabled=move || starting.get() on:click=start>{t("Set up mail")}</button>
                                </div>
                            </div>
                        </Show>
                        <Show when=move || confirm_off.get() && !busy()>
                            <TurnOffConfirm cancel=Callback::new(move |()| confirm_off.set(false)) confirm=Callback::new(move |()| turn_off(())) busy=starting />
                        </Show>
                    })}
                    {(!host).then(|| view! {
                        {(status.helper == "outdated").then(|| view! {
                            <h3>{t("Server set up with the artcraftCloud recipe or the artcraftcloud.com wizard")}</h3>
                            <p class="muted">{t("This server's host scripts are from an older release and cannot set up mail from this page yet. docs/mail.md explains how to add mail meanwhile, and how to bring the host scripts up to date so this button appears.")}</p>
                        })}
                        <h3>{t("Server started with Docker Compose")}</h3>
                        <p class="muted">{t("In the folder with compose.yaml, start the optional Stalwart container, then finish Stalwart's own setup as docs/mail.md describes and connect it below.")}</p>
                        <pre class="command"><code>{"docker compose --profile mail up -d"}</code></pre>
                        <h3>{t("On Kubernetes")}</h3>
                        <p class="muted">{t("Turn on the chart's Stalwart (stalwart.enabled=true) or point mailUrl at your own Stalwart, then connect it below.")}</p>
                    })}
                    <p class="muted">{t("Once connected, this page lists each domain with the DNS records to publish at your DNS provider (MX, SPF, DKIM and DMARC), as the deploy wizard shows them.")}</p>
                })
            }}
            <MailLogDialog details=details />
        </section>
    }
}

/// The confirmation before turning mail off, shared by the connected and the not connected case.
#[component]
fn TurnOffConfirm(
    cancel: Callback<()>,
    confirm: Callback<()>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    view! {
        <div class="mail-confirm" role="group" aria-label=t("Turn off mail?")>
            <strong>{t("Turn off mail?")}</strong>
            <p class="muted">{t("The mail server is stopped, artcraftCloud is disconnected from it, and the mail ports (25, 465, 993) are closed. MailCraft and other mail apps cannot use the mailboxes until mail is on again.")}</p>
            <p class="muted">{t("No mail is deleted: the mailboxes and their mail stay on this server. You can turn mail on again later with Add mail.")}</p>
            <div class="form-actions">
                <button type="button" class="button" on:click=move |_| cancel.run(())>{t("Cancel")}</button>
                <button type="button" class="button danger-fill" disabled=move || busy.get() on:click=move |_| confirm.run(())>{t("Turn off mail")}</button>
            </div>
        </div>
    }
}

/// "Mail on this server", shown while a mail server is connected on a server whose host helper
/// can turn mail off: the super admin turns it off here, without SSH.
#[component]
fn TurnOffMail(
    setup: RwSignal<Option<MailSetupStatus>>,
    tick: RwSignal<u32>,
    reload_config: RwSignal<u32>,
) -> impl IntoView {
    let ui = ui();
    let starting = RwSignal::new(false);
    let details = RwSignal::new(false);
    let confirm_off = RwSignal::new(false);
    poll_setup(setup, tick, reload_config);
    let turn_off = move |()| {
        let _ = starting.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let result =
                api::json::<MailSetupStatus>("DELETE", "/api/mail/setup", &serde_json::json!({}))
                    .await;
            let _ = starting.try_set(false);
            let _ = confirm_off.try_set(false);
            match result {
                Ok(status) => {
                    let _ = setup.try_set(Some(status));
                    let _ = reload_config.try_update(|n| *n += 1);
                }
                Err(err) => ui.say(err),
            }
        });
    };
    view! {
        <section class="card settings-card mail-later mail-on">
            <h2>{t("Mail on this server")}</h2>
            <p class="muted">{t("A mail server is connected. You can turn mail off here; the mailboxes and their mail stay on this server, and you can turn mail on again later.")}</p>
            {move || {
                let status = setup.get().unwrap_or_default();
                let working = matches!(status.state.as_str(), "queued" | "running");
                let failed = status.state == "failed" && status.action == "disable";
                view! {
                    {working.then(|| view! {
                        <p class="mail-note" role="status">
                            {if status.message.is_empty() { t("Turning off mail… This can take a minute. You can leave this page.").to_string() } else { status.message.clone() }}
                        </p>
                    })}
                    {failed.then(|| view! { <MailError setup=setup details=details /> })}
                    <Show when=move || !confirm_off.get() && !setup.with(|s| s.as_ref().is_some_and(|s| matches!(s.state.as_str(), "queued" | "running")))>
                        <div class="mail-buttons">
                            <button type="button" class="button danger" disabled=move || starting.get()
                                on:click=move |_| confirm_off.set(true)>{if failed { t("Try again") } else { t("Turn off mail") }}</button>
                        </div>
                    </Show>
                    <Show when=move || confirm_off.get()>
                        <TurnOffConfirm cancel=Callback::new(move |()| confirm_off.set(false)) confirm=Callback::new(turn_off) busy=starting />
                    </Show>
                }
            }}
            <MailLogDialog details=details />
        </section>
    }
}

fn after(ms: i32, run: impl FnOnce() + 'static) {
    let callback = wasm_bindgen::closure::Closure::once_into_js(run);
    if let Some(window) = web_sys::window() {
        let _ = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms);
    }
}

fn dns_table(records: Vec<artcraft_cloud_types::DnsRecord>) -> impl IntoView {
    view! {
        <table class="dns-table">
            <thead><tr><th>{t("Purpose")}</th><th>{t("Name")}</th><th>{t("Type")}</th><th>{t("Value")}</th></tr></thead>
            <tbody>
                {records.into_iter().map(|record| view! {
                    <tr>
                        <td>{if record.purpose.is_empty() { "—".to_string() } else { record.purpose }}</td>
                        <td><code>{record.name}</code></td>
                        <td>{record.kind}</td>
                        <td><code class="dns-value">{record.value}</code></td>
                    </tr>
                }).collect_view()}
            </tbody>
        </table>
    }
}

/// People › Email: an address, and the mailbox on the mail server.
#[component]
pub fn UserEmailDialog(id: i64, username: String) -> impl IntoView {
    let ui = ui();
    let state = RwSignal::new(None::<UserMail>);
    let email = RwSignal::new(String::new());
    let create = RwSignal::new(true);
    let deleting = RwSignal::new(false);
    let confirm = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let served = served_domains();
    let load = move || {
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<UserMail>(&format!("/api/users/{id}/mail")).await {
                Ok(mail) => {
                    let _ = email.try_set(mail.email.clone().unwrap_or_default());
                    let _ = state.try_set(Some(mail));
                }
                Err(err) => ui.say(err),
            }
        });
    };
    load();
    let linked = move || state.with(|s| s.as_ref().and_then(|s| s.mailbox.clone()));
    let configured = move || state.with(|s| s.as_ref().is_some_and(|s| s.configured));
    let domain_served =
        move || domain_of(&email.get()).is_some_and(|d| served.with(|list| list.contains(&d)));
    let finish = move |result: Result<UserMail, String>, done: String| {
        let _ = busy.try_set(false);
        match result {
            Ok(mail) => {
                ui.say(done);
                let _ = email.try_set(mail.email.clone().unwrap_or_default());
                let _ = state.try_set(Some(mail));
                let _ = deleting.try_set(false);
                let _ = confirm.try_set(String::new());
                ui.refresh();
            }
            Err(err) => ui.say(err),
        }
    };
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let address = email.get_untracked().trim().to_string();
        let make = create.get_untracked() && domain_served() && linked().is_none();
        let _ = busy.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let body = serde_json::json!({"email": Some(address.clone()).filter(|a| !a.is_empty()), "create_mailbox": make});
            let result =
                api::json::<UserMail>("PUT", &format!("/api/users/{id}/email"), &body).await;
            let done = if make {
                tf("Mailbox {address} created.", &[("address", &address)])
            } else {
                t("Email saved.").to_string()
            };
            finish(result, done);
        });
    };
    let remove = move |delete: bool| {
        let typed = confirm.get_untracked();
        let _ = busy.try_set(true);
        wasm_bindgen_futures::spawn_local(async move {
            let body = serde_json::json!({"delete": delete, "confirm": typed});
            let result =
                api::json::<UserMail>("DELETE", &format!("/api/users/{id}/mailbox"), &body).await;
            let done = if delete {
                t("Mailbox deleted from the mail server.")
            } else {
                t("Mailbox unlinked. It is still on the mail server.")
            };
            finish(result, done.to_string());
        });
    };
    view! {
        <Dialog title=tf("Email for {username}", &[("username", &username)]) wide=true>
            <form class="dialog-body" on:submit=save>
                <label class="stack">
                    <span>{t("Email address")}</span>
                    <input class="field" type="email" autocomplete="off" placeholder="name@example.com" disabled=move || linked().is_some()
                        prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) />
                </label>
                <Show when=move || linked().is_none()>
                    {move || if !configured() {
                        view! { <p class="muted">{t("No mail server is connected, so only the address is kept.")}</p> }.into_any()
                    } else if domain_served() {
                        view! {
                            <label class="check">
                                <input type="checkbox" prop:checked=move || create.get() on:change=move |ev| create.set(event_target_checked(&ev)) />
                                <span>{t("Create a mailbox for this address on the mail server")}</span>
                            </label>
                        }.into_any()
                    } else if domain_of(&email.get()).is_some() {
                        view! { <p class="muted">{t("The mail server does not serve this domain, so only the address is kept.")}</p> }.into_any()
                    } else {
                        ().into_any()
                    }}
                </Show>
                <Show when=move || linked().is_some()>
                    <div class="mailbox-box">
                        <p><span class="badge primary">{icon(Icon::Mail)}{t("Mailbox")}</span>" "<strong>{move || linked().unwrap_or_default()}</strong></p>
                        <p class="muted">{t("MailCraft opens this mailbox for them. To change the address, unlink the mailbox first.")}</p>
                        <Show when=move || !deleting.get()>
                            <div class="form-actions">
                                <button type="button" class="button" disabled=move || busy.get() on:click=move |_| remove(false)>{t("Unlink mailbox")}</button>
                                <button type="button" class="button danger" on:click=move |_| deleting.set(true)>{t("Delete mailbox…")}</button>
                            </div>
                        </Show>
                        <Show when=move || deleting.get()>
                            <div class="danger-zone">
                                <p>{move || tf("This deletes {address} and all of its mail on the mail server. It cannot be undone. Type the address to confirm.", &[("address", &linked().unwrap_or_default())])}</p>
                                <input class="field" autocomplete="off" aria-label=t("Address to confirm") prop:value=move || confirm.get() on:input=move |ev| confirm.set(event_target_value(&ev)) />
                                <div class="form-actions">
                                    <button type="button" class="button" on:click=move |_| { deleting.set(false); confirm.set(String::new()); }>{t("Cancel")}</button>
                                    <button type="button" class="button danger" disabled=move || busy.get() || !confirm.get().trim().eq_ignore_ascii_case(&linked().unwrap_or_default())
                                        on:click=move |_| remove(true)>{t("Delete mailbox and mail")}</button>
                                </div>
                            </div>
                        </Show>
                    </div>
                </Show>
                <footer>
                    <button type="button" class="button" on:click=move |_| ui.close_modal()>{t("Close")}</button>
                    <Show when=move || linked().is_none()>
                        <button type="submit" class="button primary" disabled=move || busy.get() || state.get().is_none()>
                            {move || if create.get() && domain_served() && configured() { t("Save and create mailbox") } else { t("Save") }}
                        </button>
                    </Show>
                </footer>
            </form>
        </Dialog>
    }
}

/// Settings › Account: who is signed in, their address, and a new password.
#[component]
pub fn AccountCard() -> impl IntoView {
    let ui = ui();
    let current = RwSignal::new(String::new());
    let next = RwSignal::new(String::new());
    let again = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let mail = RwSignal::new(None::<UserMail>);
    let load = move || {
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(me) = api::get_json::<UserMail>("/api/mail/me").await {
                let _ = mail.try_set(Some(me));
            }
        })
    };
    load();
    let user = move || {
        ui.user
            .get()
            .map(|u: User| (u.display_name, u.username))
            .unwrap_or_default()
    };
    let mismatch = move || !again.get().is_empty() && again.get() != next.get();
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if next.get_untracked() != again.get_untracked() {
            return;
        }
        let body =
            serde_json::json!({"current": current.get_untracked(), "next": next.get_untracked()});
        let _ = busy.try_set(true);
        let _ = error.try_set(String::new());
        wasm_bindgen_futures::spawn_local(async move {
            let result = api::json::<PasswordChanged>("POST", "/api/me/password", &body).await;
            let _ = busy.try_set(false);
            match result {
                Ok(done) => {
                    let _ = current.try_set(String::new());
                    let _ = next.try_set(String::new());
                    let _ = again.try_set(String::new());
                    match done.mail.as_str() {
                        "synced" => ui.say(t("Password changed for artcraftCloud and your mailbox. You were signed out everywhere else.")),
                        "failed" => ui.say(t("Password changed for artcraftCloud, but not yet for your mailbox. See Other mail apps below.")),
                        _ => ui.say(t("Password changed. You were signed out everywhere else.")),
                    }
                    load();
                }
                Err(err) => {
                    let message = if err.contains("current password") {
                        t("The current password is not right.").to_string()
                    } else if err.contains("too many") {
                        t("Too many tries. Wait a few minutes and try again.").to_string()
                    } else if err.contains("same as the current") {
                        t("The new password is the same as the current one.").to_string()
                    } else {
                        err
                    };
                    let _ = error.try_set(message);
                }
            }
        });
    };
    view! {
        <div class="card settings-card account-card">
            <h2>{t("Account")}</h2>
            <div class="setting">
                <div class="setting-text"><strong>{move || user().0}</strong><span class="muted">{move || user().1}</span></div>
                {move || mail.get().and_then(|m| m.email.clone().map(|email| (email, m.mailbox.is_some()))).map(|(email, mailbox)| view! {
                    <span class="account-mail">{icon(Icon::Mail)}<span>{email}</span>
                        {mailbox.then(|| view! { <button type="button" class="button small" on:click=move |_| ui.go(Route::New { app: "mailcraft".into(), folder: String::new() })>{t("Open MailCraft")}</button> })}
                    </span>
                })}
            </div>
            <form class="password-form" on:submit=submit>
                <div class="setting">
                    <div class="setting-text"><strong>{t("Change password")}</strong><span class="muted">{t("At least 10 characters. Your other sessions are signed out.")}</span></div>
                </div>
                <input type="text" class="sr-only" autocomplete="username" prop:value=move || user().1 readonly tabindex="-1" aria-hidden="true" />
                <div class="password-fields">
                    <label class="stack"><span>{t("Current password")}</span>
                        <input class="field" type="password" autocomplete="current-password" required prop:value=move || current.get() on:input=move |ev| { current.set(event_target_value(&ev)); error.set(String::new()); } /></label>
                    <label class="stack"><span>{t("New password")}</span>
                        <input class="field" type="password" autocomplete="new-password" minlength="10" required prop:value=move || next.get() on:input=move |ev| { next.set(event_target_value(&ev)); error.set(String::new()); } /></label>
                    <label class="stack"><span>{t("Confirm new password")}</span>
                        <input class="field" type="password" autocomplete="new-password" required class:invalid=mismatch prop:value=move || again.get() on:input=move |ev| { again.set(event_target_value(&ev)); error.set(String::new()); } /></label>
                </div>
                <Show when=mismatch><p class="form-error" role="alert">{t("The new passwords do not match.")}</p></Show>
                <Show when=move || !error.get().is_empty()><p class="form-error" role="alert">{move || error.get()}</p></Show>
                <div class="form-actions">
                    <button type="submit" class="button primary" disabled=move || busy.get() || current.get().is_empty() || next.get().chars().count() < 10 || next.get() != again.get()>
                        {icon(Icon::Key)}<span>{t("Change password")}</span>
                    </button>
                </div>
            </form>
            {move || mail.get().and_then(|m| m.client.clone().map(|client| (client, m.password_sync.clone(), m.sync_error.clone()))).map(|(client, sync, sync_error)| view! { <MailClientInfo client sync sync_error /> })}
        </div>
    }
}

/// IMAP/SMTP settings for other mail apps, and whether the mailbox has the password yet.
#[component]
fn MailClientInfo(client: MailClient, sync: String, sync_error: Option<String>) -> impl IntoView {
    let host = if client.host.is_empty() {
        t("Ask your administrator").to_string()
    } else {
        client.host.clone()
    };
    let row = |label: &'static str, value: String| {
        view! { <tr><th scope="row">{label}</th><td><code>{value}</code></td></tr> }
    };
    view! {
        <div class="mail-client">
            <div class="setting-text"><strong>{t("Other mail apps")}</strong><span class="muted">{t("Your mailbox works in any IMAP mail app (Thunderbird, Apple Mail, Outlook, phones) with your email address and your artcraftCloud password.")}</span></div>
            {match sync.as_str() {
                "pending" => Some(view! { <p class="sync-note" role="status">{t("Your mailbox gets your artcraftCloud password the next time you sign in or change it. Until then other mail apps cannot sign in; MailCraft works already.")}</p> }.into_any()),
                "failed" => Some(view! { <p class="sync-note bad" role="alert">{tf("Your last password change has not reached the mail server yet ({error}). Other mail apps still use your previous password; artcraftCloud keeps retrying every few minutes and at your next sign-in.", &[("error", &sync_error.unwrap_or_default())])}</p> }.into_any()),
                _ => None,
            }}
            <table class="client-table">
                <tbody>
                    {row(t("Server"), host)}
                    {row(t("Username"), client.username.clone())}
                    {row(t("Password"), t("Your artcraftCloud password").to_string())}
                    {row(t("Incoming (IMAP)"), tf("port {port}, SSL/TLS", &[("port", &client.imap_port.to_string())]))}
                    {row(t("Outgoing (SMTP)"), tf("port {port}, SSL/TLS (or {starttls} with STARTTLS)", &[("port", &client.smtp_port.to_string()), ("starttls", &client.smtp_starttls_port.to_string())]))}
                </tbody>
            </table>
        </div>
    }
}
