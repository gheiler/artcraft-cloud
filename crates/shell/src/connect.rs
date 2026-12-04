//! Connect to your computer: the WebDAV address, app passwords, and copy-paste steps
//! for Finder, Windows, Linux, phones, and a two-way sync tool.

use artcraft_cloud_types::{WebDavPassword, WebDavPasswordCreate};
use leptos::prelude::*;

use crate::api;
use crate::i18n::{t, tf};
use crate::icons::{icon, Icon};
use crate::modal;
use crate::ui::ui;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Mac,
    Windows,
    Linux,
    Ios,
    Android,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Mac => t("macOS"),
            Tab::Windows => t("Windows"),
            Tab::Linux => t("Linux"),
            Tab::Ios => t("iPhone and iPad"),
            Tab::Android => t("Android"),
        }
    }
}

fn dav_urls() -> (String, String, bool) {
    let origin = web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .unwrap_or_else(|| "https://your-server".into());
    let https = format!("{}/dav/", origin.trim_end_matches('/'));
    let davs = https
        .replacen("https://", "davs://", 1)
        .replacen("http://", "dav://", 1);
    (https, davs, origin.starts_with("https://"))
}

fn username() -> String {
    ui().user
        .get_untracked()
        .map(|u| u.username)
        .unwrap_or_default()
}

fn copy(text: &str) {
    modal::copy_text(text);
    ui().say(t("Copied"));
}

fn format_day(secs: i64) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64((secs as f64) * 1000.0));
        date.to_locale_date_string("sv-SE", &js_sys::Object::new())
            .into()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        format!("{secs}")
    }
}

fn rclone_snippet(url: &str, user: &str) -> String {
    format!(
        "rclone config create artcraft webdav url {url} vendor nextcloud user {user} pass 'YOUR_APP_PASSWORD'\n# vendor nextcloud: rclone then uses file modification times (needed for bisync).\n\n# First time (creates ~/ArtcraftCloud and makes a first copy):\nmkdir -p ~/ArtcraftCloud\nrclone bisync ~/ArtcraftCloud artcraft: --resync\n\n# Every later sync:\nrclone bisync ~/ArtcraftCloud artcraft:\n\n# On rclone 1.66 or newer you can also add:\n#   --create-empty-src-dirs --compare size,modtime --resilient"
    )
}

fn davfs_snippet(url: &str, user: &str) -> String {
    format!(
        "sudo mkdir -p /mnt/artcraft\n# Put this line in /etc/davfs2/secrets (mode 600):\n# {url} {user} YOUR_APP_PASSWORD\nsudo mount -t davfs {url} /mnt/artcraft"
    )
}

fn tab_steps(tab: Tab, https: String, davs: String, user: String, davfs: String) -> AnyView {
    let davfs_copy = davfs.clone();
    match tab {
        Tab::Mac => view! {
            <ol>
                <li>{t("In Finder, open Go ▸ Connect to Server, or press Command-K.")}</li>
                <li>{tf("Paste {url} (or {https} if your Mac asks for https). Click Connect.", &[("url", &davs), ("https", &https)])}</li>
                <li>{tf("Sign in with the username {user} and an app password from this page (not your artcraftCloud password).", &[("user", &user)])}</li>
                <li>{t("Tick “Remember this password in my keychain” if you would like it saved. The folder then appears under Locations in the Finder sidebar.")}</li>
            </ol>
        }.into_any(),
        Tab::Windows => view! {
            <ol>
                <li>{t("In File Explorer, choose This PC ▸ Map network drive. For the folder, paste the WebDAV address from this page.")}</li>
                <li>{t("Tick “Connect using different credentials”. Sign in with your artcraftCloud username and an app password.")}</li>
                <li>{t("Windows only sends this password over HTTPS. The WebClient service must be running (services.msc ▸ WebClient). If mapping fails, use RaiDrive, Cyberduck or rclone instead; they are more reliable than File Explorer.")}</li>
            </ol>
        }.into_any(),
        Tab::Linux => view! {
            <div>
                <ol>
                    <li>{t("GNOME Files: Other Locations ▸ Connect to Server. KDE Dolphin: open the address bar. Paste the “Address for Finder and Linux” from this page.")}</li>
                    <li>{tf("Sign in with the username {user} and an app password.", &[("user", &user)])}</li>
                </ol>
                <p class="muted">{t("To mount with davfs2:")}</p>
                <pre class="snippet"><code>{davfs}</code></pre>
                <button type="button" class="button" on:click=move |_| copy(&davfs_copy)>{t("Copy")}</button>
            </div>
        }.into_any(),
        Tab::Ios => view! {
            <ol>
                <li>{t("Open the Files app, tap the ⋯ menu, then Connect to Server (on some versions this is under Browse).")}</li>
                <li>{tf("Paste {url} and sign in with the username {user} and an app password.", &[("url", &https), ("user", &user)])}</li>
                <li>{t("The server then appears under Shared in Files. Third-party apps such as Documents by Readdle also work, with the same address.")}</li>
            </ol>
        }.into_any(),
        Tab::Android => view! {
            <ol>
                <li>{t("Android’s Files app has no WebDAV client. Use a file app that does: FolderSync, Solid Explorer, or WebDAV Provider, or rclone in Termux.")}</li>
                <li>{tf("The server is {url}, the username is {user}, and the password is an app password from this page.", &[("url", &https), ("user", &user)])}</li>
            </ol>
        }.into_any(),
    }
}

#[component]
pub fn ConnectPage() -> impl IntoView {
    let ui = ui();
    let (https_url, davs_url, is_https) = dav_urls();
    let user = username();
    let https_url_view = https_url.clone();
    let davs_url_view = davs_url.clone();
    let user_view = user.clone();
    let tab = RwSignal::new(Tab::Mac);
    let passwords = RwSignal::new(Vec::<WebDavPassword>::new());
    let new_name = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let revealed = RwSignal::new(None::<WebDavPassword>);
    let confirm = RwSignal::new(None::<(i64, String)>);
    let error = RwSignal::new(String::new());

    let load = move || {
        wasm_bindgen_futures::spawn_local(async move {
            match api::get_json::<Vec<WebDavPassword>>("/api/webdav/passwords").await {
                Ok(list) => {
                    let _ = passwords.try_set(list);
                }
                Err(err) => ui.say(err),
            }
        });
    };
    load();

    let create = move |_| {
        if busy.get_untracked() {
            return;
        }
        let body = WebDavPasswordCreate {
            name: new_name.get_untracked(),
        };
        let _ = busy.try_set(true);
        let _ = error.try_set(String::new());
        wasm_bindgen_futures::spawn_local(async move {
            let result = api::post_json::<WebDavPasswordCreate, WebDavPassword>(
                "/api/webdav/passwords",
                &body,
            )
            .await;
            let _ = busy.try_set(false);
            match result {
                Ok(created) => {
                    let _ = new_name.try_set(String::new());
                    let _ = revealed.try_set(Some(created));
                    load();
                }
                Err(err) => {
                    let message = if err.contains("too many") {
                        t("You already have 10 app passwords. Revoke one to add another.")
                            .to_string()
                    } else {
                        err
                    };
                    let _ = error.try_set(message);
                }
            }
        });
    };

    let revoke = move |id: i64| {
        wasm_bindgen_futures::spawn_local(async move {
            match api::delete(&format!("/api/webdav/passwords/{id}")).await {
                Ok(()) => {
                    let _ = confirm.try_set(None);
                    if revealed.get_untracked().is_some_and(|p| p.id == id) {
                        let _ = revealed.try_set(None);
                    }
                    ui.say(t("App password revoked."));
                    load();
                }
                Err(err) => ui.say(err),
            }
        });
    };

    let snippet = rclone_snippet(&https_url, &user);
    let davfs = davfs_snippet(&https_url, &user);
    let snippet_copy = snippet.clone();

    view! {
        <section class="drive connect-page">
            <header class="toolbar">
                <nav class="crumbs"><span class="crumb">{t("Connect to your computer")}</span></nav>
            </header>
            <p class="muted intro">{t("Open your files as a folder on this computer, or keep a folder in sync both ways. Use an app password so you never type your artcraftCloud password into Finder or a sync app.")}</p>

            <div class="card settings-card">
                <h2>{t("Your connection")}</h2>
                <CopyRow label=t("WebDAV address") value=https_url_view.clone() />
                <CopyRow label=t("Address for Finder and Linux") value=davs_url_view.clone() />
                <CopyRow label=t("Username") value=user_view.clone() />
                <Show when=move || !is_https>
                    <p class="sync-note" role="status">{t("This site is not on HTTPS. Windows File Explorer only sends a password over HTTPS; use rclone, Cyberduck or RaiDrive, or put the site behind HTTPS.")}</p>
                </Show>
                <Show when=move || is_https>
                    <p class="muted">{t("The password is sent with Basic authentication. That is fine on HTTPS, which this site uses.")}</p>
                </Show>
            </div>

            <div class="card settings-card">
                <h2>{t("App passwords")}</h2>
                <p class="muted">{t("Each password is shown only once. It is stored as a hash, like your sign-in password, and keeps working if you change that password. Revoke it if a computer is lost.")}</p>
                <Show when=move || revealed.get().is_some()>
                    {move || revealed.get().map(|row| {
                        let secret = row.password.clone().unwrap_or_default();
                        let secret_copy = secret.clone();
                        view! {
                            <div class="secret-once" role="status">
                                <strong>{tf("Save this password for {name}. It will not be shown again.", &[("name", &row.name)])}</strong>
                                <div class="copy-row">
                                    <code class="copy-value">{secret}</code>
                                    <button type="button" class="button" on:click=move |_| copy(&secret_copy)>{t("Copy")}</button>
                                </div>
                            </div>
                        }
                    })}
                </Show>
                <Show when=move || !passwords.get().is_empty()>
                    <table class="client-table password-table">
                        <thead>
                            <tr>
                                <th scope="col">{t("Name")}</th>
                                <th scope="col">{t("Created")}</th>
                                <th scope="col">{t("Last used")}</th>
                                <th scope="col"><span class="sr-only">{t("Actions")}</span></th>
                            </tr>
                        </thead>
                        <tbody>
                            {move || passwords.get().into_iter().map(|row| {
                                let id = row.id;
                                let name = row.name.clone();
                                let confirm_name = name.clone();
                                view! {
                                    <tr>
                                        <td>{name}</td>
                                        <td>{format_day(row.created_at)}</td>
                                        <td>{row.last_used_at.map(format_day).unwrap_or_else(|| t("Never").to_string())}</td>
                                        <td>
                                            <button type="button" class="button small danger" on:click=move |_| confirm.set(Some((id, confirm_name.clone())))>{t("Revoke")}</button>
                                        </td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </Show>
                <Show when=move || confirm.get().is_some()>
                    {move || confirm.get().map(|(id, name)| view! {
                        <p class="sync-note bad" role="alert">
                            {tf("Revoke the app password “{name}”? That computer will no longer connect until you add a new one.", &[("name", &name)])}
                            <span class="form-actions">
                                <button type="button" class="button" on:click=move |_| confirm.set(None)>{t("Cancel")}</button>
                                <button type="button" class="button danger" on:click=move |_| revoke(id)>{t("Revoke")}</button>
                            </span>
                        </p>
                    })}
                </Show>
                <div class="form-actions password-create">
                    <label class="stack">
                        <span>{t("Name")}</span>
                        <input class="field" maxlength="80" placeholder=t("Computer")
                            prop:value=move || new_name.get()
                            on:input=move |ev| new_name.set(event_target_value(&ev)) />
                    </label>
                    <button type="button" class="button primary" disabled=move || busy.get() on:click=create>
                        {icon(Icon::Key)}<span>{t("Create app password")}</span>
                    </button>
                </div>
                <Show when=move || !error.get().is_empty()><p class="form-error" role="alert">{move || error.get()}</p></Show>
            </div>

            <div class="card settings-card">
                <h2>{t("Set it up on your computer")}</h2>
                <div class="os-tabs" role="tablist" aria-label=t("Operating system")>
                    {[Tab::Mac, Tab::Windows, Tab::Linux, Tab::Ios, Tab::Android].into_iter().map(|item| {
                        view! {
                            <button type="button" class="segment" role="tab"
                                class:on=move || tab.get() == item
                                aria-selected=move || tab.get() == item
                                on:click=move |_| tab.set(item)>{item.label()}</button>
                        }
                    }).collect_view()}
                </div>
                <div class="os-steps" role="tabpanel">
                    {move || tab_steps(tab.get(), https_url.clone(), davs_url.clone(), user.clone(), davfs.clone())}
                </div>
            </div>

            <div class="card settings-card">
                <h2>{t("Two-way sync")}</h2>
                <p class="muted">{t("The folder you mount in Finder or File Explorer is live, but it is not a backup and some apps dislike working on a network drive. For a real two-way copy on this computer, use rclone bisync, or a sync client such as Cyberduck, Mountain Duck or WinSCP.")}</p>
                <p class="muted">{t("rclone bisync copies both ways. The first run needs --resync. After that, run the second command (or a scheduled task) to keep the folder and the cloud in sync. If both sides change the same file, rclone keeps both and names one with a conflict suffix.")}</p>
                <p class="muted">{t("On rclone 1.66 or newer you can add --create-empty-src-dirs --compare size,modtime --resilient.")}</p>
                <pre class="snippet"><code>{snippet.clone()}</code></pre>
                <div class="form-actions">
                    <button type="button" class="button" on:click=move |_| copy(&snippet_copy)>{t("Copy rclone commands")}</button>
                </div>
            </div>
        </section>
    }
}

#[component]
fn CopyRow(label: &'static str, value: String) -> impl IntoView {
    let shown = value.clone();
    view! {
        <div class="setting copy-setting">
            <div class="setting-text"><strong>{label}</strong></div>
            <div class="copy-row">
                <code class="copy-value">{shown}</code>
                <button type="button" class="button" on:click=move |_| copy(&value)>{t("Copy")}</button>
            </div>
        </div>
    }
}
