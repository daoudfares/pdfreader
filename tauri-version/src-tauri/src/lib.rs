use std::{path::PathBuf, sync::Mutex};

use tauri::{AppHandle, Emitter, Manager, State, ipc::Response};

/// The PDF the operating system asked the app to open, kept until the window
/// reads it.
#[derive(Default)]
struct PendingFile(Mutex<Option<PathBuf>>);

fn set_pending_file(app: &AppHandle, path: PathBuf) {
    *app.state::<PendingFile>().0.lock().unwrap() = Some(path);
    // Reaches a window that is already running. A window that is still
    // starting asks for the pending file itself once it has loaded.
    let _ = app.emit("file-pending", ());
}

#[tauri::command]
fn pending_file_name(pending: State<'_, PendingFile>) -> Option<String> {
    let pending = pending.0.lock().unwrap();
    let path = pending.as_ref()?;
    let name = path.file_name().unwrap_or(path.as_os_str());
    Some(name.to_string_lossy().into_owned())
}

/// Returns the bytes of the pending PDF. The window can only read files the
/// operating system handed to the app, never a path of its own choosing.
#[tauri::command]
async fn take_pending_file(pending: State<'_, PendingFile>) -> Result<Response, String> {
    let path = pending
        .0
        .lock()
        .unwrap()
        .take()
        .ok_or("aucun fichier en attente.")?;
    std::fs::read(&path)
        .map(Response::new)
        .map_err(|error| error.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(PendingFile::default())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            pending_file_name,
            take_pending_file
        ])
        .setup(|app| {
            // Windows and Linux pass the file of "Open with" as first argument.
            let argument = std::env::args_os().nth(1).map(PathBuf::from);
            if let Some(path) = argument.filter(|path| path.is_file()) {
                set_pending_file(app.handle(), path);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, _event| {
            // macOS sends "Open with" as an event instead, also while the app
            // is already running.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = _event {
                if let Some(path) = urls.iter().find_map(|url| url.to_file_path().ok()) {
                    set_pending_file(_app, path);
                }
            }
        });
}
