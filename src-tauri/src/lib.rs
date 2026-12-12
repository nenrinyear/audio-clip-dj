pub mod decode;
pub mod devices;
pub mod engine;
pub mod mixer;
pub mod monitor;
pub mod output_test;
pub mod performance;
pub mod prefetch;
pub mod project;
pub mod storage;
pub mod stream_decode;
pub mod waveform;

use project::{Page, Project};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tauri::{Emitter, Manager};

#[derive(Default)]
struct StorageLock(Arc<Mutex<()>>);

#[derive(Default)]
struct OutputSetupLock(Mutex<()>);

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
        output_roles: crate::project::output_roles(),
        name,
        pages: vec![Page {
            notes: String::new(),
            name: "本編".into(),
            pads: vec![None; 16],
        }],
    };
    storage::save(path, &project)?;
    Ok(project)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenedProject {
    project: Project,
    missing_assets: Vec<project::PadError>,
}

#[tauri::command]
async fn open_project(
    directory: String,
    lock: tauri::State<'_, StorageLock>,
) -> Result<OpenedProject, String> {
    let lock = lock.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&directory);
        let project = {
            let _guard = lock.lock().map_err(|error| error.to_string())?;
            storage::load(path)?
        };
        let missing_assets = storage::missing_assets(path, &project);
        Ok(OpenedProject {
            project,
            missing_assets,
        })
    })
    .await
    .map_err(|error| format!("プロジェクトを開けません: {error}"))?
}

#[tauri::command]
async fn save_project(
    directory: String,
    project: Project,
    lock: tauri::State<'_, StorageLock>,
) -> Result<(), String> {
    let lock = lock.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.lock().map_err(|error| error.to_string())?;
        let path = Path::new(&directory);
        if !path.join("project.json").is_file() {
            return Err("プロジェクトが見つかりません".into());
        }
        storage::save(path, &project)
    })
    .await
    .map_err(|error| format!("プロジェクトを保存できません: {error}"))?
}

#[tauri::command]
async fn import_audio(
    directory: String,
    source: String,
    lock: tauri::State<'_, StorageLock>,
) -> Result<String, String> {
    let lock = lock.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&directory);
        {
            let _guard = lock.lock().map_err(|error| error.to_string())?;
            if !path.join("project.json").is_file() {
                return Err("プロジェクトが見つかりません".into());
            }
        }
        storage::import_asset(path, Path::new(&source))
    })
    .await
    .map_err(|error| format!("音源の取り込みを完了できません: {error}"))?
}

#[tauri::command]
async fn load_waveform(directory: String, asset: String) -> Result<waveform::Waveform, String> {
    tauri::async_runtime::spawn_blocking(move || waveform::read(Path::new(&directory), &asset))
        .await
        .map_err(|error| format!("波形を読み取れません: {error}"))?
}

#[tauri::command]
async fn close_preferences(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("settings") {
        window
            .close()
            .map_err(|error| format!("環境設定を閉じられません: {error}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn list_outputs() -> Result<Vec<devices::OutputDevice>, String> {
    tauri::async_runtime::spawn_blocking(devices::outputs)
        .await
        .map_err(|error| format!("出力機器を確認できません: {error}"))?
}

#[tauri::command]
async fn start_output_test(
    device_id: String,
    first_channel: usize,
    venue_device_id: Option<String>,
    venue_first_channel: Option<usize>,
    app: tauri::AppHandle,
) -> Result<u64, String> {
    if let Some(venue_channel) = venue_first_channel {
        devices::check_channel_conflict(
            venue_device_id.as_deref(),
            venue_channel,
            &device_id,
            first_channel,
        )?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let lock = app.state::<OutputSetupLock>();
        let _guard = lock.0.lock().map_err(|error| error.to_string())?;
        if app.state::<performance::Performance>().routing()?.is_some() {
            return Err("出力テストは準備画面で使用してください".into());
        }
        app.state::<output_test::OutputTest>()
            .start(device_id, first_channel)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn activate_output_test(
    token: u64,
    state: tauri::State<'_, output_test::OutputTest>,
) -> Result<(), String> {
    let test = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || test.activate_and_wait(token))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn stop_output_test(state: tauri::State<'_, output_test::OutputTest>) {
    state.stop();
}

#[tauri::command]
fn check_monitor_conflict(
    venue_device_id: Option<String>,
    venue_first_channel: usize,
    monitor_device_id: String,
    monitor_first_channel: usize,
) -> Result<(), String> {
    devices::check_channel_conflict(
        venue_device_id.as_deref(),
        venue_first_channel,
        &monitor_device_id,
        monitor_first_channel,
    )
}

#[tauri::command]
async fn start_audition(
    directory: String,
    asset: String,
    start_seconds: f64,
    end_seconds: Option<f64>,
    fade_in_ms: Option<u32>,
    fade_out_ms: Option<u32>,
    device_id: String,
    first_channel: usize,
    gain: f32,
    generation: u64,
    venue_device_id: Option<String>,
    venue_first_channel: usize,
    state: tauri::State<'_, monitor::Monitor>,
    performance: tauri::State<'_, performance::Performance>,
) -> Result<u32, String> {
    devices::check_channel_conflict(
        venue_device_id.as_deref(),
        venue_first_channel,
        &device_id,
        first_channel,
    )?;
    if let Some((venue, channel)) = performance.routing()? {
        devices::check_channel_conflict(Some(&venue), channel, &device_id, first_channel)?;
    }
    state.audition(monitor::AuditionRequest {
        directory: &directory,
        asset: &asset,
        start_seconds,
        end_seconds,
        fade_ms: [fade_in_ms.unwrap_or(0), fade_out_ms.unwrap_or(0)],
        device_id: &device_id,
        first_channel,
        gain,
        generation,
    })
}

#[tauri::command]
fn monitor_generation(state: tauri::State<'_, monitor::Monitor>) -> u64 {
    state.generation()
}

#[tauri::command]
fn stop_monitor(state: tauri::State<'_, monitor::Monitor>) {
    state.stop();
}

#[tauri::command]
fn set_monitor_paused(
    token: u64,
    paused: bool,
    state: tauri::State<'_, monitor::Monitor>,
) -> Result<(), String> {
    state.set_paused(token, paused)
}

#[tauri::command]
fn monitor_status(state: tauri::State<'_, monitor::Monitor>) -> monitor::MonitorStatus {
    state.status()
}

#[tauri::command]
async fn prepare_performance(
    directory: String,
    device_id: String,
    first_channel: usize,
    monitor_generation: u64,
    progress: tauri::ipc::Channel<performance::PreparationUpdate>,
    app: tauri::AppHandle,
) -> Result<u32, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lock = app.state::<OutputSetupLock>();
        let _guard = lock.0.lock().map_err(|error| error.to_string())?;
        let test = app.state::<output_test::OutputTest>();
        let monitor = app.state::<monitor::Monitor>();
        let state = app.state::<performance::Performance>();
        let cancelled = || monitor.generation() != monitor_generation;
        if cancelled() {
            return Err("音源の準備を中止しました".into());
        }
        test.stop_and_wait()?;
        state.prepare(
            &directory,
            device_id,
            first_channel,
            monitor.halt_signal(),
            cancelled,
            |update| {
                let _ = progress.send(update);
            },
        )
    })
    .await
    .map_err(|error| format!("再生の準備を完了できません: {error}"))?
}
#[tauri::command]
fn check_live_readiness(state: tauri::State<'_, performance::Performance>) -> Result<(), String> {
    state.check_live_readiness()
}
#[tauri::command]
fn resume_performance(
    state: tauri::State<'_, performance::Performance>,
    monitor: tauri::State<'_, monitor::Monitor>,
    monitor_generation: u64,
    require_live_readiness: bool,
) -> Result<u64, String> {
    let generation = state.generation();
    if require_live_readiness {
        state.check_live_readiness()?;
    }
    monitor.resume(monitor_generation)?;
    match state.resume(generation) {
        Ok(token) => Ok(token),
        Err(error) => {
            monitor.halt();
            Err(error)
        }
    }
}
#[tauri::command]
fn resume_preparation(
    monitor: tauri::State<'_, monitor::Monitor>,
    monitor_generation: u64,
) -> Result<(), String> {
    monitor.resume(monitor_generation)
}
#[tauri::command]
async fn play_pad(
    app: tauri::AppHandle,
    page: usize,
    pad: usize,
    generation: u64,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<performance::Performance>()
            .play(page, pad, generation)
    })
    .await
    .map_err(|error| error.to_string())?
}
#[tauri::command]
async fn prepare_cue_edit(
    app: tauri::AppHandle,
    page: usize,
    pad: usize,
    generation: u64,
    edit: performance::CueEdit,
    apply_to_playing: bool,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<performance::Performance>().prepare_cue_edit(
            page,
            pad,
            generation,
            edit,
            apply_to_playing,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}
#[tauri::command]
fn stop_pad(
    page: usize,
    pad: usize,
    generation: u64,
    state: tauri::State<'_, performance::Performance>,
) -> Result<(), String> {
    state.stop_pad(page, pad, generation)
}
#[tauri::command]
fn pause_pad(
    page: usize,
    pad: usize,
    generation: u64,
    state: tauri::State<'_, performance::Performance>,
) -> Result<(), String> {
    state.pause_pad(page, pad, generation)
}
#[tauri::command]
fn stop_bgm(
    generation: u64,
    state: tauri::State<'_, performance::Performance>,
) -> Result<(), String> {
    state.stop_bgm(generation)
}
#[tauri::command]
fn stop_all(
    state: tauri::State<'_, performance::Performance>,
    test: tauri::State<'_, output_test::OutputTest>,
    monitor: tauri::State<'_, monitor::Monitor>,
) -> u64 {
    // Invalidate the resume command's monitor token before stopping the
    // venue generation, so an in-flight resume cannot arm that new generation.
    let generation = monitor.halt();
    state.stop();
    test.stop();
    generation
}
#[tauri::command]
async fn close_performance(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<performance::Performance>().close())
        .await
        .map_err(|error| format!("会場出力を閉じられません: {error}"))
}
#[tauri::command]
fn performance_status(
    state: tauri::State<'_, performance::Performance>,
) -> Result<performance::PerformanceStatus, String> {
    state.status()
}
#[tauri::command]
fn set_master(gain: f32, state: tauri::State<'_, performance::Performance>) -> Result<(), String> {
    state.set_master(gain)
}

#[tauri::command]
fn set_group_gain(
    bgm: bool,
    gain: f32,
    state: tauri::State<'_, performance::Performance>,
) -> Result<(), String> {
    state.set_group_gain(bgm, gain)
}

#[tauri::command]
fn output_failed(state: tauri::State<'_, performance::Performance>) -> bool {
    state.failed()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(StorageLock::default())
        .manage(OutputSetupLock::default())
        .manage(performance::Performance::default())
        .manage(output_test::OutputTest::default())
        .manage(monitor::Monitor::default())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            use tauri::menu::{Menu, MenuItemBuilder, SubmenuBuilder};

            let emergency = MenuItemBuilder::with_id("emergency-stop", "全停止")
                .accelerator("Escape")
                .build(app)?;
            let playback = SubmenuBuilder::new(app, "再生").item(&emergency).build()?;
            let menu = Menu::default(app.handle())?;
            menu.append(&playback)?;
            app.set_menu(menu)?;
            app.on_menu_event(|app, event| {
                if event.id() == "emergency-stop" {
                    stop_all(app.state(), app.state(), app.state());
                    let _ = app.emit("native-emergency-stop", ());
                }
            });
            let handle = app.handle().clone();
            let main = tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                .on_new_window(move |url, features| {
                    use tauri::webview::NewWindowResponse;
                    if url.as_str() != "about:blank" {
                        return NewWindowResponse::Deny;
                    }
                    match tauri::WebviewWindowBuilder::new(&handle, "settings", tauri::WebviewUrl::External(url))
                        .window_features(features)
                        .title("Audio Clip DJ — 環境設定")
                        .build()
                    {
                        Ok(window) => NewWindowResponse::Create { window },
                        Err(_) => NewWindowResponse::Deny,
                    }
                });
            main.build()?;
            Ok(())
        })
        .on_webview_event(|webview, event| {
            if webview.label() == "main"
                && let tauri::WebviewEvent::DragDrop(tauri::DragDropEvent::Drop { paths, position }) = event
            {
                let _ = webview.emit_to("main", "clip-file-drop", (paths, position.x, position.y));
            }
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && matches!(event, tauri::WindowEvent::CloseRequested { .. })
            {
                stop_all(window.state(), window.state(), window.state());
            }
        })
        .invoke_handler(tauri::generate_handler![
            create_project,
            open_project,
            save_project,
            import_audio,
            load_waveform,
            close_preferences,
            list_outputs,
            start_output_test,
            activate_output_test,
            stop_output_test,
            check_monitor_conflict,
            start_audition,
            monitor_generation,
            stop_monitor,
            monitor_status,
            set_monitor_paused,
            prepare_performance,
            check_live_readiness,
            resume_performance,
            resume_preparation,
            play_pad,
            prepare_cue_edit,
            stop_bgm,
            stop_pad,
            pause_pad,
            stop_all,
            close_performance,
            output_failed,
            performance_status,
            set_master,
            set_group_gain
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::ExitRequested { .. }) {
                stop_all(app.state(), app.state(), app.state());
            }
        });
}

#[cfg(windows)]
mod wasapi_exclusive;
