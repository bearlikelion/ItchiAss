mod api;
mod downloads;
mod filter;
mod oauth;
mod state;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};
use tokio::sync::Semaphore;

use downloads::QueueItem;
use filter::Junk;
use state::{AppState, JobId, Settings, Status, err};

#[derive(Serialize)]
struct SettingsView {
    logged_in: bool,
    download_dir: PathBuf,
    parallel: usize,
    extract: bool,
    cleanup: bool,
    by_creator: bool,
    check_on_launch: bool,
    skip_engines: BTreeSet<String>,
    skip_types: String,
}

#[derive(Deserialize)]
struct SettingsInput {
    download_dir: PathBuf,
    parallel: usize,
    extract: bool,
    cleanup: bool,
    by_creator: bool,
    check_on_launch: bool,
    skip_engines: BTreeSet<String>,
    skip_types: String,
}

#[derive(Serialize, Deserialize)]
struct LibraryGame {
    game_id: u64,
    key_id: u64,
    title: String,
    creator: String,
    classification: String,
    cover_url: Option<String>,
    url: Option<String>,
    platforms: Vec<String>,
    status: Status,
}

#[derive(Serialize)]
struct UploadView {
    id: u64,
    filename: String,
    display_name: Option<String>,
    size: Option<u64>,
    downloaded: bool,
    skipped: bool,
    filtered: bool,
}

fn persist(st: &AppState, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let mut s = st.settings.lock().unwrap();
    f(&mut s);
    s.save(&st.settings_path)
}

#[tauri::command]
fn get_settings(st: State<AppState>) -> SettingsView {
    let s = st.settings();
    SettingsView {
        logged_in: s.token.is_some(),
        download_dir: s.download_dir,
        parallel: s.parallel,
        extract: s.extract,
        cleanup: s.cleanup,
        by_creator: s.by_creator,
        check_on_launch: s.check_on_launch,
        skip_engines: s.skip_engines,
        skip_types: s.skip_types,
    }
}

#[tauri::command]
fn save_settings(st: State<AppState>, input: SettingsInput) -> Result<(), String> {
    persist(&st, |s| {
        s.download_dir = input.download_dir;
        s.parallel = input.parallel.clamp(1, 16);
        s.extract = input.extract;
        s.cleanup = input.cleanup;
        s.by_creator = input.by_creator;
        s.check_on_launch = input.check_on_launch;
        s.skip_engines = input.skip_engines;
        s.skip_types = input.skip_types;
    })
}

#[tauri::command]
async fn login(st: State<'_, AppState>) -> Result<(), String> {
    let token = oauth::login(&st.client).await?;
    persist(&st, |s| s.token = Some(token))
}

#[tauri::command]
async fn set_api_key(st: State<'_, AppState>, key: String) -> Result<(), String> {
    let key = key.trim().to_string();
    api::verify(&st.client, &key).await?;
    persist(&st, |s| s.token = Some(key))
}

#[tauri::command]
fn logout(st: State<AppState>) -> Result<(), String> {
    let _ = std::fs::remove_file(&st.library_cache);
    persist(&st, |s| s.token = None)
}

fn with_status(mut games: Vec<LibraryGame>, st: &AppState) -> Vec<LibraryGame> {
    let manifest = state::load_present(&st.settings().download_dir);
    for g in &mut games {
        g.status = if state::has_any(g.game_id, &manifest) { Status::Downloaded } else { Status::None };
    }
    games
}

fn read_library(st: &AppState) -> Vec<LibraryGame> {
    std::fs::read(&st.library_cache).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

#[tauri::command]
fn cached_library(st: State<AppState>) -> Vec<LibraryGame> {
    with_status(read_library(&st), &st)
}

#[tauri::command]
async fn library(st: State<'_, AppState>) -> Result<Vec<LibraryGame>, String> {
    let token = st.token()?;
    let keys = api::owned_keys(&st.client, &token).await?;
    let mut seen = HashSet::new();
    let games: Vec<LibraryGame> = keys
        .into_iter()
        .filter(|k| seen.insert(k.game.id))
        .map(|k| {
            let g = k.game;
            let platforms = [(g.p_windows, "windows"), (g.p_linux, "linux"), (g.p_osx, "mac"), (g.p_android, "android")]
                .into_iter()
                .filter_map(|(on, name)| on.then(|| name.to_string()))
                .collect();
            let creator = g.user.map(|u| u.display_name.filter(|d| !d.is_empty()).unwrap_or(u.username)).unwrap_or_default();
            LibraryGame {
                game_id: g.id,
                key_id: k.id,
                status: Status::None,
                title: g.title,
                creator,
                classification: g.classification.unwrap_or_else(|| "other".into()),
                cover_url: g.cover_url,
                url: g.url,
                platforms,
            }
        })
        .collect();
    if let Some(dir) = st.library_cache.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&st.library_cache, serde_json::to_vec(&games).map_err(err)?);
    Ok(with_status(games, &st))
}

// Games whose lookup failed are left out, and it is an error when they all did.
#[tauri::command]
async fn check_updates(st: State<'_, AppState>, items: Vec<QueueItem>) -> Result<HashMap<u64, Status>, String> {
    let token = st.token()?;
    let settings = st.settings();
    let manifest = state::load_present(&settings.download_dir);
    let (client, token, manifest, settings) = (&st.client, &token, &manifest, &settings);
    let results: Vec<Result<(u64, Status), String>> = futures_util::stream::iter(items)
        .map(|g| async move {
            let u = api::uploads(client, token, g.game_id, g.key_id).await?;
            Ok((g.game_id, state::status(g.game_id, &u, manifest, |u| settings.wants(u, &g.classification))))
        })
        .buffer_unordered(downloads::LOOKUPS)
        .collect()
        .await;
    if results.iter().any(Result::is_ok) {
        return Ok(results.into_iter().flatten().collect());
    }
    results.into_iter().collect()
}

#[tauri::command]
async fn uploads(st: State<'_, AppState>, item: QueueItem) -> Result<Vec<UploadView>, String> {
    let token = st.token()?;
    let settings = st.settings();
    let manifest = state::load_present(&settings.download_dir);
    let list = api::uploads(&st.client, &token, item.game_id, item.key_id).await?;
    let defaults = Settings { skip_uploads: BTreeSet::new(), keep_uploads: BTreeSet::new(), ..settings.clone() };
    Ok(list
        .into_iter()
        .filter(|u| u.downloadable())
        .map(|u| UploadView {
            downloaded: state::is_current(&u, &manifest),
            skipped: !settings.wants(&u, &item.classification),
            filtered: !defaults.wants(&u, &item.classification),
            id: u.id,
            filename: u.filename,
            display_name: u.display_name.filter(|d| !d.is_empty()),
            size: u.size,
        })
        .collect())
}

#[tauri::command]
fn set_skipped(st: State<AppState>, upload_id: u64, skipped: bool, filtered: bool) -> Result<(), String> {
    persist(&st, |s| {
        s.skip_uploads.remove(&upload_id);
        s.keep_uploads.remove(&upload_id);
        // Only a choice that differs from what the settings already do is worth remembering.
        if skipped && !filtered {
            s.skip_uploads.insert(upload_id);
        } else if !skipped && filtered {
            s.keep_uploads.insert(upload_id);
        }
    })
}

#[tauri::command]
fn download(app: AppHandle, items: Vec<QueueItem>) {
    downloads::enqueue(app, items);
}

#[tauri::command]
fn cancel(st: State<AppState>, ids: Vec<JobId>) {
    let jobs = st.jobs.lock().unwrap();
    for cancel in ids.iter().filter_map(|id| jobs.get(id)) {
        cancel.notify_one();
    }
}

fn when_idle(st: &AppState) -> Result<(), String> {
    if st.jobs.lock().unwrap().is_empty() { Ok(()) } else { Err("Wait for the downloads to finish first".into()) }
}

#[tauri::command]
async fn find_junk(st: State<'_, AppState>) -> Result<Vec<Junk>, String> {
    when_idle(&st)?;
    let settings = st.settings();
    let kinds = read_library(&st).into_iter().map(|g| (g.game_id, g.classification)).collect();
    let junk = tokio::task::spawn_blocking(move || filter::find_junk(&settings, &kinds)).await.map_err(err)?;
    *st.junk.lock().unwrap() = junk.clone();
    Ok(junk)
}

// Deletes exactly what the last find_junk listed for these uploads.
#[tauri::command]
async fn delete_junk(st: State<'_, AppState>, upload_ids: Vec<u64>) -> Result<(), String> {
    when_idle(&st)?;
    let mut junk = std::mem::take(&mut *st.junk.lock().unwrap());
    junk.retain(|j| upload_ids.contains(&j.upload_id));
    let root = st.settings().download_dir;
    tokio::task::spawn_blocking(move || filter::delete_junk(&root, &junk)).await.map_err(err)?
}

#[tauri::command]
fn open_folder(st: State<AppState>, game_id: u64) -> Result<(), String> {
    let manifest = state::load_present(&st.settings().download_dir);
    let path = manifest.into_values().find(|e| e.game_id == game_id).ok_or("The downloaded files were moved or deleted")?.path;
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let settings_path = app.path().app_config_dir()?.join("settings.json");
            let mut settings = Settings::load(&settings_path);
            if settings.download_dir.as_os_str().is_empty() {
                // Minimal Linux installs don't name a Downloads folder.
                let downloads = app.path().download_dir().or_else(|_| app.path().home_dir().map(|home| home.join("Downloads")))?;
                settings.download_dir = downloads.join("ItchiAss");
            }
            let parallel = settings.parallel;
            app.manage(AppState {
                client: reqwest::Client::builder()
                    .user_agent(concat!("ItchiAss/", env!("CARGO_PKG_VERSION")))
                    .connect_timeout(Duration::from_secs(20))
                    .read_timeout(Duration::from_secs(60))
                    .build()?,
                settings: Mutex::new(settings),
                settings_path,
                library_cache: app.path().app_cache_dir()?.join("library.json"),
                manifest_lock: tokio::sync::Mutex::new(()),
                sem: Mutex::new((parallel, Arc::new(Semaphore::new(parallel.max(1))))),
                jobs: Mutex::default(),
                junk: Mutex::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            login,
            set_api_key,
            logout,
            cached_library,
            library,
            check_updates,
            uploads,
            set_skipped,
            download,
            cancel,
            find_junk,
            delete_junk,
            open_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
