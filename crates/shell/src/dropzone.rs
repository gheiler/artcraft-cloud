//! Dropping files and folders anywhere on the My files page, and the pickers' folder upload.
//!
//! The listeners sit on the window, so a drop works on the table, the toolbar and the sidebar
//! alike, and a dragged file never makes the browser open it in place of the page. A folder is
//! read through `webkitGetAsEntry`, the way every current browser exposes dropped folders.

use std::cell::Cell;
use std::rc::Rc;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::files::{empty_dirs, files, folder_of, join_path};
use crate::route::Route;
use crate::transfer::{upload, UploadItem};
use crate::ui::ui;

/// My files is on screen and nothing (a dialog, a document) is in front of it.
fn accepts_drops() -> bool {
    let ui = ui();
    ui.user.get_untracked().is_some()
        && matches!(ui.route.get_untracked(), Route::Files(_))
        && ui.modal.get_untracked().is_none()
}

fn carries_files(event: &web_sys::DragEvent) -> bool {
    event.data_transfer().is_some_and(|dt| {
        dt.types()
            .iter()
            .any(|t| t.as_string().as_deref() == Some("Files"))
    })
}

pub fn install() {
    install_keys();
    let Some(window) = web_sys::window() else {
        return;
    };
    // `dragenter` and `dragleave` fire for every element the pointer crosses: count them.
    let depth = Rc::new(Cell::new(0i32));
    let listen = |name: &str, f: Box<dyn FnMut(web_sys::DragEvent)>| {
        let closure = Closure::<dyn FnMut(web_sys::DragEvent)>::new(f);
        let _ = window.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref());
        closure.forget();
    };
    {
        let depth = depth.clone();
        listen(
            "dragenter",
            Box::new(move |event| {
                if !carries_files(&event) || !accepts_drops() {
                    return;
                }
                event.prevent_default();
                depth.set(depth.get() + 1);
                files().dragging.set(true);
            }),
        );
    }
    listen(
        "dragover",
        Box::new(move |event| {
            if !carries_files(&event) {
                return;
            }
            // Always cancel the default, or the browser opens the file when it is dropped.
            event.prevent_default();
            if let Some(dt) = event.data_transfer() {
                dt.set_drop_effect(if accepts_drops() { "copy" } else { "none" });
            }
        }),
    );
    {
        let depth = depth.clone();
        listen(
            "dragleave",
            Box::new(move |event| {
                if !carries_files(&event) {
                    return;
                }
                depth.set((depth.get() - 1).max(0));
                if depth.get() == 0 {
                    files().dragging.set(false);
                }
            }),
        );
    }
    listen(
        "drop",
        Box::new(move |event| {
            if !carries_files(&event) {
                return;
            }
            event.prevent_default();
            depth.set(0);
            files().dragging.set(false);
            if !accepts_drops() {
                return;
            }
            let Route::Files(folder) = ui().route.get_untracked() else {
                return;
            };
            let Some(dt) = event.data_transfer() else {
                return;
            };
            // The entries must be taken before the first await: the browser empties the
            // transfer once the handler returns.
            let mut entries = Vec::new();
            let list = dt.items();
            for i in 0..list.length() {
                let Some(item) = list.get(i) else { continue };
                if item.kind() != "file" {
                    continue;
                }
                if let Ok(Some(entry)) = item.webkit_get_as_entry() {
                    entries.push(entry);
                }
            }
            let plain = dt.files();
            wasm_bindgen_futures::spawn_local(async move {
                let mut found = Found::default();
                if entries.is_empty() {
                    // A browser without entries: plain files only.
                    if let Some(list) = plain {
                        for i in 0..list.length() {
                            if let Some(file) = list.item(i) {
                                found.files.push(UploadItem {
                                    dir: String::new(),
                                    file,
                                });
                            }
                        }
                    }
                } else {
                    for entry in entries {
                        if let Err(err) = walk(entry, String::new(), &mut found).await {
                            ui().say(err);
                        }
                    }
                }
                start(folder, found);
            });
        }),
    );
}

/// Ctrl/Cmd+A selects every row, Escape clears the selection (outside text fields).
fn install_keys() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_key =
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |event: web_sys::KeyboardEvent| {
            let ui = ui();
            if !matches!(ui.route.get_untracked(), Route::Files(_))
                || ui.modal.get_untracked().is_some()
            {
                return;
            }
            let typing = event
                .target()
                .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
                .is_some_and(|el| {
                    let is_text_input =
                        el.dyn_ref::<web_sys::HtmlInputElement>()
                            .is_some_and(|input| {
                                !matches!(
                                    input.type_().as_str(),
                                    "checkbox" | "radio" | "button" | "file"
                                )
                            });
                    is_text_input
                        || matches!(el.tag_name().as_str(), "TEXTAREA" | "SELECT")
                        || el.is_content_editable()
                });
            if typing {
                return;
            }
            match event.key().as_str() {
                "a" | "A" if event.ctrl_key() || event.meta_key() => {
                    event.prevent_default();
                    files().select_all();
                }
                "Escape" => files().clear_selection(),
                _ => {}
            }
        });
    let _ = window.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    on_key.forget();
}

#[derive(Default)]
struct Found {
    files: Vec<UploadItem>,
    dirs: Vec<String>,
}

fn start(base: String, found: Found) {
    let file_dirs: Vec<String> = found.files.iter().map(|i| i.dir.clone()).collect();
    let empty = empty_dirs(&found.dirs, &file_dirs);
    upload(base, found.files, empty);
}

/// The files of a folder picker (`<input webkitdirectory>`): each one says where it sits in the
/// chosen folder.
pub fn upload_picked_folder(list: web_sys::FileList, base: String) {
    let mut found = Found::default();
    for i in 0..list.length() {
        let Some(file) = list.item(i) else { continue };
        let relative = js_sys::Reflect::get(&file, &"webkitRelativePath".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        found.files.push(UploadItem {
            dir: folder_of(&relative),
            file,
        });
    }
    start(base, found);
}

/// Plain files from the "Upload files" picker.
pub fn upload_picked_files(list: web_sys::FileList, base: String) {
    let mut found = Found::default();
    for i in 0..list.length() {
        if let Some(file) = list.item(i) {
            found.files.push(UploadItem {
                dir: String::new(),
                file,
            });
        }
    }
    start(base, found);
}

fn js_text(err: JsValue) -> String {
    err.as_string()
        .or_else(|| {
            js_sys::Reflect::get(&err, &"message".into())
                .ok()
                .and_then(|m| m.as_string())
        })
        .unwrap_or_else(|| "could not read the dropped item".into())
}

/// A callback-style entry call as a promise.
fn promise_of(call: impl FnOnce(&js_sys::Function, &js_sys::Function)) -> js_sys::Promise {
    let mut call = Some(call);
    js_sys::Promise::new(&mut |resolve, reject| {
        if let Some(call) = call.take() {
            call(&resolve, &reject);
        }
    })
}

/// Walk a dropped file or folder, collecting its files and folders (`dir` is the folder it is
/// in, below the one the files go to).
async fn walk(
    entry: web_sys::FileSystemEntry,
    dir: String,
    found: &mut Found,
) -> Result<(), String> {
    // A very deep drop cannot blow the stack: folders are walked one after the other.
    let mut pending = vec![(entry, dir)];
    while let Some((entry, dir)) = pending.pop() {
        if entry.is_file() {
            let file_entry: web_sys::FileSystemFileEntry = entry.unchecked_into();
            let promise = promise_of(|ok, err| {
                file_entry.file_with_callback_and_callback(ok, err);
            });
            let file: web_sys::File = JsFuture::from(promise)
                .await
                .map_err(js_text)?
                .unchecked_into();
            found.files.push(UploadItem { dir, file });
        } else if entry.is_directory() {
            let here = join_path(&dir, &entry.name());
            found.dirs.push(here.clone());
            let directory: web_sys::FileSystemDirectoryEntry = entry.unchecked_into();
            let reader = directory.create_reader();
            // `readEntries` hands over at most a hundred or so at a time: ask until it is empty.
            loop {
                let promise = promise_of(|ok, err| {
                    let _ = reader.read_entries_with_callback_and_callback(ok, err);
                });
                let batch: js_sys::Array = JsFuture::from(promise)
                    .await
                    .map_err(js_text)?
                    .unchecked_into();
                if batch.length() == 0 {
                    break;
                }
                for child in batch.iter().rev() {
                    pending.push((child.unchecked_into(), here.clone()));
                }
            }
        }
    }
    Ok(())
}
