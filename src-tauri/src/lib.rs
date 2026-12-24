use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// SQLite and Tauri State / Manager imports
use rusqlite::Connection;
use std::sync::Mutex;
use tauri::{Manager, State};

mod db;

// State struct to hold the SQLite connection safely across threads
pub struct DbState(pub Mutex<Connection>);

// ==============================
// Application configuration
// ==============================

#[derive(Debug, Serialize, Deserialize)]
struct AppConfig {
    /// Legacy single-path key, kept for old config files.
    library_path: Option<String>,
    /// Multi-library roots (current).
    library_paths: Option<Vec<String>>,
    /// Optional explicit override for the external player binary.
    mpv_path: Option<String>,
}

// ==============================
// Helper commands & configuration
// ==============================

#[tauri::command]
fn check_file_exists(path: String) -> bool {
    Path::new(&path).exists()
}

fn get_config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    // Config lives in the platform app-data directory, never the working
    // directory (which is arbitrary for a GUI app):
    //   Windows : %LOCALAPPDATA%\com.charlton.animeoffline
    //   macOS   : ~/Library/Application Support/com.charlton.animeoffline
    //   Linux   : ~/.config/com.charlton.animeoffline
    let app_dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| format!("Failed to locate app data directory: {}", error))?;

    fs::create_dir_all(&app_dir)
        .map_err(|error| format!("Failed to create config directory: {}", error))?;

    Ok(app_dir.join("configuration.json"))
}

#[tauri::command]
fn save_library_paths(app: tauri::AppHandle, paths: Vec<String>) -> Result<(), String> {
    let config_path = get_config_path(&app)?;
    let mut config: AppConfig = if config_path.exists() {
        let json = fs::read_to_string(&config_path).map_err(|error| error.to_string())?;
        serde_json::from_str(&json).unwrap_or(AppConfig {
            library_path: None,
            library_paths: None,
            mpv_path: None,
        })
    } else {
        AppConfig {
            library_path: None,
            library_paths: None,
            mpv_path: None,
        }
    };
    config.library_paths = Some(paths.clone());
    config.library_path = paths.first().cloned();
    let json = serde_json::to_string_pretty(&config).map_err(|error| error.to_string())?;
    fs::write(&config_path, json).map_err(|error| error.to_string())?;
    Ok(())
}

#[tauri::command]
fn load_library_paths(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    let config_path = get_config_path(&app)?;
    if !config_path.exists() {
        return Ok(vec![]);
    }
    let json = fs::read_to_string(&config_path).map_err(|error| error.to_string())?;
    let config: AppConfig = serde_json::from_str(&json).map_err(|error| error.to_string())?;
    let mut out = config.library_paths.unwrap_or_default();
    if out.is_empty() {
        if let Some(legacy) = config.library_path {
            out.push(legacy);
        }
    }
    out.retain(|p| !p.is_empty());
    Ok(out)
}

// ==============================
// User data storage (SQLite)
// ==============================
// The frontend treats localStorage as a synchronous cache and SQLite as the
// source of truth: it hydrates from these commands on launch (newest
// lastOpenedAt wins) and writes through on every change. If the database is
// unavailable the app silently degrades to localStorage-only.

#[tauri::command]
fn save_watch_record(state: State<'_, DbState>, record: db::WatchRecord) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::save_watch_record(&conn, &record).map_err(|e| e.to_string())
}

#[tauri::command]
fn load_watch_records(state: State<'_, DbState>) -> Result<Vec<db::WatchRecord>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::load_watch_records(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_watch_record(state: State<'_, DbState>, path: String) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::delete_watch_record(&conn, &path).map_err(|e| e.to_string())
}

#[tauri::command]
fn load_favorites(state: State<'_, DbState>) -> Result<Vec<String>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::load_favorites(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
fn save_favorites(state: State<'_, DbState>, paths: Vec<String>) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::replace_favorites(&conn, &paths).map_err(|e| e.to_string())
}

// ==============================
// External player resolution & launch
// ==============================
// Order of precedence: explicit user override -> binary bundled inside the app
// (see tauri.windows.conf.json `bundle.resources`) -> system PATH -> common
// install locations. Launching from Rust means no shell-plugin scope entries
// are needed at all.

fn bundled_mpv(app: &tauri::AppHandle) -> Option<PathBuf> {
    let dir = app.path().resource_dir().ok()?;
    let name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
    let candidate = dir.join("mpv").join(name);
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

fn probe_on_path(bin: &str) -> bool {
    std::process::Command::new(bin)
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn resolve_mpv(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    // 1. explicit user override from configuration.json
    if let Ok(config_path) = get_config_path(app) {
        if config_path.exists() {
            if let Ok(json) = fs::read_to_string(&config_path) {
                if let Ok(cfg) = serde_json::from_str::<AppConfig>(&json) {
                    if let Some(custom) = cfg.mpv_path {
                        let p = PathBuf::from(&custom);
                        if p.exists() {
                            return Ok(p);
                        }
                    }
                }
            }
        }
    }
    // 2. bundled with the app
    if let Some(p) = bundled_mpv(app) {
        return Ok(p);
    }
    // 3. on PATH
    if probe_on_path("mpv") {
        return Ok(PathBuf::from("mpv"));
    }
    // 4. common install locations
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Program Files\mpv\mpv.exe"));
        if let Ok(home) = std::env::var("USERPROFILE") {
            candidates.push(PathBuf::from(&home).join(r"scoop\shims\mpv.exe"));
            candidates.push(PathBuf::from(&home).join(r"chocolatey\bin\mpv.exe"));
        }
    } else {
        candidates.push(PathBuf::from("/opt/homebrew/bin/mpv"));
        candidates.push(PathBuf::from("/usr/local/bin/mpv"));
        candidates.push(PathBuf::from("/usr/bin/mpv"));
        candidates.push(PathBuf::from("/Applications/mpv.app/Contents/MacOS/mpv"));
    }
    candidates.into_iter().find(|p| p.exists()).ok_or_else(|| {
        "mpv was not found. Install it, or point KuraPlay at it in Settings > Playback.".to_string()
    })
}

#[tauri::command]
fn resolve_player(app: tauri::AppHandle) -> Result<String, String> {
    Ok(resolve_mpv(&app)?.to_string_lossy().to_string())
}

#[tauri::command]
fn set_mpv_path(app: tauri::AppHandle, path: Option<String>) -> Result<(), String> {
    let config_path = get_config_path(&app)?;
    let mut config: AppConfig = if config_path.exists() {
        let json = fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
        serde_json::from_str(&json).map_err(|e| e.to_string())?
    } else {
        AppConfig {
            library_path: None,
            library_paths: None,
            mpv_path: None,
        }
    };
    config.mpv_path = path;
    let json = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    fs::write(&config_path, json).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn spawn_player(app: tauri::AppHandle, media_path: String, start_seconds: f64) -> Result<u32, String> {
    let bin = resolve_mpv(&app)?;
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--save-position-on-quit");
    if start_seconds > 5.0 {
        cmd.arg(format!("--start={}", start_seconds.floor()));
    }
    cmd.arg(&media_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: no console window flash.
        cmd.creation_flags(0x00000008 | 0x00000200);
    }
    let child = cmd
        .spawn()
        .map_err(|error| format!("Failed to launch mpv: {}", error))?;
    Ok(child.id())
}

// ==============================
// Native titlebar theming
// ==============================
// Keeps the native window frame (stable maximize/restore/snap) but paints it
// to match the app theme: immersive dark mode on all supported Windows
// versions, and caption/text colors on Windows 11+ via DWM attributes 35/36.
// No-ops everywhere else.

#[tauri::command]
fn set_titlebar_colors(caption: String, text: String, dark: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetActiveWindow() -> isize;
            fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, data: *const u32, size: u32) -> i32;
        }
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        const DWMWA_CAPTION_COLOR: u32 = 35;
        const DWMWA_TEXT_COLOR: u32 = 36;

        fn colorref(hex: &str) -> Option<u32> {
            let h = hex.trim_start_matches('#');
            if h.len() != 6 {
                return None;
            }
            let r = u32::from_str_radix(&h[0..2], 16).ok()?;
            let g = u32::from_str_radix(&h[2..4], 16).ok()?;
            let b = u32::from_str_radix(&h[4..6], 16).ok()?;
            Some((b << 16) | (g << 8) | r) // COLORREF is 0x00BBGGRR
        }

        let hwnd = unsafe { GetActiveWindow() };
        if hwnd == 0 {
            return Ok(());
        }
        let dark_flag: u32 = if dark { 1 } else { 0 };
        unsafe {
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark_flag, 4);
            if let Some(c) = colorref(&caption) {
                DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &c, 4);
            }
            if let Some(t) = colorref(&text) {
                DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &t, 4);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (&caption, &text, &dark);
    }
    Ok(())
}

// ==============================
// Poster disk cache (offline finalizer)
// ==============================
// Downloads remote cover art once into <app-data>/posters/<hash>.<ext> and
// returns the local path; the frontend serves it via the asset protocol, so
// a library that has been online once renders fully offline forever.

#[tauri::command]
async fn cache_image(app: tauri::AppHandle, url: String) -> Result<String, String> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(|e| e.to_string())?
        .join("posters");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    let clean = url.split('?').next().unwrap_or(&url);
    let raw_ext = clean.rsplit('.').next().unwrap_or("jpg");
    let ext = if matches!(raw_ext, "jpg" | "jpeg" | "png" | "webp") { raw_ext } else { "jpg" };
    let path = dir.join(format!("{:x}.{}", hasher.finish(), ext));

    if path.exists() {
        return Ok(path.to_string_lossy().to_string());
    }

    let client = Client::new();
    let bytes = client
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;

    fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

// ==============================
// Local AniList metadata save/load
// ==============================

#[tauri::command]
fn save_anilist_metadata(path: String, data: serde_json::Value) -> Result<String, String> {
    let mut metadata_path = PathBuf::from(&path);
    metadata_path.push("animeoffline.json");

    let json = serde_json::to_string_pretty(&data)
        .map_err(|error| format!("Failed to create metadata JSON: {}", error))?;

    fs::write(&metadata_path, json)
        .map_err(|error| format!("Failed to save metadata: {}", error))?;

    Ok(metadata_path.to_string_lossy().to_string())
}

#[tauri::command]
fn load_anilist_metadata(path: String) -> Result<Option<serde_json::Value>, String> {
    let mut metadata_path = PathBuf::from(&path);
    metadata_path.push("animeoffline.json");

    if !metadata_path.exists() {
        return Ok(None);
    }

    let json = fs::read_to_string(&metadata_path)
        .map_err(|error| format!("Failed to read metadata: {}", error))?;

    let val: serde_json::Value = serde_json::from_str(&json)
        .map_err(|error| format!("Failed to parse metadata: {}", error))?;

    Ok(Some(val))
}

// ==============================
// Tauri application entry point
// ==============================

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        // The database opens inside the platform app-data directory, after
        // the AppHandle exists. A relative path would resolve against the
        // process working directory, which is arbitrary for a GUI app.
        .setup(|app| {
            let data_dir = app
                .path()
                .app_local_data_dir()
                .map_err(|error| format!("Failed to locate app data directory: {}", error))?;

            fs::create_dir_all(&data_dir)
                .map_err(|error| format!("Failed to create app data directory: {}", error))?;

            let conn = Connection::open(data_dir.join("anime_offline.db"))
                .map_err(|error| format!("Failed to open database: {}", error))?;

            db::init_db(&conn).map_err(|error| format!("Failed to initialize database: {}", error))?;

            app.manage(DbState(Mutex::new(conn)));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            check_file_exists,
            save_anilist_metadata,
            load_anilist_metadata,
            save_watch_record,
            load_watch_records,
            delete_watch_record,
            load_favorites,
            save_favorites,
            resolve_player,
            set_mpv_path,
            spawn_player,
            set_titlebar_colors,
            cache_image,
            save_library_paths,
            load_library_paths
        ])
        .run(tauri::generate_context!())
        .expect("error while running animeoffline application");
}
