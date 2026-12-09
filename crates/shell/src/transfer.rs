//! Uploads and downloads with progress and cancel.
//!
//! Uploads go through `XMLHttpRequest`, the only browser API that reports how much of a request
//! body has been sent; the file is handed to it as it is, so a large file is never copied into
//! memory. Three files travel at once. A downloaded file is read from a `fetch` stream, counted,
//! and saved from a `Blob`; a download too big to hold comfortably (over 256 MB) is handed to the
//! browser's own download manager instead, which keeps its own progress. Folders and selections
//! come from the server as one streamed zip.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use artcraft_cloud_types::files::ZipInfo;
use artcraft_cloud_types::FileEntry;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::api;
use crate::files::{files, join_path, short_list, Active, Batch, Kind, State};
use crate::i18n::{t, tf};
use crate::ui::ui;

/// How many files go up at once.
const PARALLEL: usize = 3;
/// Downloads over this are left to the browser instead of being gathered in memory first.
pub const IN_PAGE_LIMIT: f64 = 256.0 * 1024.0 * 1024.0;

/// A file to upload and the folder (below the one on screen) it goes into.
pub struct UploadItem {
    pub dir: String,
    pub file: web_sys::File,
}

type Hook = (u32, Box<dyn Fn()>);

/// What stops a transfer: a flag, and the calls that end the request in flight.
#[derive(Default)]
pub struct Cancel {
    cancelled: Cell<bool>,
    hooks: RefCell<Vec<Hook>>,
    next: Cell<u32>,
}

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    pub fn cancel(&self) {
        self.cancelled.set(true);
        for (_, hook) in self.hooks.borrow().iter() {
            hook();
        }
    }

    fn hook(&self, f: impl Fn() + 'static) -> u32 {
        let id = self.next.get() + 1;
        self.next.set(id);
        self.hooks.borrow_mut().push((id, Box::new(f)));
        id
    }

    fn unhook(&self, id: u32) {
        self.hooks.borrow_mut().retain(|(h, _)| *h != id);
    }
}

thread_local! {
    static CANCELS: RefCell<HashMap<u32, Rc<Cancel>>> = RefCell::new(HashMap::new());
}

fn register(id: u32) -> Rc<Cancel> {
    let cancel = Rc::new(Cancel::default());
    CANCELS.with(|map| map.borrow_mut().insert(id, cancel.clone()));
    cancel
}

fn forget(id: u32) {
    CANCELS.with(|map| map.borrow_mut().remove(&id));
}

/// Stop a transfer that is running. Files already uploaded stay.
pub fn cancel(id: u32) {
    if let Some(cancel) = CANCELS.with(|map| map.borrow().get(&id).cloned()) {
        cancel.cancel();
    }
}

/// Take a transfer off the panel (stopping it first when it still runs).
pub fn dismiss(id: u32) {
    cancel(id);
    files().batches.update(|list| list.retain(|b| b.id != id));
}

/// Take finished transfers off the panel.
pub fn dismiss_finished() {
    files()
        .batches
        .update(|list| list.retain(|b| b.state.get_untracked() == State::Running));
}

fn js_err(err: JsValue) -> String {
    err.as_string()
        .or_else(|| {
            js_sys::Reflect::get(&err, &"message".into())
                .ok()
                .and_then(|m| m.as_string())
        })
        .unwrap_or_else(|| format!("{err:?}"))
}

fn now() -> f64 {
    js_sys::Date::now()
}

fn later(ms: i32, f: impl FnOnce() + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let callback = Closure::once_into_js(f);
    let _ =
        window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms);
}

/// A finished, clean transfer leaves the panel by itself after a few seconds.
fn leave_when_clean(batch: Batch) {
    later(6000, move || {
        if matches!(
            batch.state.try_get_untracked(),
            Some(State::Done | State::Handed)
        ) {
            let _ = files()
                .batches
                .try_update(|list| list.retain(|b| b.id != batch.id));
        }
    });
}

// ---------------------------------------------------------------- uploads

/// `POST` one file with progress. `Err` carries a message for the person.
async fn xhr_upload(
    url: &str,
    file: &web_sys::File,
    cancel: &Rc<Cancel>,
    mut progress: impl FnMut(f64, f64) + 'static,
) -> Result<FileEntry, String> {
    let xhr = web_sys::XmlHttpRequest::new().map_err(js_err)?;
    xhr.open_with_async("POST", url, true).map_err(js_err)?;
    xhr.set_with_credentials(true);
    xhr.set_request_header("x-requested-with", "artcraft")
        .map_err(js_err)?;
    let form = web_sys::FormData::new().map_err(js_err)?;
    form.append_with_blob_and_filename("file", file, &file.name())
        .map_err(js_err)?;

    let on_progress =
        Closure::<dyn FnMut(web_sys::ProgressEvent)>::new(move |event: web_sys::ProgressEvent| {
            progress(
                event.loaded(),
                if event.length_computable() {
                    event.total()
                } else {
                    0.0
                },
            );
        });
    let upload = xhr.upload().map_err(js_err)?;
    upload.set_onprogress(Some(on_progress.as_ref().unchecked_ref()));

    let slot: Rc<RefCell<Option<js_sys::Function>>> = Rc::new(RefCell::new(None));
    let promise = {
        let slot = slot.clone();
        js_sys::Promise::new(&mut move |resolve, _| {
            *slot.borrow_mut() = Some(resolve);
        })
    };
    let finished = {
        let slot = slot.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            if let Some(resolve) = slot.borrow_mut().take() {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(&event.type_()));
            }
        })
    };
    set_handlers(&xhr, Some(finished.as_ref().unchecked_ref()));
    let hook = cancel.hook({
        let xhr = xhr.clone();
        move || {
            let _ = xhr.abort();
        }
    });
    if cancel.is_cancelled() {
        cancel.unhook(hook);
        return Err(t("Cancelled").into());
    }
    xhr.send_with_opt_form_data(Some(&form)).map_err(js_err)?;
    let outcome = JsFuture::from(promise)
        .await
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    cancel.unhook(hook);
    upload.set_onprogress(None);
    set_handlers(&xhr, None);
    match outcome.as_str() {
        "load" => {
            let status = xhr.status().unwrap_or(0);
            let text = xhr.response_text().ok().flatten().unwrap_or_default();
            if status >= 400 {
                return Err(match status {
                    401 => t("Your session ended. Sign in again.").into(),
                    413 => t("This file is too large for this server.").into(),
                    _ => api::error_body(text.as_bytes())
                        .map(|e| e.error)
                        .unwrap_or(text),
                });
            }
            serde_json::from_str(&text).map_err(|err| err.to_string())
        }
        "abort" => Err(t("Cancelled").into()),
        _ => Err(t("The connection broke.").into()),
    }
}

/// The one handler that ends a request, whichever way it ends.
fn set_handlers(xhr: &web_sys::XmlHttpRequest, handler: Option<&js_sys::Function>) {
    xhr.set_onload(handler);
    xhr.set_onerror(handler);
    xhr.set_onabort(handler);
    xhr.set_ontimeout(handler);
}

async fn make_folder(path: &str) -> Result<(), String> {
    let body = serde_json::json!({ "path": path, "storage_id": crate::storage::current().get_untracked() });
    api::call("POST", "/api/files/mkdir?parents=1", Some(&body)).await
}

fn upload_url(dir: &str) -> String {
    crate::storage::with_storage(&format!(
        "/api/files/upload?path={}&parents=1",
        api::enc(dir)
    ))
}

struct Progress {
    done_bytes: Cell<f64>,
    slots: RefCell<Vec<Option<Active>>>,
    last_refresh: Cell<f64>,
}

impl Progress {
    fn publish(&self, batch: Batch) {
        let slots = self.slots.borrow();
        let running: f64 = slots.iter().flatten().map(|a| a.loaded).sum();
        let _ = batch.bytes_loaded.try_set(self.done_bytes.get() + running);
        let _ = batch
            .active
            .try_set(slots.iter().flatten().cloned().collect());
    }
}

/// Upload `items` into the folder `base` (and make the empty folders in `empty`), as one row in
/// the transfer panel.
pub fn upload(base: String, items: Vec<UploadItem>, empty: Vec<String>) {
    if items.is_empty() && empty.is_empty() {
        return;
    }
    let state = files();
    let bytes: f64 = items.iter().map(|i| i.file.size()).sum();
    let names: Vec<String> = items
        .iter()
        .filter(|i| i.dir.is_empty())
        .map(|i| i.file.name())
        .collect();
    let top_folders: std::collections::BTreeSet<&str> = items
        .iter()
        .filter_map(|i| i.dir.split('/').next().filter(|s| !s.is_empty()))
        .collect();
    let title = if items.len() == names.len() {
        short_list(&names).unwrap_or_else(|| tf("{n} files", &[("n", &items.len().to_string())]))
    } else if top_folders.len() == 1 && names.is_empty() {
        let folder = top_folders.iter().next().copied().unwrap_or_default();
        tf("Folder {name}", &[("name", folder)])
    } else {
        tf("{n} files", &[("n", &items.len().to_string())])
    };
    let batch = state.new_batch(Kind::Upload, title, items.len(), bytes);
    let cancel = register(batch.id);
    wasm_bindgen_futures::spawn_local(async move {
        let ui = ui();
        let mut early_errors = Vec::new();
        for dir in &empty {
            if cancel.is_cancelled() {
                break;
            }
            if let Err(err) = make_folder(&join_path(&base, dir)).await {
                early_errors.push(format!("{dir}: {err}"));
            }
        }
        let _ = batch.errors.try_update(|list| list.extend(early_errors));
        let queue: Rc<RefCell<VecDeque<UploadItem>>> = Rc::new(RefCell::new(items.into()));
        let progress = Rc::new(Progress {
            done_bytes: Cell::new(0.0),
            slots: RefCell::new(vec![None; PARALLEL]),
            last_refresh: Cell::new(now()),
        });
        let left = Rc::new(Cell::new(PARALLEL));
        let started = Rc::new(Cell::new(0usize));
        let base = Rc::new(base);
        for worker in 0..PARALLEL {
            let (queue, progress, left, cancel, base, started) = (
                queue.clone(),
                progress.clone(),
                left.clone(),
                cancel.clone(),
                base.clone(),
                started.clone(),
            );
            wasm_bindgen_futures::spawn_local(async move {
                loop {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let Some(item) = queue.borrow_mut().pop_front() else {
                        break;
                    };
                    started.set(started.get() + 1);
                    let size = item.file.size();
                    let name = item.file.name();
                    let shown = if item.dir.is_empty() {
                        name.clone()
                    } else {
                        format!("{}/{name}", item.dir)
                    };
                    progress.slots.borrow_mut()[worker] = Some(Active {
                        name: shown.clone(),
                        loaded: 0.0,
                        total: size,
                    });
                    progress.publish(batch);
                    let url = upload_url(&join_path(&base, &item.dir));
                    let last = Cell::new(0.0f64);
                    let on_progress = {
                        let progress = progress.clone();
                        move |loaded: f64, total: f64| {
                            // A few updates a second are plenty to draw a bar.
                            if now() - last.get() < 120.0 && loaded < size {
                                return;
                            }
                            last.set(now());
                            if let Some(Some(active)) = progress.slots.borrow_mut().get_mut(worker)
                            {
                                active.loaded = loaded;
                                if total > 0.0 {
                                    active.total = total;
                                }
                            }
                            progress.publish(batch);
                        }
                    };
                    let result = xhr_upload(&url, &item.file, &cancel, on_progress).await;
                    progress.slots.borrow_mut()[worker] = None;
                    match result {
                        Ok(_) => {
                            progress.done_bytes.set(progress.done_bytes.get() + size);
                            let _ = batch.files_done.try_update(|n| *n += 1);
                        }
                        Err(err) => {
                            progress.done_bytes.set(progress.done_bytes.get() + size);
                            if !cancel.is_cancelled() {
                                let _ = batch.errors.try_update(|list| {
                                    if list.len() < 200 {
                                        list.push(format!("{shown}: {err}"));
                                    }
                                });
                            }
                        }
                    }
                    progress.publish(batch);
                    if now() - progress.last_refresh.get() > 1500.0 {
                        progress.last_refresh.set(now());
                        ui.refresh();
                    }
                }
                left.set(left.get() - 1);
                if left.get() == 0 {
                    let _ = batch.active.try_set(Vec::new());
                    let errors = batch.errors.try_get_untracked().unwrap_or_default();
                    let total = batch.files_total.try_get_untracked().unwrap_or(0);
                    let done = batch.files_done.try_get_untracked().unwrap_or(0);
                    let state = if cancel.is_cancelled() {
                        State::Cancelled
                    } else if errors.is_empty() {
                        let _ = batch
                            .bytes_loaded
                            .try_update(|b| *b = batch.bytes_total.get_untracked());
                        State::Done
                    } else {
                        State::Failed(tf(
                            "{done} of {total} uploaded",
                            &[("done", &done.to_string()), ("total", &total.to_string())],
                        ))
                    };
                    let _ = batch.state.try_set(state);
                    forget(batch.id);
                    leave_when_clean(batch);
                    ui.refresh();
                }
            });
        }
    });
}

// -------------------------------------------------------------- downloads

fn anchor_click(href: &str, name: &str) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Ok(element) = document.create_element("a") else {
        return;
    };
    let anchor: web_sys::HtmlAnchorElement = element.unchecked_into();
    anchor.set_href(href);
    anchor.set_download(name);
    let _ = anchor.set_attribute("style", "display:none");
    if let Some(body) = document.body() {
        let _ = body.append_child(&anchor);
        anchor.click();
        let _ = body.remove_child(&anchor);
    }
}

/// Save `blob` as `name`.
fn save_blob(blob: &web_sys::Blob, name: &str) {
    let Ok(url) = web_sys::Url::create_object_url_with_blob(blob) else {
        return;
    };
    anchor_click(&url, name);
    later(60_000, move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
}

/// `GET` `url` as a stream, counting the bytes, and gather them into a Blob.
async fn fetch_blob(
    url: &str,
    cancel: &Rc<Cancel>,
    mut progress: impl FnMut(f64, f64),
    hint: f64,
) -> Result<web_sys::Blob, String> {
    let window = web_sys::window().ok_or("no window")?;
    let controller = web_sys::AbortController::new().map_err(js_err)?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_credentials(web_sys::RequestCredentials::Include);
    init.set_signal(Some(&controller.signal()));
    let request = web_sys::Request::new_with_str_and_init(url, &init).map_err(js_err)?;
    request
        .headers()
        .set("x-requested-with", "artcraft")
        .map_err(js_err)?;
    let hook = cancel.hook({
        let controller = controller.clone();
        move || controller.abort()
    });
    let result = async {
        let response: web_sys::Response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(|_| {
                if cancel.is_cancelled() {
                    t("Cancelled").to_string()
                } else {
                    t("The connection broke.").to_string()
                }
            })?
            .unchecked_into();
        if response.status() >= 400 {
            let text = match response.text() {
                Ok(promise) => JsFuture::from(promise)
                    .await
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default(),
                Err(_) => String::new(),
            };
            return Err(if response.status() == 401 {
                t("Your session ended. Sign in again.").to_string()
            } else {
                api::error_body(text.as_bytes())
                    .map(|e| e.error)
                    .unwrap_or(text)
            });
        }
        let header_total = response
            .headers()
            .get("content-length")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f64>().ok());
        let total = if hint > 0.0 {
            hint
        } else {
            header_total.unwrap_or(0.0)
        };
        let parts = js_sys::Array::new();
        let mut loaded = 0.0;
        let Some(body) = response.body() else {
            let buffer = JsFuture::from(response.array_buffer().map_err(js_err)?)
                .await
                .map_err(js_err)?;
            parts.push(&js_sys::Uint8Array::new(&buffer));
            return finish_blob(&parts);
        };
        let reader: web_sys::ReadableStreamDefaultReader = body.get_reader().unchecked_into();
        loop {
            let step = JsFuture::from(reader.read()).await.map_err(|_| {
                if cancel.is_cancelled() {
                    t("Cancelled").to_string()
                } else {
                    t("The connection broke.").to_string()
                }
            })?;
            if js_sys::Reflect::get(&step, &"done".into())
                .ok()
                .and_then(|d| d.as_bool())
                .unwrap_or(true)
            {
                break;
            }
            let Ok(value) = js_sys::Reflect::get(&step, &"value".into()) else {
                break;
            };
            let chunk: js_sys::Uint8Array = value.unchecked_into();
            loaded += chunk.length() as f64;
            parts.push(&chunk);
            progress(loaded, total);
        }
        finish_blob(&parts)
    }
    .await;
    cancel.unhook(hook);
    result
}

fn finish_blob(parts: &js_sys::Array) -> Result<web_sys::Blob, String> {
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("application/octet-stream");
    web_sys::Blob::new_with_u8_array_sequence_and_options(parts, &options).map_err(js_err)
}

fn finish_download(batch: Batch, cancel: &Cancel, result: Result<(), String>) {
    let _ = batch.active.try_set(Vec::new());
    match result {
        Ok(()) => {
            let _ = batch
                .bytes_loaded
                .try_update(|b| *b = batch.bytes_total.get_untracked().max(*b));
            let _ = batch.indeterminate.try_set(false);
            let _ = batch.files_done.try_set(batch.files_total.get_untracked());
            let _ = batch.state.try_set(State::Done);
            leave_when_clean(batch);
        }
        Err(_) if cancel.is_cancelled() => {
            let _ = batch.state.try_set(State::Cancelled);
        }
        Err(err) => {
            let _ = batch.errors.try_set(vec![err.clone()]);
            let _ = batch.state.try_set(State::Failed(err));
        }
    }
    forget(batch.id);
}

/// Download one file. `size` is what the listing says (0 when unknown).
pub fn download_file(url: String, name: String, size: f64) {
    let state = files();
    if size > IN_PAGE_LIMIT {
        let batch = state.new_batch(Kind::Download, name.clone(), 1, size);
        anchor_click(&url, &name);
        let _ = batch.state.try_set(State::Handed);
        leave_when_clean(batch);
        return;
    }
    let batch = state.new_batch(Kind::Download, name.clone(), 1, size);
    let cancel = register(batch.id);
    let _ = batch.indeterminate.try_set(size <= 0.0);
    wasm_bindgen_futures::spawn_local(async move {
        let last = Cell::new(0.0f64);
        let result = fetch_blob(
            &url,
            &cancel,
            |loaded, total| {
                if now() - last.get() < 120.0 {
                    return;
                }
                last.set(now());
                if total > 0.0 {
                    let _ = batch.bytes_total.try_set(total);
                    let _ = batch.indeterminate.try_set(false);
                }
                let _ = batch.bytes_loaded.try_set(loaded);
                let _ = batch.active.try_set(vec![Active {
                    name: name.clone(),
                    loaded,
                    total,
                }]);
            },
            size,
        )
        .await;
        let result = result.map(|blob| {
            let _ = batch.bytes_total.try_update(|t| *t = t.max(blob.size()));
            save_blob(&blob, &name);
        });
        finish_download(batch, &cancel, result);
    });
}

fn zip_url(dir: &str, names: &[String], info: bool) -> String {
    let mut url = crate::storage::with_storage(&format!("/api/files/zip?path={}", api::enc(dir)));
    for name in names {
        url.push_str(&format!("&name={}", api::enc(name)));
    }
    if info {
        url.push_str("&info=1");
    }
    url
}

/// Download the folders and files `names` of `dir` as one zip (a folder alone: that folder).
pub fn download_zip(dir: String, names: Vec<String>) {
    let state = files();
    let title =
        short_list(&names).unwrap_or_else(|| tf("{n} items", &[("n", &names.len().to_string())]));
    let batch = state.new_batch(Kind::Download, title, 0, 0.0);
    let _ = batch.indeterminate.try_set(true);
    let cancel = register(batch.id);
    wasm_bindgen_futures::spawn_local(async move {
        let info = match api::get_json::<ZipInfo>(&zip_url(&dir, &names, true)).await {
            Ok(info) => info,
            Err(err) => return finish_download(batch, &cancel, Err(err)),
        };
        let _ = batch.title.try_set(info.name.clone());
        let _ = batch.files_total.try_set(info.files as usize);
        let _ = batch.bytes_total.try_set(info.bytes as f64);
        if cancel.is_cancelled() {
            return finish_download(batch, &cancel, Err(String::new()));
        }
        let url = zip_url(&dir, &names, false);
        if info.bytes as f64 > IN_PAGE_LIMIT {
            anchor_click(&url, &info.name);
            let _ = batch.indeterminate.try_set(false);
            let _ = batch.state.try_set(State::Handed);
            forget(batch.id);
            leave_when_clean(batch);
            return;
        }
        let last = Cell::new(0.0f64);
        let result = fetch_blob(
            &url,
            &cancel,
            |loaded, _| {
                if now() - last.get() < 120.0 {
                    return;
                }
                last.set(now());
                // The zip's length is not known while it is built: show what has arrived.
                let _ = batch.bytes_loaded.try_set(loaded);
                let _ = batch.active.try_set(vec![Active {
                    name: info.name.clone(),
                    loaded,
                    total: 0.0,
                }]);
            },
            0.0,
        )
        .await;
        let result = result.map(|blob| {
            let _ = batch.bytes_total.try_set(blob.size());
            let _ = batch.bytes_loaded.try_set(blob.size());
            save_blob(&blob, &info.name);
        });
        finish_download(batch, &cancel, result);
    });
}

/// Ask before leaving the page while something is still going up.
pub fn install() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_unload = Closure::<dyn FnMut(web_sys::BeforeUnloadEvent)>::new(
        move |event: web_sys::BeforeUnloadEvent| {
            let uploading = files().batches.with_untracked(|list| {
                list.iter()
                    .any(|b| b.kind == Kind::Upload && b.state.get_untracked() == State::Running)
            });
            if uploading {
                event.prevent_default();
                event.set_return_value("");
            }
        },
    );
    let _ =
        window.add_event_listener_with_callback("beforeunload", on_unload.as_ref().unchecked_ref());
    on_unload.forget();
}
