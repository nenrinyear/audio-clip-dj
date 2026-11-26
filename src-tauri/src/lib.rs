pub mod decode;
pub mod devices;
pub mod mixer;
pub mod project;
pub mod storage;

use project::{Page, Project};
use std::{path::Path, sync::Mutex};

#[derive(Default)]
struct StorageLock(Mutex<()>);

#[tauri::command]
fn create_project(
    directory: String,
    name: String,
    lock: tauri::State<'_, StorageLock>,
) -> Result<Project, String> {
    let _guard = lock.0.lock().map_err(|e| e.to_string())?;
    let path = Path::new(&directory);
    if path.join("project.json").exists() {
        return Err("このフォルダには既にプロジェクトがあります".into());
    }
    let project = Project {
        version: 1,
        name,
        pages: vec![Page {
            name: "本編".into(),
            pads: vec![None; 16],
        }],
    };
    storage::save(path, &project)?;
    Ok(project)
}

#[tauri::command]
fn open_project(directory: String, lock: tauri::State<'_, StorageLock>) -> Result<Project, String> {
    let _guard = lock.0.lock().map_err(|e| e.to_string())?;
    storage::load(Path::new(&directory))
}

#[tauri::command]
fn save_project(
    directory: String,
    project: Project,
    lock: tauri::State<'_, StorageLock>,
) -> Result<(), String> {
    let _guard = lock.0.lock().map_err(|e| e.to_string())?;
    let path = Path::new(&directory);
    if !path.join("project.json").is_file() {
        return Err("プロジェクトが見つかりません".into());
    }
    storage::save(path, &project)
}

#[tauri::command]
fn import_audio(
    directory: String,
    source: String,
    lock: tauri::State<'_, StorageLock>,
) -> Result<String, String> {
    let _guard = lock.0.lock().map_err(|e| e.to_string())?;
    let path = Path::new(&directory);
    if !path.join("project.json").is_file() {
        return Err("プロジェクトが見つかりません".into());
    }
    let asset = storage::import_asset(path, Path::new(&source))?;
    let copied = path.join("assets").join(&asset);
    if let Err(error) = decode::decode(&copied, 48000) {
        let _ = std::fs::remove_file(copied);
        return Err(error);
    }
    Ok(asset)
}

#[tauri::command]
fn check_assets(directory: String, project: Project) -> Result<Vec<String>, String> {
    project.validate()?;
    Ok(storage::missing_assets(Path::new(&directory), &project))
}

#[tauri::command]
fn list_outputs() -> Result<Vec<devices::OutputDevice>, String> {
    devices::outputs()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(StorageLock::default())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            create_project,
            open_project,
            save_project,
            import_audio,
            check_assets,
            list_outputs
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
