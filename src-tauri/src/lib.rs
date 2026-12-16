use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager,
    Emitter,
};

use serde_json;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use sysinfo::{System, ProcessesToUpdate};
use std::io::{Read, Write};
use std::fs;
use std::path::Path;
use std::time::Duration;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use std::process::Command;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_updater::{Update as TauriPendingUpdate, UpdaterExt};

mod cloudflare_tunnel;
use cloudflare_tunnel::{
    cloudflare_is_authenticated, cloudflare_known_routes, cloudflare_login, cloudflare_quick_config,
    prepare_cloudflare_tunnel, probe_public_url,
};
mod procman;
use procman::{open_devstack_terminal, proc_list, proc_start, proc_stop, proc_stop_all};
mod site_config;
use site_config::{
    apache_config_stale, apache_config_test, apply_apache_sites, build_ca_bundle,
    ensure_php_extension, flush_dns_and_check, install_php_ext_from_zip, list_files, mkcert_generate,
    mkcert_install, port_owner, read_text_file, run_program, set_user_env, stop_windows_service, sync_hosts_domains,
    write_managed_block,
};
mod agent_api;
mod db_tools;
use db_tools::{mysql_dump, mysql_exec, mysql_import};

#[cfg(target_os = "windows")]
const WINDOWS_STARTUP_TASK_NAME: &str = "DevStack Startup";
const APP_UPDATE_API_URL: &str = "https://api.github.com/repos/holdon1996/dev-stack/releases/latest";

pub(crate) struct AppState {
    pub(crate) sys: Mutex<System>,
    last_process_refresh: AtomicU64, // epoch ms of last refresh
    last_stats_refresh: AtomicU64,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pending_update: Mutex<Option<TauriPendingUpdate>>,
    devstack_dir: Mutex<Option<String>>,
}

#[derive(Debug)]
struct GithubReleaseInfo {
    latest_version: String,
    notes: String,
    published_at: Option<String>,
    html_url: String,
    download_url: Option<String>,
    asset_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    published_at: Option<String>,
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, Serialize)]
struct AppUpdateInfo {
    current_version: String,
    latest_version: String,
    available: bool,
    notes: String,
    published_at: Option<String>,
    html_url: String,
    download_url: Option<String>,
    asset_name: Option<String>,
    can_install: bool,
    source: String,
    native_configured: bool,
}

#[cfg(all(target_os = "windows", not(debug_assertions)))]
fn ensure_elevated_on_startup() -> bool {
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

    if unsafe { IsUserAnAdmin() } != 0 {
        return false;
    }

    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(_) => return false,
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg_line = args
        .iter()
        .map(|arg| quote_windows_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");

    shell_execute("runas", &exe.to_string_lossy(), Some(&arg_line), None, 1).is_ok()
}

#[cfg(not(all(target_os = "windows", not(debug_assertions))))]
fn ensure_elevated_on_startup() -> bool {
    false
}

#[tauri::command]
fn is_app_elevated() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::IsUserAnAdmin;
        unsafe { IsUserAnAdmin() != 0 }
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Visual C++ 2015-2022 x64 runtime, needed by the Apache (VS17/VS18) and MySQL builds;
/// without it httpd.exe exits at once and Start only reports a timeout.
#[tauri::command]
fn vc_runtime_installed() -> bool {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    use winreg::RegKey;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    [KEY_WOW64_64KEY, KEY_WOW64_32KEY].iter().any(|view| {
        hklm.open_subkey_with_flags(r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64", KEY_READ | view)
            .and_then(|key| key.get_value::<u32, _>("Installed"))
            .map(|v| v == 1)
            .unwrap_or(false)
    })
}

/// Starts an elevated DevStack and exits this one, so two instances (two tray icons, both
/// stopping services on close) never run side by side. `app.exit` skips CloseRequested, so
/// the services keep running for the new instance to adopt. Off the main thread: the UAC
/// prompt blocks until answered.
#[tauri::command(async)]
fn relaunch_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        if is_app_elevated() {
            return Ok(());
        }

        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let args = std::env::args()
            .skip(1)
            .map(|arg| quote_windows_arg(&arg))
            .collect::<Vec<_>>()
            .join(" ");
        shell_execute("runas", &exe.to_string_lossy(), Some(&args), None, 1)?;
        app.exit(0);
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
        Err("Administrator relaunch is only supported on Windows".into())
    }
}

fn detect_install_base_dir_internal() -> Result<Option<String>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let Some(parent) = exe.parent() else {
        return Ok(None);
    };

    let parent_str = parent.to_string_lossy().replace("\\", "/");
    let lower = parent_str.to_lowercase();

    if lower.contains("/src-tauri/target/debug")
        || lower.contains("/src-tauri/target/release")
        || lower.contains("/target/debug")
        || lower.contains("/target/release")
    {
        return Ok(None);
    }

    Ok(Some(parent_str.trim_end_matches('/').to_string()))
}

fn cleanup_webview_state_for_fresh_install() -> Result<(), String> {
    let Some(base_dir) = detect_install_base_dir_internal()? else {
        return Ok(());
    };

    let install_dir = Path::new(&base_dir);
    fs::create_dir_all(install_dir).map_err(|e| e.to_string())?;

    let marker = install_dir.join(".devstack-install");
    let was_fresh_install = !marker.exists();
    fs::write(&marker, b"installed").map_err(|e| e.to_string())?;

    if !was_fresh_install {
        return Ok(());
    }

    let local_app_data = std::env::var("LOCALAPPDATA").map_err(|e| e.to_string())?;
    for dir_name in ["com.devstack.app", "com.devstack.desktop"] {
        let target = Path::new(&local_app_data).join(dir_name);
        if target.exists() {
            let _ = fs::remove_dir_all(&target);
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn shell_execute(
    verb: &str,
    file: &str,
    parameters: Option<&str>,
    directory: Option<&str>,
    show_cmd: i32,
) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let verb_w = to_wide_null(verb);
    let file_w = to_wide_null(file);
    let params_w = parameters.map(to_wide_null);
    let dir_w = directory.map(to_wide_null);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ref().map_or(std::ptr::null(), |value| value.as_ptr()),
            dir_w.as_ref().map_or(std::ptr::null(), |value| value.as_ptr()),
            show_cmd,
        )
    };

    if (result as isize) > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {}", result as isize))
    }
}

#[cfg(target_os = "windows")]
fn quote_windows_arg(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".to_string();
    }
    let needs_quotes = value.chars().any(|ch| ch.is_whitespace() || ch == '"');
    if !needs_quotes {
        return value.to_string();
    }

    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in value.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                quoted.push(ch);
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

fn has_utf8_bom(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xEF, 0xBB, 0xBF])
}

/// Strips every leading UTF-8 BOM: editors and older builds stacked several onto
/// the hosts file, and a BOM glued to the first entry makes Windows ignore that line.
fn strip_utf8_bom(mut bytes: &[u8]) -> &[u8] {
    while has_utf8_bom(bytes) {
        bytes = &bytes[3..];
    }
    bytes
}

#[tauri::command(async)]
fn get_start_on_boot() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
        let output = Command::new("schtasks.exe")
            .args(["/Query", "/TN", WINDOWS_STARTUP_TASK_NAME, "/FO", "LIST", "/V"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if !output.status.success() {
            return Ok(false);
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Ok(stdout
            .to_lowercase()
            .contains(&exe_path.to_string_lossy().to_lowercase()));
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(false)
    }
}

#[tauri::command(async)]
fn set_start_on_boot(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new("schtasks.exe");
        if enabled {
            let task_run = format!("{} --minimized", quote_windows_arg(&exe_path.to_string_lossy()));
            cmd.args([
                "/Create",
                "/TN",
                WINDOWS_STARTUP_TASK_NAME,
                "/TR",
                &task_run,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/F",
            ]);
        } else {
            cmd.args(["/Delete", "/TN", WINDOWS_STARTUP_TASK_NAME, "/F"]);
        }

        let output = cmd
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            return Ok(());
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !stderr.is_empty() {
            return Err(stderr);
        }
        if !stdout.is_empty() {
            return Err(stdout);
        }
        if !enabled {
            return Ok(());
        }
        return Err("Failed to update scheduled startup task. Run DevStack as Administrator.".into());
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = enabled;
        Err("Scheduled startup is only supported on Windows".into())
    }
}

fn copy_first_existing_template(dest_path: &Path, target_name: &str, candidates: &[&str]) -> Result<bool, String> {
    for candidate in candidates {
        let source = dest_path.join(candidate);
        if source.exists() {
            fs::copy(&source, dest_path.join(target_name))
                .map_err(|e| e.to_string())?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn normalize_version_for_compare(input: &str) -> Vec<u32> {
    input
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect()
}

fn is_version_newer(candidate: &str, current: &str) -> bool {
    use std::cmp::Ordering;

    let left = normalize_version_for_compare(candidate);
    let right = normalize_version_for_compare(current);
    let max_len = left.len().max(right.len());

    for idx in 0..max_len {
        let l = *left.get(idx).unwrap_or(&0);
        let r = *right.get(idx).unwrap_or(&0);
        match l.cmp(&r) {
            Ordering::Greater => return true,
            Ordering::Less => return false,
            Ordering::Equal => {}
        }
    }

    false
}

fn pick_release_download_asset(assets: &[GithubReleaseAsset]) -> Option<&GithubReleaseAsset> {
    let preferred_suffixes = [
        "-setup.exe",
        ".msi",
        ".exe",
        ".nsis.zip",
        ".msi.zip",
    ];

    for suffix in preferred_suffixes {
        if let Some(asset) = assets.iter().find(|asset| asset.name.to_lowercase().ends_with(suffix)) {
            return Some(asset);
        }
    }

    assets.first()
}

fn supports_direct_installer(asset_name: Option<&str>, download_url: Option<&str>) -> bool {
    let candidate = asset_name
        .or(download_url)
        .unwrap_or_default()
        .to_lowercase();

    candidate.ends_with(".msi") || candidate.ends_with(".exe")
}

async fn fetch_github_latest_release_info() -> Result<GithubReleaseInfo, String> {
    let client = reqwest::Client::builder()
        .user_agent("DevStack-Updater")
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;

    let response = client
        .get(APP_UPDATE_API_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("No published GitHub release found yet".into());
    }

    let response = response.error_for_status().map_err(|e| e.to_string())?;
    let release: GithubLatestRelease = response.json().await.map_err(|e| e.to_string())?;
    let latest_version = release.tag_name.trim().trim_start_matches('v').to_string();
    let selected_asset = pick_release_download_asset(&release.assets);

    Ok(GithubReleaseInfo {
        latest_version,
        notes: release.body.unwrap_or_default().trim().to_string(),
        published_at: release.published_at,
        html_url: release.html_url,
        download_url: selected_asset.map(|asset| asset.browser_download_url.clone()),
        asset_name: selected_asset.map(|asset| asset.name.clone()),
    })
}

async fn download_update_asset_with_progress(
    app: &tauri::AppHandle,
    url: &str,
    dest_path: &Path,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let client = reqwest::Client::builder()
        .user_agent("DevStack-Updater")
        .timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    let response = response.error_for_status().map_err(|e| e.to_string())?;
    let total_size = response.content_length().unwrap_or(0);

    let _ = app.emit(
        "app-update-download",
        serde_json::json!({
            "event": "Started",
            "data": {
                "contentLength": total_size
            }
        }),
    );

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let mut body = response.bytes_stream();
    let mut bytes = Vec::new();

    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let chunk_length = chunk.len() as u64;
        bytes.extend_from_slice(&chunk);

        let _ = app.emit(
            "app-update-download",
            serde_json::json!({
                "event": "Progress",
                "data": {
                    "chunkLength": chunk_length
                }
            }),
        );
    }

    fs::write(dest_path, &bytes).map_err(|e| e.to_string())?;

    let _ = app.emit(
        "app-update-download",
        serde_json::json!({
            "event": "Finished"
        }),
    );

    Ok(())
}

#[cfg(target_os = "windows")]
fn launch_downloaded_update_installer(installer_path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let extension = installer_path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_lowercase();

    match extension.as_str() {
        "msi" => {
            Command::new("msiexec.exe")
                .args([
                    "/i",
                    installer_path.to_string_lossy().as_ref(),
                    "/passive",
                    "/norestart",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        "exe" => {
            Command::new(installer_path)
                // Tauri's NSIS installer can relaunch the app after a silent install
                // when the `/R` flag is present. Without it, the updated app installs
                // successfully but stays closed after the current process exits.
                .args(["/S", "/R"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        _ => Err("Unsupported update installer type".into()),
    }
}

#[tauri::command]
async fn check_app_update(app: tauri::AppHandle, state: tauri::State<'_, AppState>) -> Result<AppUpdateInfo, String> {
    let current_version = app.package_info().version.to_string();
    let mut native_configured = false;
    let github_latest = fetch_github_latest_release_info().await?;

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if let Ok(updater) = app.updater() {
            native_configured = true;
            if let Ok(update) = updater.check().await {
                let update_info = if let Some(update) = update {
                    let native_version = update.version.clone();
                    let native_matches_latest = normalize_version_for_compare(&native_version)
                        == normalize_version_for_compare(&github_latest.latest_version);

                    if native_matches_latest {
                        let native_current_version = update.current_version.clone();
                        let native_notes = update.body.clone().unwrap_or_default().trim().to_string();
                        let native_published_at = update.date.as_ref().map(|d| d.to_string());
                        *state.pending_update.lock().unwrap() = Some(update);

                        AppUpdateInfo {
                            current_version: native_current_version,
                            latest_version: github_latest.latest_version.clone(),
                            available: true,
                            notes: if github_latest.notes.is_empty() {
                                native_notes
                            } else {
                                github_latest.notes.clone()
                            },
                            published_at: github_latest
                                .published_at
                                .clone()
                                .or(native_published_at),
                            html_url: github_latest.html_url.clone(),
                            download_url: github_latest.download_url.clone(),
                            asset_name: github_latest.asset_name.clone(),
                            can_install: true,
                            source: "tauri".into(),
                            native_configured: true,
                        }
                    } else {
                        *state.pending_update.lock().unwrap() = None;

                        AppUpdateInfo {
                            current_version: current_version.clone(),
                            latest_version: github_latest.latest_version.clone(),
                            available: is_version_newer(&github_latest.latest_version, &current_version),
                            notes: github_latest.notes.clone(),
                            published_at: github_latest.published_at.clone(),
                            html_url: github_latest.html_url.clone(),
                            download_url: github_latest.download_url.clone(),
                            asset_name: github_latest.asset_name.clone(),
                            can_install: supports_direct_installer(
                                github_latest.asset_name.as_deref(),
                                github_latest.download_url.as_deref(),
                            ),
                            source: "github".into(),
                            native_configured: true,
                        }
                    }
                } else {
                    *state.pending_update.lock().unwrap() = None;

                    AppUpdateInfo {
                        current_version: current_version.clone(),
                        latest_version: github_latest.latest_version.clone(),
                        available: is_version_newer(&github_latest.latest_version, &current_version),
                        notes: github_latest.notes.clone(),
                        published_at: github_latest.published_at.clone(),
                        html_url: github_latest.html_url.clone(),
                        download_url: github_latest.download_url.clone(),
                        asset_name: github_latest.asset_name.clone(),
                        can_install: supports_direct_installer(
                            github_latest.asset_name.as_deref(),
                            github_latest.download_url.as_deref(),
                        ),
                        source: "github".into(),
                        native_configured: true,
                    }
                };

                return Ok(update_info);
            }
        }
    }

    let can_install = supports_direct_installer(
        github_latest.asset_name.as_deref(),
        github_latest.download_url.as_deref(),
    );

    Ok(AppUpdateInfo {
        current_version: current_version.clone(),
        latest_version: github_latest.latest_version.clone(),
        available: is_version_newer(&github_latest.latest_version, &current_version),
        notes: github_latest.notes,
        published_at: github_latest.published_at,
        html_url: github_latest.html_url,
        download_url: github_latest.download_url,
        asset_name: github_latest.asset_name,
        can_install,
        source: "github".into(),
        native_configured,
    })
}

#[tauri::command(async)]
fn open_external_target(target: String) -> Result<(), String> {
    // ShellExecute, not `cmd /C start`: cmd treats `&`, `|` and `^` in a URL as commands.
    #[cfg(target_os = "windows")]
    {
        const SW_SHOWNORMAL: i32 = 1;
        return shell_execute("open", &target, None, None, SW_SHOWNORMAL);
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&target)
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&target)
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    #[allow(unreachable_code)]
    Err("Opening external targets is not supported on this platform".into())
}

#[tauri::command]
async fn install_app_update(app: tauri::AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let pending_update = {
            let mut guard = state.pending_update.lock().unwrap();
            guard.take()
        };

        if let Some(update) = pending_update {
            let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let app_handle = app.clone();
            let started_flag = started.clone();

            update
                .download_and_install(
                    move |chunk_length, content_length| {
                        if !started_flag.swap(true, Ordering::SeqCst) {
                            let _ = app_handle.emit(
                                "app-update-download",
                                serde_json::json!({
                                    "event": "Started",
                                    "data": {
                                        "contentLength": content_length
                                    }
                                }),
                            );
                        }

                        let _ = app_handle.emit(
                            "app-update-download",
                            serde_json::json!({
                                "event": "Progress",
                                "data": {
                                    "chunkLength": chunk_length
                                }
                            }),
                        );
                    },
                    || {
                        let _ = app.emit(
                            "app-update-download",
                            serde_json::json!({
                                "event": "Finished"
                            }),
                        );
                        // On Windows the plugin runs the installer and exits the process itself,
                        // so DevStack's services must be stopped now or they are left unsupervised.
                        stop_devstack_processes(&app);
                    },
                )
                .await
                .map_err(|e| e.to_string())?;

            #[cfg(not(target_os = "windows"))]
            app.request_restart();

            return Ok(());
        }

        let github_latest = fetch_github_latest_release_info().await?;
        let download_url = github_latest
            .download_url
            .as_deref()
            .ok_or_else(|| "No downloadable latest installer was found".to_string())?;
        let asset_name = github_latest
            .asset_name
            .clone()
            .ok_or_else(|| "The latest release asset is missing a filename".to_string())?;

        if !supports_direct_installer(Some(&asset_name), Some(download_url)) {
            return Err("The latest release does not expose a directly installable Windows asset".into());
        }

        #[cfg(target_os = "windows")]
        {
            let temp_root = std::env::temp_dir()
                .join("devstack-updater")
                .join(github_latest.latest_version.clone());
            let installer_path = temp_root.join(asset_name);

            download_update_asset_with_progress(&app, download_url, &installer_path).await?;

            let _ = app.emit(
                "app-update-download",
                serde_json::json!({
                    "event": "Installing"
                }),
            );

            launch_downloaded_update_installer(&installer_path)?;
            stop_devstack_processes(&app);
            app.exit(0);
            return Ok(());
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = github_latest;
            return Err("Direct latest-installer updates are only implemented for Windows".into());
        }
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = app;
        let _ = state;
        Err("Native updater is not supported on this platform".into())
    }
}

fn build_default_mysql_ini(mysql_root: &str, mysql_port: u16) -> String {
    let data_dir = format!("{}/data", mysql_root);
    format!(
        "[mysqld]\r\nport={port}\r\nbasedir={root}\r\ndatadir={data}\r\ncharacter-set-server=utf8mb4\r\ncollation-server=utf8mb4_unicode_ci\r\nexplicit_defaults_for_timestamp=ON\r\nmax_allowed_packet=1G\r\nbind-address=127.0.0.1\r\ninnodb_buffer_pool_size=512M\r\ninnodb_log_file_size=256M\r\ninnodb_flush_log_at_trx_commit=2\r\ninnodb_flush_method=normal\r\ntmp_table_size=256M\r\nmax_heap_table_size=256M\r\ntable_open_cache=4096\r\nthread_cache_size=32\r\n\r\n[client]\r\nport={port}\r\ndefault-character-set=utf8mb4\r\n",
        port = mysql_port,
        root = mysql_root,
        data = data_dir
    )
}

// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[tauri::command(async)]
fn check_ports_status(ports: Vec<u16>) -> Vec<bool> {
    // The OS listener table answers in ~0.1 ms. Probing with connect() made every free port
    // wait out a timeout (a refused loopback connect takes ~2 s on Windows), ~165 ms a call.
    let open = listening_ports();
    ports.iter().map(|port| *port != 0 && open.contains(port)).collect()
}

/// TCP ports something listens on: every IPv4 listener, plus IPv6 listeners on `[::]`
/// (dual-stack sockets also accept IPv4). An IPv6-only `[::1]` listener does not block
/// DevStack's IPv4 services, so it does not count.
#[cfg(target_os = "windows")]
fn listening_ports() -> std::collections::HashSet<u16> {
    use windows_sys::Win32::Foundation::NO_ERROR;
    use windows_sys::Win32::NetworkManagement::IpHelper::GetExtendedTcpTable;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    const TCP_TABLE_OWNER_PID_LISTENER: i32 = 3;

    let mut ports = std::collections::HashSet::new();
    // MIB_TCPROW_OWNER_PID is 24 bytes with the port at offset 8; MIB_TCP6ROW_OWNER_PID is
    // 56 bytes with the 16-byte local address first and the port at offset 20.
    for (family, row_size, port_at) in [(AF_INET as u32, 24usize, 8usize), (AF_INET6 as u32, 56, 20)] {
        // The table can grow between the size query and the read: retry a few times.
        let mut table = None;
        for _ in 0..3 {
            let mut size = 0u32;
            unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            let mut buf = vec![0u8; size as usize + 1024];
            size = buf.len() as u32;
            let ret = unsafe { GetExtendedTcpTable(buf.as_mut_ptr() as *mut _, &mut size, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if ret == NO_ERROR {
                table = Some(buf);
                break;
            }
        }
        let Some(buf) = table else { continue };
        let count = u32::from_le_bytes(buf[0..4].try_into().unwrap_or([0; 4])) as usize;
        for i in 0..count {
            let row = 4 + i * row_size;
            let Some(bytes) = buf.get(row..row + row_size) else { break };
            if family == AF_INET6 as u32 && bytes[..16].iter().any(|b| *b != 0) {
                continue;
            }
            // The port is in network byte order in the low two bytes of the DWORD.
            ports.insert(u16::from_be_bytes([bytes[port_at], bytes[port_at + 1]]));
        }
    }
    ports
}

#[cfg(not(target_os = "windows"))]
fn listening_ports() -> std::collections::HashSet<u16> {
    std::collections::HashSet::new()
}

#[tauri::command(async)]
fn kill_process_by_name(state: tauri::State<'_, AppState>, name: String) -> bool {
    kill_process_by_name_exact(state, name, None)
}

/// Lower-case, backslash-separated directory prefix ending in `\`.
fn dir_prefix(dir: &str) -> Option<String> {
    let d = dir.trim().replace('/', "\\").to_lowercase();
    let d = d.trim_end_matches('\\');
    (!d.is_empty()).then(|| format!("{d}\\"))
}

/// Kills processes named `name` whose executable lives under `under_dir`.
/// The app runs elevated, so a bare name match would also kill other tools'
/// php.exe / httpd.exe / mysqld.exe; a process whose path cannot be read is spared.
/// Refreshes what DevStack reads from processes: name, exe (once), memory, parent and start
/// time. CPU/disk usage, command lines and environments are skipped (about half the cost).
pub(crate) fn refresh_processes_light(sys: &mut System) {
    use sysinfo::{ProcessRefreshKind, UpdateKind};
    let kind = ProcessRefreshKind::nothing().with_memory().with_exe(UpdateKind::OnlyIfNotSet);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
}

fn kill_by_name_under(sys: &mut System, name: &str, under_dir: Option<&str>) -> bool {
    refresh_processes_light(sys);
    let target_name = name.to_lowercase();
    let prefix = under_dir.and_then(dir_prefix);
    let mut any_killed = false;
    for process in sys.processes().values() {
        if process.name().to_str().unwrap_or("").to_lowercase() != target_name {
            continue;
        }
        if let Some(prefix) = &prefix {
            let exe = process.exe().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !exe.starts_with(prefix.as_str()) {
                continue;
            }
        }
        if terminate_pid(process.pid().as_u32()) {
            any_killed = true;
        }
    }
    any_killed
}

/// `under_dir` defaults to the DevStack folder; only binaries inside it are killed.
/// With no folder known nothing is killed: a bare name match would hit other tools.
#[tauri::command(async)]
fn kill_process_by_name_exact(state: tauri::State<'_, AppState>, name: String, under_dir: Option<String>) -> bool {
    let dir = under_dir
        .filter(|d| dir_prefix(d).is_some())
        .or_else(|| state.devstack_dir.lock().unwrap().clone());
    let Some(dir) = dir else { return false };
    let mut sys = state.sys.lock().unwrap();
    kill_by_name_under(&mut sys, &name, Some(&dir))
}

/// Appends a line to `<devstack>/logs/devstack-app.log` (kept under ~2 MB, one
/// rotated copy), so teammates can send the app's errors when asking for help.
#[tauri::command]
fn append_app_log(state: tauri::State<'_, AppState>, line: String) {
    let Some(dir) = state.devstack_dir.lock().unwrap().clone() else { return };
    let logs = Path::new(&dir).join("logs");
    let _ = fs::create_dir_all(&logs);
    let path = logs.join("devstack-app.log");
    if fs::metadata(&path).map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(false) {
        let _ = fs::rename(&path, logs.join("devstack-app.log.1"));
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{}", line.replace('\n', "\n    "));
    }
}

/// The DevStack folder from settings, used to scope process kills.
#[tauri::command]
fn set_devstack_dir(state: tauri::State<'_, AppState>, dir: String) {
    // An empty value keeps the folder detected at startup (or set earlier).
    if dir_prefix(&dir).is_some() {
        *state.devstack_dir.lock().unwrap() = Some(dir);
    }
}

const SERVICE_EXES: [&str; 7] = ["httpd.exe", "mysqld.exe", "redis-server.exe", "php-cgi.exe", "php.exe", "mailpit.exe", "minio.exe"];

/// Ends a process directly with TerminateProcess. sysinfo's `Process::kill` spawns a
/// `taskkill.exe` per process on Windows (0.2-1 s each), which made stopping pools,
/// Apache and the whole app slow.
#[cfg(target_os = "windows")]
pub(crate) fn terminate_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = TerminateProcess(handle, 1) != 0;
        CloseHandle(handle);
        ok
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn terminate_pid(pid: u32) -> bool {
    std::process::Command::new("kill").args(["-9", &pid.to_string()]).status().is_ok_and(|s| s.success())
}

/// Stops the processes DevStack started (procman + service binaries inside the
/// DevStack folder). Runs on window close and tray Quit, so Alt+F4 behaves the same.
fn stop_devstack_processes(app: &tauri::AppHandle) {
    agent_api::agent_api_stop();
    proc_stop_all();
    let state = app.state::<AppState>();
    let dir = state.devstack_dir.lock().unwrap().clone();
    let Some(prefix) = dir.as_deref().and_then(dir_prefix) else { return };
    // One process scan for all service binaries (a full scan per name took ~1 s in total).
    let mut sys = state.sys.lock().unwrap();
    refresh_processes_light(&mut sys);
    for process in sys.processes().values() {
        let name = process.name().to_str().unwrap_or("").to_lowercase();
        let exe = process.exe().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if SERVICE_EXES.contains(&name.as_str()) && exe.starts_with(prefix.as_str()) {
            terminate_pid(process.pid().as_u32());
        }
    }
}

/// Set once quitting starts: the tray must not bring the window back while services stop.
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hides the window at once and stops DevStack's processes in the background before
/// exiting, so closing never looks frozen while services shut down.
fn quit_in_background(app: &tauri::AppHandle) {
    if QUITTING.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // Exit even if stopping fails (e.g. a poisoned lock): never leave a hidden app behind.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stop_devstack_processes(&app)));
        app.exit(0);
    });
}

/// Shows the main window, unless the app is already quitting.
pub(crate) fn show_main_window(app: &tauri::AppHandle) {
    if QUITTING.load(Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// PID of the process listening on `port` (IPv4), if any.
fn find_listening_pid(port: u16) -> Option<u32> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::NetworkManagement::IpHelper::GetExtendedTcpTable;
        use windows_sys::Win32::Networking::WinSock::AF_INET;
        use windows_sys::Win32::Foundation::NO_ERROR;

        // TCP_TABLE_OWNER_PID_LISTENER = 3
        const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;

        // Call once with size=0 to get required buffer size
        let mut size: u32 = 0;
        unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER as i32, 0); }

        let mut buf: Vec<u8> = vec![0u8; size as usize];
        let ret = unsafe { GetExtendedTcpTable(buf.as_mut_ptr() as *mut _, &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER as i32, 0) };

        if ret != NO_ERROR || buf.len() < 4 {
            return None;
        }

        // Layout of MIB_TCPTABLE_OWNER_PID:
        //   DWORD dwNumEntries
        //   MIB_TCPROW_OWNER_PID table[] -- each row is 6 DWORDs (24 bytes)
        //     [0] dwState, [1] dwLocalAddr, [2] dwLocalPort (network byte order), [3] dwRemoteAddr, [4] dwRemotePort, [5] dwOwningPid
        let num_entries = u32::from_le_bytes(buf[0..4].try_into().unwrap_or([0;4]));

        let row_size = 6 * 4usize; // 6 DWORD fields
        let table_start = 4usize; // after dwNumEntries

        for i in 0..num_entries as usize {
            let base = table_start + i * row_size;
            if base + row_size > buf.len() { break; }

            let local_port = u32::from_le_bytes(buf[base+8..base+12].try_into().unwrap_or([0;4]));
            let owning_pid = u32::from_le_bytes(buf[base+20..base+24].try_into().unwrap_or([0;4]));

            // local_port is in network byte order (big-endian u16 in high 2 bytes of u32)
            let actual_port = ((local_port >> 8) & 0xFF) | ((local_port & 0xFF) << 8);

            if actual_port == port as u32 && owning_pid > 0 {
                return Some(owning_pid);
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    { let _ = port; None }
}

#[tauri::command(async)]
fn kill_process_by_port(port: u16) -> bool {
    find_listening_pid(port).is_some_and(terminate_pid)
}

#[tauri::command(async)]
fn kill_process_by_port_admin(port: u16) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        use windows_sys::Win32::Foundation::NO_ERROR;
        use windows_sys::Win32::NetworkManagement::IpHelper::GetExtendedTcpTable;
        use windows_sys::Win32::Networking::WinSock::AF_INET;

        const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let mut size: u32 = 0;
        unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER as i32, 0); }

        let mut buf: Vec<u8> = vec![0u8; size as usize];
        let ret = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut _,
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_LISTENER as i32,
                0,
            )
        };

        if ret != NO_ERROR {
            return false;
        }

        let num_entries = u32::from_le_bytes(buf[0..4].try_into().unwrap_or([0; 4]));
        let row_size = 6 * 4usize;
        let table_start = 4usize;
        let mut found_pid: Option<u32> = None;

        for i in 0..num_entries as usize {
            let base = table_start + i * row_size;
            if base + row_size > buf.len() {
                break;
            }

            let local_port = u32::from_le_bytes(buf[base + 8..base + 12].try_into().unwrap_or([0; 4]));
            let owning_pid = u32::from_le_bytes(buf[base + 20..base + 24].try_into().unwrap_or([0; 4]));
            let actual_port = ((local_port >> 8) & 0xFF) | ((local_port & 0xFF) << 8);

            if actual_port == port as u32 && owning_pid > 0 {
                found_pid = Some(owning_pid);
                break;
            }
        }

        let Some(pid) = found_pid else {
            return false;
        };

        // Try killing the process without UAC elevation first, in case the user has rights or UAC is off
        let success = Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);

        if success {
            return true;
        }

        if is_app_elevated() {
            return false;
        }

        shell_execute(
            "runas",
            "taskkill.exe",
            Some(&format!("/PID {} /T /F", pid)),
            None,
            0,
        )
        .is_ok()
    }
    #[cfg(not(target_os = "windows"))]
    { false }
}

#[tauri::command]
fn start_detached_process(executable: String, args: Vec<String>, cwd: Option<String>) -> bool {
    let mut cmd = std::process::Command::new(executable);
    cmd.args(args);
    if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
        cmd.current_dir(dir);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().is_ok()
}

/// Spawns a process and streams its output back to JS via events.
/// Bypasses Tauri shell scope restrictions for dynamic paths.
#[tauri::command]
async fn spawn_command_stream(
    app: tauri::AppHandle,
    executable: String,
    args: Vec<String>,
    event_prefix: String
) -> Result<u32, String> {
    use std::process::{Command, Stdio};
    use std::io::{BufRead, BufReader};
    use std::thread;

    let mut cmd = Command::new(&executable);
    cmd.args(&args);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn {}: {}", executable, e))?;
    let pid = child.id();

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let app_out = app.clone();
    let prefix_out = event_prefix.clone();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            if let Ok(l) = line {
                let _ = app_out.emit(&format!("{}-stdout", prefix_out), l);
            }
        }
    });

    let app_err = app.clone();
    let prefix_err = event_prefix.clone();
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            if let Ok(l) = line {
                let _ = app_err.emit(&format!("{}-stderr", prefix_err), l);
            }
        }
    });

    // Handle process exit
    thread::spawn(move || {
        let status = child.wait();
        let code = status.map(|s| s.code().unwrap_or(0)).unwrap_or(-1);
        let _ = app.emit(&format!("{}-exit", event_prefix), code);
    });

    Ok(pid)
}


#[tauri::command(async)]
fn path_exists(path: String) -> bool {
    std::path::Path::new(&path).exists()
}

/// `redis-server.exe` under `<bin>/redis*` (the folder itself or one level down,
/// as Windows zips usually nest a versioned folder). `bin/redis` wins, then the
/// highest folder name (redis8 before redis5).
#[tauri::command(async)]
fn find_redis_server(bin_dir: String) -> Option<String> {
    let mut dirs: Vec<std::path::PathBuf> = fs::read_dir(&bin_dir).ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("redis")))
        .collect();
    dirs.sort_by_key(|p| {
        let name = p.file_name().unwrap().to_string_lossy().to_lowercase();
        (name != "redis", std::cmp::Reverse(name))
    });
    for dir in dirs {
        let direct = dir.join("redis-server.exe");
        if direct.is_file() {
            return Some(direct.to_string_lossy().into_owned());
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for sub in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                let nested = sub.join("redis-server.exe");
                if nested.is_file() {
                    return Some(nested.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

#[tauri::command(async)]
fn create_dir(path: String) -> bool {
    std::fs::create_dir_all(&path).is_ok()
}

/// Deletes a folder tree off the main thread (installs and projects can be large) and reports
/// why it failed, e.g. files still locked by a running php-cgi, mysqld or node.
#[tauri::command(async)]
fn remove_dir(path: String) -> Result<(), String> {
    match std::fs::remove_dir_all(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Cannot delete {path}: {e}")),
        _ => Ok(()),
    }
}

/// Uncomment a specific extension in php.ini (e.g., ";extension=curl" -> "extension=curl")
#[tauri::command(async)]
fn enable_php_extension(ini_path: String, ext: String) -> bool {
    let _config = crate::site_config::config_lock();
    let content = match std::fs::read_to_string(&ini_path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    // Match lines like ";extension=curl" or "; extension=curl"
    let pattern = format!(r"(?m)^(\s*);(\s*extension\s*=\s*{})(\s*$)", regex::escape(&ext));
    let re = match regex::Regex::new(&pattern) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let updated = re.replace_all(&content, "$1$2$3").to_string();
    std::fs::write(&ini_path, updated).is_ok()
}

#[tauri::command(async)]
fn disable_php_extension(ini_path: String, ext: String) -> bool {
    let _config = crate::site_config::config_lock();
    let content = match std::fs::read_to_string(&ini_path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let pattern = format!(r"(?m)^(\s*)(extension\s*=\s*{}\s*)$", regex::escape(&ext));
    let re = match regex::Regex::new(&pattern) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let updated = re.replace_all(&content, "$1;$2").to_string();
    std::fs::write(&ini_path, updated).is_ok()
}

#[tauri::command(async)]
fn get_php_ini_extensions(ini_path: String) -> Result<Vec<String>, String> {
    let content = std::fs::read_to_string(&ini_path).map_err(|e| e.to_string())?;
    let re = regex::Regex::new(r"(?im)^\s*extension\s*=\s*([A-Za-z0-9_]+)\s*$").unwrap();
    let mut exts: Vec<String> = re
        .captures_iter(&content)
        .filter_map(|caps| caps.get(1).map(|m| m.as_str().trim().to_lowercase()))
        .collect();
    exts.sort();
    exts.dedup();
    Ok(exts)
}

/// Enable common PHP extensions in php.ini (uncomments them if commented out)
#[tauri::command(async)]
fn patch_php_ini_extensions(ini_path: String) -> bool {
    let _config = crate::site_config::config_lock();
    let exts = [
        "bcmath",
        "curl",
        "exif",
        "fileinfo",
        "gd",
        "gettext",
        "intl",
        "mbstring",
        "mysqli",
        "openssl",
        "pdo_mysql",
        "soap",
        "sockets",
        "sodium",
        "zip",
    ];
    let content = match std::fs::read_to_string(&ini_path) {
        Ok(c) => c,
        Err(_) => return false,
    };

    let ini_file = std::path::Path::new(&ini_path);
    let Some(php_dir) = ini_file.parent() else {
        return false;
    };
    let ext_dir = php_dir.join("ext");
    let ext_dir_value = ext_dir.to_string_lossy().replace("/", "\\");
    let desired_exts = exts
        .iter()
        .filter(|ext| ext_dir.join(format!("php_{}.dll", ext)).exists())
        .map(|ext| ext.to_string())
        .collect::<std::collections::HashSet<_>>();

    let extension_re = match regex::Regex::new(r#"(?i)^\s*(;?)\s*extension\s*=\s*"?([^"\s;]+)"?\s*(?:;.*)?$"#) {
        Ok(re) => re,
        Err(_) => return false,
    };
    let lines = content.lines().collect::<Vec<_>>();
    let mut parsed_exts: Vec<Option<String>> = Vec::with_capacity(lines.len());
    let mut preferred_ext_line = std::collections::HashMap::new();

    for (idx, line) in lines.iter().enumerate() {
        let parsed = extension_re.captures(line).map(|caps| {
            let raw = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let mut name = std::path::Path::new(raw)
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| raw.to_string())
                .to_lowercase();
            name = name.trim_start_matches("php_").trim_end_matches(".dll").to_string();
            name
        });

        if let Some(name) = parsed.as_ref() {
            if desired_exts.contains(name) {
                preferred_ext_line.insert(name.clone(), idx);
            }
        }
        parsed_exts.push(parsed);
    }

    let mut updated_lines = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if let Some(name) = parsed_exts[idx].as_ref() {
            if desired_exts.contains(name) {
                if preferred_ext_line.get(name) == Some(&idx) {
                    updated_lines.push(format!("extension={}", name));
                } else {
                    updated_lines.push(format!(";extension={}", name));
                }
                continue;
            }
        }

        updated_lines.push((*line).to_string());
    }

    let ext_dir_re = match regex::Regex::new(r#"(?i)^\s*;?\s*extension_dir\s*=.*$"#) {
        Ok(re) => re,
        Err(_) => return false,
    };
    let ext_dir_line = format!("extension_dir=\"{}\"", ext_dir_value);

    let mut windows_extension_dir_idx = None;
    for idx in 0..updated_lines.len() {
        if idx > 0
            && ext_dir_re.is_match(&updated_lines[idx])
            && updated_lines[idx - 1].trim().eq_ignore_ascii_case("; On windows:")
        {
            windows_extension_dir_idx = Some(idx);
            break;
        }
    }

    if windows_extension_dir_idx.is_none() {
        windows_extension_dir_idx = updated_lines.iter().position(|line| ext_dir_re.is_match(line));
    }

    let mut normalized_lines = Vec::new();
    let mut inserted_extension_dir = false;
    for (idx, line) in updated_lines.into_iter().enumerate() {
        if ext_dir_re.is_match(&line) {
            if Some(idx) == windows_extension_dir_idx {
                normalized_lines.push(ext_dir_line.clone());
                inserted_extension_dir = true;
            } else {
                let trimmed = line.trim_start();
                if trimmed.starts_with(';') {
                    normalized_lines.push(line);
                } else {
                    normalized_lines.push(format!(";{}", line));
                }
            }
            continue;
        }
        normalized_lines.push(line);
    }

    if !inserted_extension_dir {
        normalized_lines.push(ext_dir_line);
    }
    let mut updated = normalized_lines.join("\r\n");

    let settings = [
        ("max_execution_time", "600"),
        ("max_input_time", "600"),
        ("max_input_vars", "10000"),
        ("memory_limit", "2G"),
        ("post_max_size", "1G"),
        ("upload_max_filesize", "1G"),
    ];
    for (key, val) in &settings {
        let re_str = format!(r"(?im)^(\s*{}\s*=\s*).*$", regex::escape(key));
        if let Ok(re) = regex::Regex::new(&re_str) {
            if re.is_match(&updated) {
                updated = re.replace_all(&updated, format!("${{1}}{}", val).as_str()).to_string();
            } else {
                updated.push_str("\r\n");
                updated.push_str(&format!("{} = {}", key, val));
            }
        }
    }
    std::fs::write(&ini_path, updated).is_ok()
}

#[tauri::command(async)]
fn set_php_global_path(base_dir: String, php_dir: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let php_dir = std::path::Path::new(&php_dir);
        if !php_dir.join("php.exe").exists() {
            return Err(format!("php.exe not found at {}", php_dir.display()));
        }

        let target = php_dir.to_string_lossy().replace("/", "\\").trim_end_matches('\\').to_string();
        let php_root = std::path::Path::new(&base_dir)
            .join("bin")
            .join("php")
            .to_string_lossy()
            .replace("/", "\\")
            .trim_end_matches('\\')
            .to_string();
        let normalized_target = normalize_path_entry(&target);
        let normalized_php_root = normalize_path_entry(&php_root);
        let existing = read_user_path_value()?;
        let parts = existing
            .split(';')
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .map(|part| part.replace("/", "\\").trim_end_matches('\\').to_string())
            .filter(|part| {
                let normalized = normalize_path_entry(part);
                normalized != normalized_target
                    && !normalized.starts_with(&normalized_php_root)
                    && !is_php_runtime_path_entry(&normalized)
            })
            .collect::<Vec<_>>();

        let mut new_parts = vec![target.clone()];
        new_parts.extend(parts);
        write_user_path_value(&new_parts.join(";"))?;
        sync_machine_php_path(&target)?;
        prepend_to_current_process_path(&target, &php_root);
        broadcast_environment_change();
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = base_dir;
        let _ = php_dir;
        Err("Global PHP PATH management is currently only supported on Windows".into())
    }
}

#[tauri::command(async)]
fn list_subdirs(path: String) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    dirs.push(name.to_string());
                }
            }
        }
    }
    dirs
}

/// `devstack.json` files one or two folder levels below `root` (e.g. a workspace folder next to
/// the repos), skipping node_modules, vendor and .git, as backslash paths.
#[tauri::command(async)]
fn find_project_manifests(root: String) -> Vec<String> {
    let root = root.replace('/', "\\");
    let root = root.trim_end_matches('\\');
    if root.is_empty() {
        return Vec::new();
    }
    let subdirs = |dir: &str| -> Vec<String> {
        let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
        entries
            .flatten()
            // path().is_dir() follows junctions (`mklink /J www\api D:\repos\api`), as before.
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .collect()
    };
    let mut found = Vec::new();
    let mut check = |dir: &str| {
        let file = format!("{dir}\\devstack.json");
        if Path::new(&file).exists() {
            found.push(file);
        }
    };
    for top in subdirs(root) {
        let top_dir = format!("{root}\\{top}");
        check(&top_dir);
        for sub in subdirs(&top_dir) {
            if !["node_modules", "vendor", ".git"].contains(&sub.as_str()) {
                check(&format!("{top_dir}\\{sub}"));
            }
        }
    }
    found
}

#[derive(Debug, Serialize)]
struct NodeVersionState {
    version: String,
    installed: bool,
    active: bool,
    path: String,
}

fn normalize_node_version_tag(tag: &str) -> Result<String, String> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return Err("Node version tag is required".into());
    }

    let normalized = trimmed.trim_start_matches('v');
    let is_valid = normalized
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        && normalized.split('.').all(|part| !part.is_empty());

    if !is_valid {
        return Err(format!("Invalid Node version tag: {}", tag));
    }

    Ok(normalized.to_string())
}

fn node_root_dir(base_dir: &str) -> std::path::PathBuf {
    Path::new(base_dir).join("bin").join("node")
}

fn node_version_dir(base_dir: &str, version: &str) -> std::path::PathBuf {
    node_root_dir(base_dir).join(format!("node-v{}", version))
}

fn node_current_dir(base_dir: &str) -> std::path::PathBuf {
    node_root_dir(base_dir).join("current")
}

#[cfg(target_os = "windows")]
fn node_search_paths_from_path(path_value: &str) -> Vec<String> {
    path_value
        .split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .map(|part| part.trim_end_matches('\\').replace("/", "\\"))
        .filter_map(|dir| {
            let candidate = Path::new(&dir).join("node.exe");
            if candidate.exists() {
                Some(candidate.to_string_lossy().replace("/", "\\"))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn read_user_path_value() -> Result<String, String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu
        .open_subkey("Environment")
        .map_err(|e| format!("Failed to open HKCU\\Environment: {}", e))?;

    match env.get_value::<String, _>("Path") {
        Ok(path) => Ok(path),
        Err(_) => Ok(String::new()),
    }
}

#[cfg(target_os = "windows")]
fn write_user_path_value(path_value: &str) -> Result<(), String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (env, _) = hkcu
        .create_subkey("Environment")
        .map_err(|e| format!("Failed to open HKCU\\Environment for writing: {}", e))?;
    set_expandable_path(&env, path_value)
        .map_err(|e| format!("Failed to write User PATH: {}", e))
}

/// Writes PATH as REG_EXPAND_SZ like Windows does: `set_value` with a string would store
/// REG_SZ and every `%VAR%` entry (e.g. `%SystemRoot%`, `%LOCALAPPDATA%\...`) would stop expanding.
#[cfg(target_os = "windows")]
fn set_expandable_path(env: &winreg::RegKey, value: &str) -> std::io::Result<()> {
    let bytes = value.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    env.set_raw_value("Path", &winreg::RegValue { bytes, vtype: winreg::enums::RegType::REG_EXPAND_SZ })
}

#[cfg(target_os = "windows")]
fn read_machine_path_value() -> Result<String, String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let env = hklm
        .open_subkey("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment")
        .map_err(|e| format!("Failed to open HKLM Environment: {}", e))?;

    match env.get_value::<String, _>("Path") {
        Ok(path) => Ok(path),
        Err(_) => Ok(String::new()),
    }
}

#[cfg(target_os = "windows")]
fn sync_machine_php_path(target: &str) -> Result<(), String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    let machine_path = read_machine_path_value()?;
    let has_php_runtime = machine_path
        .split(';')
        .map(normalize_path_entry)
        .any(|part| is_php_runtime_path_entry(&part));

    if !has_php_runtime {
        return Ok(());
    }

    let normalized_target = normalize_path_entry(target);
    let parts = machine_path
        .split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .map(|part| part.replace("/", "\\").trim_end_matches('\\').to_string())
        .filter(|part| {
            let normalized = normalize_path_entry(part);
            normalized != normalized_target && !is_php_runtime_path_entry(&normalized)
        })
        .collect::<Vec<_>>();

    let mut new_parts = vec![target.to_string()];
    new_parts.extend(parts);
    let new_path = new_parts.join(";");

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let (env, _) = hklm
        .create_subkey("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment")
        .map_err(|e| {
            format!(
                "System PATH contains an older DevStack PHP, but DevStack is not running as Administrator so it cannot update Machine PATH: {}",
                e
            )
        })?;
    set_expandable_path(&env, &new_path)
        .map_err(|e| format!("Failed to write Machine PATH: {}", e))
}

#[cfg(target_os = "windows")]
fn normalize_path_entry(path: &str) -> String {
    path.trim()
        .trim_matches('"')
        .replace("/", "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

#[cfg(target_os = "windows")]
fn prepend_to_current_process_path(target: &str, remove_prefix: &str) {
    let normalized_target = normalize_path_entry(target);
    let normalized_prefix = normalize_path_entry(remove_prefix);
    let current = std::env::var("PATH").unwrap_or_default();
    let mut parts = vec![target.to_string()];

    parts.extend(
        current
            .split(';')
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .filter(|part| {
                let normalized = normalize_path_entry(part);
                normalized != normalized_target
                    && !normalized.starts_with(&normalized_prefix)
                    && !is_php_runtime_path_entry(&normalized)
            })
            .map(|part| part.to_string()),
    );

    std::env::set_var("PATH", parts.join(";"));
}

#[cfg(target_os = "windows")]
fn is_php_runtime_path_entry(normalized_path: &str) -> bool {
    normalized_path.contains("\\bin\\php\\php-")
}

/// Tells other programs (Explorer, new terminals) that environment variables changed.
/// Runs on its own thread: the broadcast waits up to the timeout per unresponsive window,
/// and nobody needs its result.
#[cfg(target_os = "windows")]
fn broadcast_environment_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    std::thread::spawn(|| {
        let message = "Environment\0".encode_utf16().collect::<Vec<u16>>();
        let mut result = 0usize;
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                message.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5000,
                &mut result,
            );
        }
    });
}

#[cfg(target_os = "windows")]
fn create_junction(link: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let link_str = link.to_string_lossy().replace("/", "\\");
    let target_str = target.to_string_lossy().replace("/", "\\");
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J", &link_str, &target_str])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to create Node junction: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            "Failed to create Node junction".into()
        } else {
            stderr
        })
    }
}

/// Removes the `current` junction itself, never its target. `symlink_metadata` also sees a
/// dangling junction (its version folder was deleted), which `exists()` reports as missing.
#[cfg(target_os = "windows")]
fn remove_junction(link: &Path) -> Result<(), String> {
    if fs::symlink_metadata(link).is_err() {
        return Ok(());
    }
    fs::remove_dir(link).map_err(|e| format!("Failed to remove Node junction {}: {e}", link.display()))
}

fn detect_active_node_version_internal(base_dir: &str) -> Result<Option<String>, String> {
    let current_dir = node_current_dir(base_dir);
    if !current_dir.exists() {
        return Ok(None);
    }

    #[cfg(target_os = "windows")]
    {
        let target = fs::canonicalize(&current_dir)
            .map_err(|e| format!("Failed to resolve active Node version: {}", e))?
            .to_string_lossy()
            .replace("/", "\\");

        let folder_name = Path::new(&target)
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();

        if let Some(version) = folder_name.strip_prefix("node-v") {
            if !version.is_empty() {
                return Ok(Some(version.to_string()));
            }
        }

        Ok(None)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(None)
    }
}

#[tauri::command(async)]
fn list_node_versions(base_dir: String) -> Result<Vec<NodeVersionState>, String> {
    let root = node_root_dir(&base_dir);
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;

    let active = detect_active_node_version_internal(&base_dir)?;
    let mut versions = Vec::new();

    for entry in fs::read_dir(&root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let Some(name) = path.file_name().map(|value| value.to_string_lossy().to_string()) else {
            continue;
        };

        if name.eq_ignore_ascii_case("current") || !name.starts_with("node-v") {
            continue;
        }

        let version = name.trim_start_matches("node-v").to_string();
        if !path.join("node.exe").exists() {
            continue;
        }

        versions.push(NodeVersionState {
            version: version.clone(),
            installed: true,
            active: active.as_deref() == Some(version.as_str()),
            path: path.to_string_lossy().replace("\\", "/"),
        });
    }

    versions.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(versions)
}

#[tauri::command(async)]
fn activate_node_version(base_dir: String, version: String) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        let normalized = normalize_node_version_tag(&version)?;
        let root = node_root_dir(&base_dir);
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;

        let target_dir = node_version_dir(&base_dir, &normalized);
        if !target_dir.join("node.exe").exists() {
            return Err(format!("Node {} is not installed", normalized));
        }

        let current_dir = node_current_dir(&base_dir);
        remove_junction(&current_dir)?;
        create_junction(&current_dir, &target_dir)?;

        Ok(current_dir.to_string_lossy().replace("\\", "/"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = base_dir;
        let _ = version;
        Err("Node version switching is currently only supported on Windows".into())
    }
}

#[tauri::command(async)]
fn deactivate_node_version(base_dir: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let current_dir = node_current_dir(&base_dir);
        remove_junction(&current_dir)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = base_dir;
        Err("Node version switching is currently only supported on Windows".into())
    }
}

#[derive(Debug, Serialize)]
struct NodePathStatus {
    current_node_path: Option<String>,
    all_node_paths: Vec<String>,
    devstack_first: bool,
    user_path_contains_devstack: bool,
}

#[tauri::command(async)]
fn get_node_path_status(base_dir: String) -> Result<NodePathStatus, String> {
    #[cfg(target_os = "windows")]
    {
        let devstack_current = node_current_dir(&base_dir)
            .to_string_lossy()
            .replace("/", "\\")
            .trim_end_matches('\\')
            .to_string();
        let process_path = std::env::var("PATH").unwrap_or_default();
        let paths = node_search_paths_from_path(&process_path);

        let current_node_path = paths.first().cloned();
        let devstack_prefix = format!("{}\\node.exe", devstack_current);
        let devstack_first = current_node_path
            .as_ref()
            .map(|path| path.eq_ignore_ascii_case(&devstack_prefix))
            .unwrap_or(false);

        let user_path = read_user_path_value()?;
        let user_path_contains_devstack = user_path
            .split(';')
            .map(|part| part.trim().replace("/", "\\").trim_end_matches('\\').to_string())
            .any(|part| part.eq_ignore_ascii_case(&devstack_current));

        Ok(NodePathStatus {
            current_node_path,
            all_node_paths: paths,
            devstack_first,
            user_path_contains_devstack,
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = base_dir;
        Err("Global Node PATH management is currently only supported on Windows".into())
    }
}

#[tauri::command(async)]
fn set_node_global_path(base_dir: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let devstack_current = node_current_dir(&base_dir);
        if !devstack_current.join("node.exe").exists() {
            return Err("No active DevStack Node version found. Activate a Node version first.".into());
        }

        let target = devstack_current
            .to_string_lossy()
            .replace("/", "\\")
            .trim_end_matches('\\')
            .to_string();
        let normalized_target = target.to_lowercase();
        let existing = read_user_path_value()?;
        let parts = existing
            .split(';')
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .map(|part| part.replace("/", "\\").trim_end_matches('\\').to_string())
            .filter(|part| part.to_lowercase() != normalized_target)
            .collect::<Vec<_>>();

        let mut new_parts = vec![target];
        new_parts.extend(parts);
        let new_path = new_parts.join(";");
        write_user_path_value(&new_path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = base_dir;
        Err("Global Node PATH management is currently only supported on Windows".into())
    }
}

#[tauri::command]
fn detect_install_base_dir() -> Result<Option<String>, String> {
    detect_install_base_dir_internal()
}

#[tauri::command]
fn ensure_devstack_layout(base_dir: String) -> Result<Vec<String>, String> {
    let base = Path::new(&base_dir);
    let targets = [
        base.join("bin"),
        base.join("www"),
        base.join("logs"),
        base.join("tmp"),
    ];

    let mut created = Vec::new();
    for dir in targets {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        created.push(dir.to_string_lossy().replace("\\", "/"));
    }

    Ok(created)
}

#[tauri::command]
fn ensure_install_marker(base_dir: String) -> Result<bool, String> {
    let base = Path::new(&base_dir);
    fs::create_dir_all(base).map_err(|e| e.to_string())?;

    let marker = base.join(".devstack-install");
    let was_fresh = !marker.exists();

    fs::write(&marker, b"installed").map_err(|e| e.to_string())?;
    Ok(was_fresh)
}

#[tauri::command]
fn ensure_apache_log_files(apache_root: String) -> Result<Vec<String>, String> {
    let base = Path::new(&apache_root);
    let logs_dir = base.join("logs");
    fs::create_dir_all(&logs_dir).map_err(|e| e.to_string())?;

    let files = [
        logs_dir.join("error_log"),
        logs_dir.join("access_log"),
    ];

    let mut created = Vec::new();
    for file in files {
        if !file.exists() {
            fs::write(&file, b"").map_err(|e| e.to_string())?;
        }
        created.push(file.to_string_lossy().replace("\\", "/"));
    }

    Ok(created)
}

#[tauri::command]
fn open_main_devtools(app: tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;

    window.open_devtools();
    Ok(())
}

#[tauri::command(async)]
fn update_ini_value(file_path: String, key: String, value: String) -> bool {
    let _config = crate::site_config::config_lock();
    let Ok(content) = fs::read_to_string(&file_path) else { return false };
    match set_ini_value(&content, &key, &value) {
        Some(updated) => updated == content || fs::write(file_path, updated).is_ok(),
        None => false,
    }
}

/// Sets every `key = ...` line (case-insensitive, any line, not only the first one of the
/// file) to `value`. None when the key is not present, so callers do not report success.
fn set_ini_value(content: &str, key: &str, value: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r"(?im)^([ \t]*{}[ \t]*=[ \t]*)[^\r\n]*", regex::escape(key))).ok()?;
    re.is_match(content)
        .then(|| re.replace_all(content, |caps: &regex::Captures| format!("{}{}", &caps[1], value)).into_owned())
}

#[tauri::command(async)]
fn configure_apache_php(
    apache_conf_path: String,
    php_dir: String,
    php_version: String,
    mod_name: String,
    mod_file: String
) -> bool {
    let _config = crate::site_config::config_lock();
    use std::fs;
    let content = match fs::read_to_string(&apache_conf_path) {
        Ok(c) => c,
        Err(_) => return false,
    };

    // Replace based on start/end markers
    let start_marker = "# --- DEVSTACK PHP CONFIG ---";
    let end_marker = "# --- END DEVSTACK PHP CONFIG ---";
    
    let new_block = format!(
"{}\nLoadModule {} \"{}/{}\"\nPHPIniDir \"{}\"\nAddType application/x-httpd-php .php\nAddType application/x-httpd-php-source .phps\n{}",
        start_marker, mod_name, php_dir.replace("\\", "/"), mod_file, php_dir.replace("\\", "/"), end_marker
    );

    let updated_content = if content.contains(start_marker) && content.contains(end_marker) {
        // Regex to replace between markers
        let re_str = format!(r"(?s){}.*?{}", regex::escape(start_marker), regex::escape(end_marker));
        let re = regex::Regex::new(&re_str).unwrap();
        re.replace(&content, regex::NoExpand(&new_block)).to_string()
    } else {
        // Append to the end
        format!("{}\n\n{}", content, new_block)
    };

    fs::write(apache_conf_path, updated_content).is_ok()
}

#[tauri::command(async)]
fn write_text_file(path: String, content: String) -> Result<(), String> {
    use std::fs;
    fs::write(path, content).map_err(|e| e.to_string())
}

/// Points httpd.conf at the current DevStack paths. Only targeted directives are
/// rewritten; every other line (including hand edits) is preserved.
fn patch_httpd_conf(raw: &str, sr: &str, dr: &str, port: u16) -> String {
    let mut content = raw.to_string();

    // Helper: normalizes path backslashes, used per-match only
    let norm = |s: &str| s.replace("\\", "/");

    // Replace: Define SRVROOT "..." — match both forward/back slash paths
    let re_srv = regex::Regex::new(r#"(?im)^(Define\s+SRVROOT\s+")[^"\\]*(?:\\[^"]*)*""#).unwrap();
    content = re_srv.replace_all(&content, format!("Define SRVROOT \"{}\"", sr)).to_string();

    // Replace: ServerRoot "..."
    let re_server = regex::Regex::new(r#"(?im)^(ServerRoot\s+")[^"\\]*(?:\\[^"]*)*""#).unwrap();
    content = re_server.replace_all(&content, format!("ServerRoot \"{}\"", sr)).to_string();

    // Replace: DocumentRoot "..."
    let re_doc = regex::Regex::new(r#"(?im)^(DocumentRoot\s+")[^"\\]*(?:\\[^"]*)*""#).unwrap();
    content = re_doc.replace_all(&content, format!("DocumentRoot \"{}\"", dr)).to_string();

    // Enable gzip/deflate so static assets and HTML are compressed in transit.
    content = content.replace(
        "# LoadModule deflate_module modules/mod_deflate.so",
        "LoadModule deflate_module modules/mod_deflate.so",
    );
    content = content.replace(
        "#LoadModule deflate_module modules/mod_deflate.so",
        "LoadModule deflate_module modules/mod_deflate.so",
    );
    content = content.replace(
        "# LoadModule include_module modules/mod_include.so",
        "LoadModule include_module modules/mod_include.so",
    );
    content = content.replace(
        "#LoadModule include_module modules/mod_include.so",
        "LoadModule include_module modules/mod_include.so",
    );

    // Enable rewrite/proxy/headers modules and the vhosts include that DevStack sites rely on.
    content = site_config::ensure_vhost_prereqs(&content);

    // The HTTP port from Settings: the first non-443 `Listen` (443 belongs to the SITES block).
    // No `$` anchor: `$` does not match before "\r\n", and eating the "\r" would mix line endings.
    // Only the port changes: a bound address (`Listen 127.0.0.1:80`) is kept.
    let re_listen = regex::Regex::new(r#"(?im)^Listen[ \t]+(?:[\d.]+:)?(\d+)\b"#).unwrap();
    let port_range = re_listen
        .captures_iter(&content)
        .find(|c| &c[1] != "443")
        .map(|c| c.get(1).unwrap().range());
    if let Some(range) = port_range {
        content.replace_range(range, &port.to_string());
    }

    // Ensure a global ServerName exists so Apache does not warn on startup.
    let server_name = format!("ServerName localhost:{port}");
    // Every active ServerName (older builds left duplicates; Apache uses the last one),
    // else the first commented one. Other commented lines stay commented.
    let re_active_name = regex::Regex::new(r#"(?im)^ServerName[ \t]+[^\r\n]+"#).unwrap();
    let re_server_name = regex::Regex::new(r#"(?im)^#?ServerName[ \t]+[^\r\n]+"#).unwrap();
    if re_active_name.is_match(&content) {
        content = re_active_name
            .replace_all(&content, server_name.as_str())
            .to_string();
    } else if re_server_name.is_match(&content) {
        content = re_server_name
            .replace(&content, server_name.as_str())
            .to_string();
    } else if let Some(listen_match) = regex::Regex::new(r#"(?im)^Listen[ \t]+\S+"#).unwrap().find(&content) {
        content.insert_str(listen_match.end(), &format!("\r\n{server_name}"));
    } else {
        content.push_str(&format!("\r\n{server_name}\r\n"));
    }

    // Replace: <Directory "DRIVE:..."> — handles both / and \ in paths
    // Pattern: letter colon then any combo of non-quote chars (including backslashes)
    let re_dir = regex::Regex::new(r#"(?im)^<Directory\s+"([A-Za-z]:[^"]*)"\s*>"#).unwrap();
    let dr_lower = dr.to_lowercase();
    let sr_lower = sr.to_lowercase();
    content = re_dir.replace_all(&content, |caps: &regex::Captures| {
        let raw_path = &caps[1];
        let normalized_path = norm(raw_path);
        let path_lower = normalized_path.to_lowercase();

        if path_lower == dr_lower {
            format!("<Directory \"{}\">", dr)
        } else if path_lower == sr_lower {
            format!("<Directory \"{}\">", sr)
        } else {
            // Keep other absolute paths unchanged (do not corrupt unrelated Directory blocks)
            caps[0].to_string()
        }
    }).to_string();

    let gzip_start = "# --- DEVSTACK GZIP CONFIG ---";
    let gzip_end = "# --- END DEVSTACK GZIP CONFIG ---";
    let gzip_block = format!(
        "{start}\r\n<IfModule deflate_module>\r\n    AddOutputFilterByType DEFLATE text/plain text/html text/xml text/css text/javascript application/javascript application/x-javascript application/json application/xml application/rss+xml image/svg+xml\r\n    DeflateCompressionLevel 6\r\n    BrowserMatch ^Mozilla/4 gzip-only-text/html\r\n    BrowserMatch ^Mozilla/4\\.0[678] no-gzip\r\n    BrowserMatch \\bMSIE !no-gzip !gzip-only-text/html\r\n    Header append Vary Accept-Encoding\r\n</IfModule>\r\n{end}",
        start = gzip_start,
        end = gzip_end
    );
    if content.contains(gzip_start) && content.contains(gzip_end) {
        let re_gzip = regex::Regex::new(&format!(
            r"(?s){}.*?{}",
            regex::escape(gzip_start),
            regex::escape(gzip_end)
        )).unwrap();
        content = re_gzip.replace(&content, regex::NoExpand(&gzip_block)).to_string();
    } else {
        content.push_str("\r\n\r\n");
        content.push_str(&gzip_block);
        content.push_str("\r\n");
    }

    content
}

#[tauri::command(async)]
fn patch_apache_paths(new_server_root: String, new_doc_root: String, port: Option<u16>) -> Result<String, String> {
    let _config = crate::site_config::config_lock();
    use std::fs;
    use std::path::Path;

    let sr = new_server_root.replace("\\", "/");
    let dr = new_doc_root.replace("\\", "/");

    // Only patch the httpd.conf at the exact path derived from settings.
    // NEVER scan other drives — that causes cross-drive path corruption
    // (e.g. writing F:\ paths into a conf file physically at C:\).
    let conf_path = Path::new(&new_server_root).join("conf").join("httpd.conf");
    if !conf_path.exists() {
        return Err(format!(
            "httpd.conf not found at '{}'. Check that DevStack directory is correct in Settings and Apache is installed there.",
            conf_path.display()
        ));
    }

    // Read file as-is — do NOT do a global backslash replace, that corrupts LogFormat strings.
    let raw = fs::read_to_string(&conf_path).map_err(|e| e.to_string())?;
    let content = patch_httpd_conf(&raw, &sr, &dr, port.unwrap_or(80));
    if content != raw {
        fs::write(&conf_path, &content).map_err(|e| e.to_string())?;
    }
    Ok(conf_path.to_string_lossy().to_string())
}

/// Sets server options inside `[mysqld]`. `forced` values always win (paths, port,
/// charset); `defaults` (tuning) are only added when missing, so a user's value is kept.
/// Server-only options found in client sections (older builds appended them after
/// `[client]`) are moved with their value, since `mysql`/`mysqldump` reject them
/// there and the server never reads them.
fn upsert_mysqld_values(content: &str, forced: &[(&str, String)], defaults: &[(&str, String)]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut section = String::new();
    let mut mysqld_end: Option<usize> = None;
    let mut seen: Vec<&str> = Vec::new();
    let mut moved: Vec<(&str, String)> = Vec::new();
    let all: Vec<(&str, &String, bool)> = forced.iter().map(|(k, v)| (*k, v, true))
        .chain(defaults.iter().map(|(k, v)| (*k, v, false)))
        .collect();
    // MySQL treats '-' and '_' in option names as the same.
    let canonical = |k: &str| k.trim().to_ascii_lowercase().replace('-', "_");
    // Notepad may save a UTF-8 BOM, which would hide the first section header.
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);

    for raw in content.split_inclusive('\n') {
        let line = raw.trim();
        let eol = if raw.ends_with("\r\n") { "\r\n" } else if raw.ends_with('\n') { "\n" } else { "\r\n" };
        let header = line.split(['#', ';']).next().unwrap_or("").trim();
        if header.starts_with('[') && header.ends_with(']') {
            section = header[1..header.len() - 1].trim().to_ascii_lowercase();
            lines.push(raw.to_string());
            if section == "mysqld" {
                mysqld_end = Some(lines.len());
            }
            continue;
        }
        let key = (!line.is_empty() && !line.starts_with('#') && !line.starts_with(';'))
            .then(|| canonical(line.split('=').next().unwrap_or("")));
        if let Some((name, value, is_forced)) = key.and_then(|k| all.iter().find(|(name, _, _)| canonical(name) == k).copied()) {
            if section == "mysqld" {
                lines.push(if is_forced { format!("{name}={value}{eol}") } else { raw.to_string() });
                seen.push(name);
                mysqld_end = Some(lines.len());
                continue;
            }
            if name == "port" {
                lines.push(format!("port={value}{eol}"));
                continue;
            }
            if !(section.starts_with("mysqld") || section == "server") {
                // Misplaced server option: drop it here, re-add it under [mysqld] (keeping the user's value).
                let existing = line.splitn(2, '=').nth(1).unwrap_or("").trim().to_string();
                if !is_forced && !existing.is_empty() {
                    moved.push((name, existing));
                }
                continue;
            }
        }
        lines.push(raw.to_string());
        if section == "mysqld" && !line.is_empty() {
            mysqld_end = Some(lines.len());
        }
    }

    let missing: String = all
        .iter()
        .filter(|(name, _, _)| !seen.contains(name))
        .map(|(name, value, is_forced)| {
            let value = if *is_forced { (*value).clone() } else {
                // MySQL uses the last occurrence of a repeated option.
                moved.iter().rfind(|(m, _)| m == name).map(|(_, v)| v.clone()).unwrap_or_else(|| (*value).clone())
            };
            format!("{name}={value}\r\n")
        })
        .collect();
    if let Some(last) = lines.last_mut() {
        if !last.ends_with('\n') {
            last.push_str("\r\n");
        }
    }
    match mysqld_end {
        Some(i) => lines.insert(i, missing),
        None => lines.insert(0, format!("[mysqld]\r\n{missing}\r\n")),
    }
    lines.concat()
}

#[tauri::command(async)]
fn patch_mysql_paths(ini_path: String, new_mysql_root: String, port: Option<u16>) -> Result<String, String> {
    let _config = crate::site_config::config_lock();
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let ini_file = Path::new(&ini_path);
    let mysql_root_path = Path::new(&new_mysql_root);
    if !mysql_root_path.exists() {
        return Err(format!(
            "MySQL directory not found at '{}'. Check that DevStack directory is correct in Settings and MySQL is installed there.",
            mysql_root_path.display()
        ));
    }

    let mysql_root = new_mysql_root.replace("\\", "/").trim_end_matches('/').to_string();
    let data_dir = format!("{}/data", mysql_root);
    let mysql_port = port.unwrap_or(3306);

    let mut content = if ini_file.exists() {
        fs::read_to_string(ini_file).map_err(|e| e.to_string())?
    } else {
        let copied = copy_first_existing_template(
            mysql_root_path,
            "my.ini",
            &["my.ini-development", "my-default.ini", "my.ini-example"]
        )?;

        if copied {
            fs::read_to_string(ini_file).map_err(|e| e.to_string())?
        } else {
            let generated = build_default_mysql_ini(&mysql_root, mysql_port);
            fs::write(ini_file, &generated).map_err(|e| e.to_string())?;
            generated
        }
    };

    let upsert_ini_value = |content: String, key: &str, value: &str| -> String {
        let re = regex::Regex::new(&format!(r#"(?im)^(\s*{}\s*=\s*).*$"#, regex::escape(key))).unwrap();
        if re.is_match(&content) {
            re.replace_all(&content, format!("${{1}}{}", value)).to_string()
        } else {
            let mut out = content;
            if !out.ends_with('\n') {
                out.push_str("\r\n");
            }
            out.push_str(&format!("{}={}\r\n", key, value));
            out
        }
    };

    let forced_values = [
        ("port", mysql_port.to_string()),
        ("basedir", mysql_root.clone()),
        ("datadir", data_dir.clone()),
        ("character-set-server", "utf8mb4".to_string()),
        ("collation-server", "utf8mb4_unicode_ci".to_string()),
        ("explicit_defaults_for_timestamp", "ON".to_string()),
        ("bind-address", "127.0.0.1".to_string()),
    ];
    // Tuning defaults: added when missing, never overwritten, so users can lower them.
    let tuning_defaults = [
        ("max_allowed_packet", "1G".to_string()),
        ("innodb_buffer_pool_size", "512M".to_string()),
        ("innodb_log_file_size", "256M".to_string()),
        ("innodb_flush_log_at_trx_commit", "2".to_string()),
        ("innodb_flush_method", "normal".to_string()),
        ("tmp_table_size", "256M".to_string()),
        ("max_heap_table_size", "256M".to_string()),
        ("table_open_cache", "4096".to_string()),
        ("thread_cache_size", "32".to_string()),
    ];
    content = upsert_mysqld_values(&content, &forced_values, &tuning_defaults);
    // Keep hostname resolution enabled so legacy apps using `localhost`
    // continue to match `root@localhost` on Windows instead of being
    // rejected as `127.0.0.1`.
    let re_skip_name_resolve = regex::Regex::new(r#"(?im)^\s*#?\s*skip-name-resolve(?:\s*=.*)?\r?\n?"#).unwrap();
    content = re_skip_name_resolve.replace_all(&content, "").to_string();

    let re_client = regex::Regex::new(r#"(?im)^\[client\]\s*$"#).unwrap();
    if !re_client.is_match(&content) {
        if !content.ends_with('\n') {
            content.push_str("\r\n");
        }
        content.push_str(&format!("\r\n[client]\r\nport={}\r\ndefault-character-set=utf8mb4\r\n", mysql_port));
    } else {
        content = upsert_ini_value(content, "default-character-set", "utf8mb4");
    }

    fs::write(ini_file, &content).map_err(|e| e.to_string())?;

    let data_dir_path = mysql_root_path.join("data");
    let mysql_system_dir = data_dir_path.join("mysql");
    if !mysql_system_dir.exists() {
        let mysqld_exe = mysql_root_path.join("bin").join("mysqld.exe");
        if !mysqld_exe.exists() {
            return Err(format!("mysqld.exe not found at '{}'", mysqld_exe.display()));
        }

        // Initialize into a scratch folder and move it into place only on success: an
        // interrupted --initialize used to leave a `data` folder mysqld could never start from.
        let init_dir = mysql_root_path.join("data.init_tmp");
        let _ = fs::remove_dir_all(&init_dir);
        let output = Command::new(&mysqld_exe)
            .arg(format!("--defaults-file={}", ini_file.display()))
            .arg(format!("--datadir={}", init_dir.display()))
            .arg("--initialize-insecure")
            .arg("--console")
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match output {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let _ = fs::remove_dir_all(&init_dir);
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let details = if !stderr.is_empty() { stderr } else { stdout };
                return Err(format!("Failed to initialize MySQL data directory: {}", details));
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&init_dir);
                return Err(format!("Failed to initialize MySQL data directory: {}", e));
            }
        }

        // A `data` folder without the `mysql` schema is unusable; keep it aside, never delete it.
        if data_dir_path.exists() {
            let empty = fs::read_dir(&data_dir_path).map(|mut d| d.next().is_none()).unwrap_or(false);
            let moved = if empty {
                fs::remove_dir(&data_dir_path)
            } else {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                fs::rename(&data_dir_path, mysql_root_path.join(format!("data.incomplete-{stamp}")))
            };
            moved.map_err(|e| format!("Cannot replace the incomplete MySQL data folder: {e}"))?;
        }
        retry_io(|| fs::rename(&init_dir, &data_dir_path))
            .map_err(|e| format!("Cannot move the initialized MySQL data folder into place: {e}"))?;
    }

    Ok(ini_file.to_string_lossy().to_string())
}


#[tauri::command(async)]
fn scan_processes(state: tauri::State<'_, AppState>, dev_dir: String) -> Vec<serde_json::Value> {
    let mut sys = state.sys.lock().unwrap();
    
    // Throttle: only refresh if at least 500ms since last refresh
    // (prevents infinite-loop scenario while allowing _pollUntilStable to get fresh data)
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let last = state.last_process_refresh.load(Ordering::Relaxed);
    if now - last > 500 {
        refresh_processes_light(&mut sys);
        state.last_process_refresh.store(now, Ordering::Relaxed);
    }
    
    use std::collections::HashMap;
    let mut groups: HashMap<String, serde_json::Value> = HashMap::new();
    // Only binaries inside this DevStack folder (with a trailing separator, so `F:\devstack2`
    // or an old install folder elsewhere never count as ours).
    let Some(dev_prefix) = dir_prefix(&dev_dir) else { return Vec::new() };

    for (pid, process) in sys.processes() {
        let name = process.name().to_str().unwrap_or("").to_lowercase();
        let exe_path = process.exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let exe_low = exe_path.to_lowercase();
        
        if !exe_low.starts_with(&dev_prefix) { continue; }

        // Exact server binaries: redis-cli.exe or mysql.exe in a DevStack terminal is not the server.
        let svc_type = match name.as_str() {
            "mysqld.exe" => Some("db"),
            "httpd.exe" => Some("web"),
            "redis-server.exe" => Some("cache"),
            "mailpit.exe" => Some("mail"),
            "minio.exe" => Some("storage"),
            "php-cgi.exe" | "php.exe" => Some("php"),
            _ => None,
        };
        
        if let Some(t) = svc_type {
            let memory = process.memory() as f64 / 1024.0 / 1024.0;
            let key = t.to_string(); // Group strictly by type now
            
            // Try to detect version for DB
            let mut version = "—".to_string();
            if t == "db" {
                // Heuristic: path is bin/mysql/mysql-8.0.45/bin/mysqld.exe
                if let Some(parent) = std::path::Path::new(&exe_path).parent() {
                    // bin folder
                    if let Some(root) = parent.parent() {
                        // version folder
                        if let Some(fname) = root.file_name() {
                            let name_str = fname.to_string_lossy();
                            if name_str.starts_with("mysql-") {
                                version = name_str.replace("mysql-", "");
                            } else {
                                version = name_str.to_string();
                            }
                        }
                    }
                }
            }

            let entry = groups.entry(key).or_insert(serde_json::json!({
                "type": t,
                "is_devstack": true,
                "pid": pid.as_u32(),
                "memory": 0.0,
                "version": version,
                "path": exe_path
            }));
            
            let m = entry["memory"].as_f64().unwrap() + memory;
            entry["memory"] = serde_json::json!((m * 10.0).round() / 10.0);
            
            if pid.as_u32() < entry["pid"].as_u64().unwrap() as u32 {
                entry["pid"] = serde_json::json!(pid.as_u32());
            }
        }
    }

    groups.into_values().collect()
}

#[tauri::command(async)]
fn get_system_stats(state: tauri::State<'_, AppState>) -> serde_json::Value {
    let mut sys = state.sys.lock().unwrap();
    
    // Throttle: only refresh if at least 3 seconds since last stats refresh
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let last = state.last_stats_refresh.load(Ordering::Relaxed);
    if now - last > 3000 {
        sys.refresh_cpu_all();
        sys.refresh_memory();
        state.last_stats_refresh.store(now, Ordering::Relaxed);
    }
    
    serde_json::json!({
        "cpu": sys.global_cpu_usage().round() as u32,
        "used_ram": (sys.used_memory() as f64 / 1024.0 / 1024.0 / 1024.0 * 10.0).round() / 10.0,
        "total_ram": (sys.total_memory() as f64 / 1024.0 / 1024.0 / 1024.0).round() as u32,
        "total_ram_exact": (sys.total_memory() as f64 / 1024.0 / 1024.0 / 1024.0 * 10.0).round() / 10.0
    })
}

/// HTTP client for large downloads: no overall deadline (a 250 MB MySQL zip on a slow line
/// is fine), but a stalled connection fails instead of leaving the install spinner running.
pub(crate) fn download_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("DevStack/1.0")
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())
}

/// Extraction folder next to `dest`, named after the full folder name: `php-8.3.30` ->
/// `php-8.3.30.tmp_extract` (`with_extension` would give every 8.3.x the same `php-8.3.tmp_extract`).
fn temp_extract_dir_for(dest: &Path) -> std::path::PathBuf {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dest.with_file_name(format!("{name}.tmp_extract"))
}

/// Retries an IO step a few times: antivirus scans briefly lock freshly extracted files.
fn retry_io<T>(mut step: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut attempt = 0;
    loop {
        match step() {
            Err(_) if attempt < 4 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            result => return result,
        }
    }
}

/// Moves `src` to `dest`. An existing `dest` is renamed aside first (a folder whose files are
/// in use cannot be renamed, so a running install is never half-deleted), restored if the
/// move fails, and deleted only once the new copy is in place. Entries named in `keep`
/// (user data such as MySQL's `data` or a tuned `php.ini`) are carried over from the old copy.
fn replace_dir(src: &Path, dest: &Path, keep: &[&str]) -> Result<(), String> {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let old = dest.with_file_name(format!("{name}.old"));
    if old.exists() {
        fs::remove_dir_all(&old).map_err(|e| format!("Cannot remove {}: {e}", old.display()))?;
    }
    let had_old = dest.exists();
    if had_old {
        retry_io(|| fs::rename(dest, &old)).map_err(|e| {
            format!("{} is in use; stop the services that use it and try again ({e})", dest.display())
        })?;
    }
    if let Err(e) = retry_io(|| fs::rename(src, dest)) {
        if had_old {
            let _ = fs::rename(&old, dest);
        }
        return Err(format!("Failed to move files to final destination: {e}"));
    }
    if had_old {
        for name in keep {
            let (kept, target) = (old.join(name), dest.join(name));
            if !kept.exists() {
                continue;
            }
            // The new copy's default yields to the user's file or folder.
            let _ = if target.is_dir() { fs::remove_dir_all(&target) } else { fs::remove_file(&target) };
            retry_io(|| fs::rename(&kept, &target)).map_err(|e| {
                format!("Cannot carry over {name} from the previous install; it is still in {}: {e}", old.display())
            })?;
        }
        let _ = fs::remove_dir_all(&old);
    }
    Ok(())
}

#[tauri::command]
async fn install_binary(
    app: tauri::AppHandle,
    svc_type: String,
    version: String,
    url: String,
    dest_dir: String,
    expected_size_mb: Option<f64>,
) -> Result<String, String> {
    let log_event = format!("{}-install-log", svc_type);
    let app_clone = app.clone();
    
    let emit_log = move |msg: &str| {
        let _ = app_clone.emit(&log_event, msg);
    };

    emit_log(&format!("Starting download for {} {}...", svc_type, version));
    
    let client = download_client()?;
    let mut download_urls = vec![url.clone()];
    if url.contains("downloads.php.net/~windows/releases/php-") {
        download_urls.push(url.replace(
            "downloads.php.net/~windows/releases/php-",
            "downloads.php.net/~windows/releases/archives/php-",
        ));
    }

    let mut last_error = String::new();
    let mut res = None;
    for (idx, candidate_url) in download_urls.iter().enumerate() {
        if idx > 0 {
            emit_log("Primary PHP URL was not available. Trying archived PHP release...");
        }

        match client.get(candidate_url).send().await {
            Ok(response) if response.status().is_success() => {
                res = Some(response);
                break;
            }
            Ok(response) => {
                last_error = format!("HTTP {}", response.status());
            }
            Err(e) => {
                last_error = e.to_string();
            }
        }
    }

    let res = res.ok_or_else(|| format!("Download failed: {}", last_error))?;

    let total_size = {
        let header_size = res.content_length().unwrap_or(0);
        if header_size > 0 {
            header_size
        } else if let Some(mb) = expected_size_mb {
            (mb * 1024.0 * 1024.0) as u64
        } else {
            0u64
        }
    };
    if total_size > 0 {
        emit_log(&format!("Download size: {:.2} MB", total_size as f64 / 1024.0 / 1024.0));
    } else {
        emit_log("Download size: unknown (streaming...)");
    }

    let dest_path = std::path::PathBuf::from(&dest_dir);
    if !dest_path.parent().unwrap().exists() {
        fs::create_dir_all(dest_path.parent().unwrap()).map_err(|e| e.to_string())?;
    }

    // Streamed to a file next to the destination: kept in memory, a MySQL zip peaked near 400 MB.
    let zip_path = download_zip_path_for(&dest_path);
    let written = async {
        use futures_util::StreamExt;
        use tokio::io::AsyncWriteExt;

        let file = tokio::fs::File::create(&zip_path)
            .await
            .map_err(|e| format!("Cannot create {}: {e}", zip_path.display()))?;
        let mut file = tokio::io::BufWriter::with_capacity(1 << 20, file);
        let mut body = res.bytes_stream();
        let mut downloaded: u64 = 0;
        // Progress at most every 100 ms: per 64 KB it was ~4,000 UI updates for a 250 MB MySQL zip.
        let mut last_emit = std::time::Instant::now();

        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;

            if last_emit.elapsed() >= std::time::Duration::from_millis(100) {
                last_emit = std::time::Instant::now();
                let downloaded_mb = (downloaded as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0;

                if total_size > 0 {
                    let pct = (downloaded as f64 / total_size as f64 * 100.0).min(99.0) as u32;
                    let total_mb = (total_size as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0;
                    let _ = app.emit("download-progress", serde_json::json!({
                        "svcType": svc_type,
                        "pct": pct,
                        "downloaded": downloaded_mb,
                        "total": total_mb
                    }));
                } else {
                    // Unknown size: smooth bouncing 5→85→5 pattern
                    let steps = downloaded / (64 * 1024);
                    let cycle = steps % 32;
                    let fake_pct = if cycle <= 16 { 5 + cycle * 5 } else { 85 - (cycle - 16) * 5 } as u32;
                    let _ = app.emit("download-progress", serde_json::json!({
                        "svcType": svc_type,
                        "pct": fake_pct,
                        "downloaded": downloaded_mb,
                        "total": 0
                    }));
                }
            }
        }
        file.flush().await.map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = written {
        let _ = fs::remove_file(&zip_path);
        return Err(e);
    }

    emit_log("Download complete. Extracting file contents...");

    // Extraction, moves and post-install checks take seconds: keep them off the async workers.
    let zip = zip_path.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        unpack_install(&svc_type, &version, &dest_path, &zip, emit_log)
    })
    .await;
    let _ = fs::remove_file(&zip_path);
    result.map_err(|e| e.to_string())?
}

/// `<dest>.download.zip`, the temporary download next to the install folder.
fn download_zip_path_for(dest: &Path) -> std::path::PathBuf {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dest.with_file_name(format!("{name}.download.zip"))
}

/// Extracts the downloaded zip into `dest_path` and runs the per-service post-install steps.
fn unpack_install(
    svc_type: &str,
    version: &str,
    dest_path: &Path,
    zip_path: &Path,
    emit_log: impl Fn(&str),
) -> Result<String, String> {
    let temp_extract_dir = temp_extract_dir_for(dest_path);
    if temp_extract_dir.exists() {
        fs::remove_dir_all(&temp_extract_dir).ok();
    }
    fs::create_dir_all(&temp_extract_dir).map_err(|e| e.to_string())?;

    // Any failure below must not leave the extracted copy behind.
    let placed = (|| -> Result<(), String> {
        let zip = fs::File::open(zip_path).map_err(|e| e.to_string())?;
        zip_extract::extract(std::io::BufReader::new(zip), &temp_extract_dir, true).map_err(|e| e.to_string())?;

        emit_log("Extraction finished. Finalizing paths...");

        // If there's only one directory inside, move that instead (common in ZIPs)
        let mut source_to_move = temp_extract_dir.clone();
        let mut count = 0;
        let mut last_entry = None;
        for entry in fs::read_dir(&temp_extract_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().is_dir() {
                last_entry = Some(entry.path());
            }
            count += 1;
        }

        if count == 1 && last_entry.is_some() {
            source_to_move = last_entry.unwrap();
        } else if svc_type == "web" {
            // Special case for Apache (often has Apache24 folder)
            let apache_inner = temp_extract_dir.join("Apache24");
            if apache_inner.exists() {
                source_to_move = apache_inner;
            }
        }

        if svc_type == "tunnel" {
            let tunnel_name = dest_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let final_exe_path = dest_path.with_extension("exe");
            let candidate_exe = source_to_move.join(format!("{}.exe", tunnel_name));

            if candidate_exe.exists() {
                if final_exe_path.exists() {
                    fs::remove_file(&final_exe_path).ok();
                }
                return fs::rename(&candidate_exe, &final_exe_path).map_err(|e| {
                    format!("Failed to move tunnel executable to final destination: {}", e)
                });
            }
        }
        let keep: &[&str] = match svc_type {
            "db" => &["data", "my.ini"],
            "php" => &["php.ini"],
            _ => &[],
        };
        replace_dir(&source_to_move, dest_path, keep)
    })();

    if temp_extract_dir.exists() {
        emit_log("Cleaning up temporary files...");
        fs::remove_dir_all(&temp_extract_dir).ok();
    }
    placed?;

    // Post-install: PHP ini
    if svc_type == "php" {
        let ini_path = dest_path.join("php.ini");
        if !ini_path.exists() {
            if copy_first_existing_template(&dest_path, "php.ini", &["php.ini-development", "php.ini-production"])? {
                emit_log("Creating initial php.ini from development template...");
            }
        }
        if ini_path.exists() && patch_php_ini_extensions(ini_path.to_string_lossy().to_string()) {
            emit_log("Applied DevStack PHP defaults (extensions, memory/upload limits).");
        }
        // Without the matching Visual C++ runtime php.exe cannot even start; say so now
        // instead of letting the FastCGI pools crash later without a reason.
        let output = crate::site_config::hidden_command(dest_path.join("php.exe")).args(["-n", "-v"]).output();
        match output {
            Ok(out) if out.status.success() => {
                emit_log(String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("PHP OK"));
            }
            Ok(out) => {
                let code = out.status.code().unwrap_or(0) as u32;
                return Err(format!(
                    "PHP {version} was installed but does not start (exit code {code:#X}). Install the latest Microsoft Visual C++ Redistributable (x64) and try again. {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Err(e) => return Err(format!("PHP {version} was installed but php.exe cannot be run: {e}")),
        }
    } else if svc_type == "web" {
        ensure_apache_log_files(dest_path.to_string_lossy().to_string())?;
        emit_log("Created initial Apache log files.");
    } else if svc_type == "db" {
        let ini_path = dest_path.join("my.ini");
        if !ini_path.exists() {
            if copy_first_existing_template(&dest_path, "my.ini", &["my.ini-development", "my-default.ini", "my.ini-example"])? {
                emit_log("Creating initial my.ini from bundled template...");
            } else {
                emit_log("No bundled MySQL template found, DevStack will generate a minimal my.ini on first start.");
            }
        }
        emit_log("Creating data directory and my.ini configuration for MySQL...");
    }

    emit_log("DONE");
    Ok("SUCCESS".into())
}

/// Download a single file (non-zip) directly to the destination path.
/// Used for tools like mkcert.exe that are distributed as standalone executables.
#[tauri::command]
async fn download_file(url: String, dest_path: String) -> Result<(), String> {
    use futures_util::StreamExt;

    let client = download_client()?;

    let res = client.get(&url).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Download failed: HTTP {}", res.status()));
    }

    let mut bytes = Vec::new();
    let mut body = res.bytes_stream();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
    }

    // Ensure parent directory exists
    if let Some(parent) = std::path::Path::new(&dest_path).parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest_path, &bytes).map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
async fn download_file_with_progress(
    app: tauri::AppHandle,
    svc_type: String,
    label: String,
    url: String,
    dest_path: String,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let log_event = format!("{}-install-log", svc_type);
    let emit_log = |msg: &str| {
        let _ = app.emit(&log_event, msg);
    };

    emit_log(&format!("Download URL: {}", url));
    emit_log(&format!("Starting direct download for {}...", label));

    let client = download_client()?;

    let res = client.get(&url).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Download failed: HTTP {}", res.status()));
    }

    let total_size = res.content_length().unwrap_or(0);
    if total_size > 0 {
        emit_log(&format!("Download size: {:.2} MB", total_size as f64 / 1024.0 / 1024.0));
    } else {
        emit_log("Download size: unknown (streaming...)");
    }

    let mut bytes = Vec::new();
    let mut body = res.bytes_stream();
    let mut downloaded: u64 = 0;
    // Progress at most every 100 ms: per 64 KB it was ~4,000 UI updates for a 250 MB MySQL zip.
    let mut last_emit = std::time::Instant::now();

    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        bytes.extend_from_slice(&chunk);
        downloaded += chunk.len() as u64;

        if last_emit.elapsed() >= std::time::Duration::from_millis(100) {
            last_emit = std::time::Instant::now();
            let downloaded_mb = (downloaded as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0;

            if total_size > 0 {
                let pct = (downloaded as f64 / total_size as f64 * 100.0).min(100.0) as u32;
                let total_mb = (total_size as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0;
                let _ = app.emit("download-progress", serde_json::json!({
                    "svcType": svc_type,
                    "pct": pct,
                    "downloaded": downloaded_mb,
                    "total": total_mb
                }));
            }
        }
    }

    if let Some(parent) = std::path::Path::new(&dest_path).parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest_path, &bytes).map_err(|e| e.to_string())?;

    let _ = app.emit("download-progress", serde_json::json!({
        "svcType": svc_type,
        "pct": 100,
        "downloaded": (downloaded as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0,
        "total": if total_size > 0 { (total_size as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0 } else { 0.0 }
    }));
    emit_log(&format!("Saved file to {}", dest_path));

    Ok(())
}

/// Fetch available Apache versions from apachelounge.com dynamically using reqwest.
/// Returns a list of {version, url} objects — no PowerShell, no child processes.
#[tauri::command]
async fn fetch_apache_versions() -> Result<Vec<serde_json::Value>, String> {
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 DevStack/1.0")
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    // Scrape the current page plus version-specific/archive pages. ApacheLounge
    // spreads older Windows builds across these folders, so only checking the
    // top-level page can make the UI look like it has just the latest version.
    let urls = [
        "https://www.apachelounge.com/download/",
        "https://www.apachelounge.com/download/archive/",
        "https://www.apachelounge.com/download/additional/",
        "https://www.apachelounge.com/download/VS18/",
        "https://www.apachelounge.com/download/VS17/",
        "https://www.apachelounge.com/download/VS16/",
    ];
    let re =
        regex::Regex::new(r#"href="([^"]*httpd-([\d.]+)[^"]*Win64[^"]*\.zip)""#).unwrap();

    let mut seen = std::collections::HashSet::new();
    let mut results: Vec<serde_json::Value> = Vec::new();

    // Fetch every page at once, then scan them in the order above so dedup picks the same URLs.
    let pages = futures_util::future::join_all(urls.iter().map(|base_url| {
        let client = &client;
        async move { client.get(*base_url).send().await.ok()?.text().await.ok() }
    }))
    .await;

    for (base_url, html) in urls.iter().zip(pages) {
        let Some(html) = html else {
            continue;
        };

        for caps in re.captures_iter(&html) {
            let href = &caps[1];
            let ver = caps[2].to_string();
            if seen.contains(&ver) {
                continue;
            }
            seen.insert(ver.clone());

            let full_url = if href.starts_with("http") {
                href.to_string()
            } else if href.starts_with('/') {
                format!("https://www.apachelounge.com{}", href)
            } else {
                format!(
                    "{}/{}",
                    base_url.trim_end_matches('/'),
                    href.trim_start_matches('/')
                )
            };
            results.push(serde_json::json!({ "version": ver, "url": full_url }));
        }
    }

    // Sort by version descending (newest first)
    results.sort_by(|a, b| {
        let va = a["version"].as_str().unwrap_or("");
        let vb = b["version"].as_str().unwrap_or("");
        vb.cmp(va)
    });

    Ok(results)
}

/// Fetch available PHP versions using the official releases.json API.
/// Falls back to HTML scraping if the API is unavailable.
#[tauri::command]
async fn fetch_php_versions() -> Result<Vec<serde_json::Value>, String> {
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 DevStack/1.0")
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    let base_url = "https://downloads.php.net/~windows/releases/";
    let json_url = format!("{}releases.json", base_url);

    // Try the official JSON API first
    if let Ok(resp) = client.get(&json_url).send().await {
        if let Ok(text) = resp.text().await {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                let mut results: Vec<serde_json::Value> = Vec::new();

                if let Some(map) = json.as_object() {
                    for (_branch, entry) in map {
                        let ver = entry["version"].as_str().unwrap_or("").to_string();
                        if ver.is_empty() { continue; }

                        // Try TS x64 build first (preferred for Apache module)
                        let ts_keys = ["ts-vs17-x64", "ts-vs16-x64", "ts-vc15-x64"];
                        let nts_keys = ["nts-vs17-x64", "nts-vs16-x64", "nts-vc15-x64"];

                        for key in &ts_keys {
                            if let Some(zip) = entry[key]["zip"].as_object() {
                                if let Some(path) = zip["path"].as_str() {
                                    let url = format!("{}{}", base_url, path);
                                    // Extract size in MB from string like "25.02MB"
                                    let size_mb: Option<f64> = zip["size"].as_str()
                                        .and_then(|s| s.trim_end_matches("MB").parse::<f64>().ok());
                                    results.push(serde_json::json!({
                                        "version": ver,
                                        "url": url,
                                        "is_nts": false,
                                        "size_mb": size_mb
                                    }));
                                    break;
                                }
                            }
                        }

                        for key in &nts_keys {
                            if let Some(path) = entry[key]["zip"]["path"].as_str() {
                                let url = format!("{}{}", base_url, path);
                                results.push(serde_json::json!({
                                    "version": ver,
                                    "url": url,
                                    "is_nts": true
                                }));
                                break;
                            }
                        }
                    }
                }

                if !results.is_empty() {
                    // Sort descending by version
                    results.sort_by(|a, b| {
                        let va = a["version"].as_str().unwrap_or("");
                        let vb = b["version"].as_str().unwrap_or("");
                        // Semver-aware compare: split by '.' and compare numerically
                        let pa: Vec<u32> = va.split('.').map(|x| x.parse().unwrap_or(0)).collect();
                        let pb: Vec<u32> = vb.split('.').map(|x| x.parse().unwrap_or(0)).collect();
                        pb.cmp(&pa)
                    });
                    return Ok(results);
                }
            }
        }
    }

    // Fallback: scrape archives HTML
    let re = regex::Regex::new(
        r#"href="(php-(\d+\.\d+\.\d+)(?:-nts)?-Win32-(?:vs16|vs17|vc14|vc15)-x64\.zip)""#
    ).unwrap();

    let mut seen = std::collections::HashSet::new();
    let mut results: Vec<serde_json::Value> = Vec::new();
    let archives_url = "https://downloads.php.net/~windows/releases/archives/";

    if let Ok(resp) = client.get(archives_url).send().await {
        if let Ok(html) = resp.text().await {
            for caps in re.captures_iter(&html) {
                let filename = &caps[1];
                let ver = caps[2].to_string();
                let is_nts = filename.contains("-nts-");
                let seen_key = format!("{}-{}", ver, if is_nts { "nts" } else { "ts" });
                if seen.contains(&seen_key) { continue; }
                seen.insert(seen_key);
                let full_url = format!("{}{}", archives_url, filename);
                results.push(serde_json::json!({ "version": ver, "url": full_url, "is_nts": is_nts }));
            }
        }
    }

    results.sort_by(|a, b| {
        let va = a["version"].as_str().unwrap_or("");
        let vb = b["version"].as_str().unwrap_or("");
        vb.cmp(va)
    });

    Ok(results)
}


#[tauri::command]
async fn run_mysql_query(exe_path: String, query: String, port: Option<u16>) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mysql_port = port.unwrap_or(3306).to_string();
        
        let mut command = std::process::Command::new(exe_path);
        command
            .args([
                "--protocol=TCP",
                "-h",
                "127.0.0.1",
                "-P",
                &mysql_port,
                "--connect-timeout=5",
                "-u",
                "root",
                "-N",
                "-e",
                &query,
            ])
            .creation_flags(CREATE_NO_WINDOW);
        // Up to the 5 s connect timeout: keep it off the async workers.
        let output = tauri::async_runtime::spawn_blocking(move || command.output())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).to_string())
        }
    }
    #[cfg(not(target_os = "windows"))]
    { Err("Unsupported OS".into()) }
}

#[tauri::command]
async fn open_file_default(path: String, editor: Option<String>, admin: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        
        let target_editor = editor.unwrap_or_else(|| "notepad.exe".to_string());
        
        if admin {
            // Use ShellExecute via rundll32 which triggers UAC without spawning PowerShell
            // cmd /c start "" /b runas ... doesn't work well for UAC
            // Instead, we spawn the editor; Windows will prompt UAC if the file is protected
            // For hosts file specifically, Windows UAC is triggered by the editor itself
            std::process::Command::new(&target_editor)
                .arg(&path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Failed to open file: {}", e))?;
        } else {
            std::process::Command::new(&target_editor)
                .arg(&path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    { Err("Unsupported OS".into()) }
}


#[tauri::command(async)]
fn read_file_tail(path: String, lines: usize) -> Result<String, String> {
    use std::io::{Seek, SeekFrom};

    // Read only the end of the file (logs reach hundreds of MB), doubling the window
    // until it holds `lines` complete lines or covers the whole file.
    let mut file = fs::File::open(&path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut window: u64 = 64 * 1024;
    loop {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        (&mut file).take(len - start).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&buf);
        let mut all: Vec<&str> = text.lines().collect();
        if start == 0 || all.len() > lines {
            if start > 0 {
                all.remove(0); // first line is cut by the window
            }
            let from = all.len().saturating_sub(lines);
            return Ok(all[from..].join("\n"));
        }
        window *= 2;
    }
}

fn log_streams() -> &'static Mutex<std::collections::HashMap<String, u64>> {
    static STREAMS: std::sync::OnceLock<Mutex<std::collections::HashMap<String, u64>>> = std::sync::OnceLock::new();
    STREAMS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Starts a new generation for `event_name`, ending any tail task of the previous one.
fn bump_log_stream(event_name: &str) -> u64 {
    let mut streams = log_streams().lock().unwrap();
    let next = streams.get(event_name).copied().unwrap_or(0) + 1;
    streams.insert(event_name.to_string(), next);
    next
}

/// Ends the tail task of `event_name`. With `generation`, only when that stream is
/// still the current one, so a late stop cannot end a newer stream.
#[tauri::command]
fn stop_log_stream(event_name: String, generation: Option<u64>) {
    let mut streams = log_streams().lock().unwrap();
    let current = streams.get(&event_name).copied().unwrap_or(0);
    if generation.is_none_or(|g| g == current) {
        streams.insert(event_name, current + 1);
    }
}

/// Tails `path` from its end, emitting each new line as `eventName`. Returns the stream generation.
#[tauri::command]
async fn stream_log_file(app: tauri::AppHandle, eventName: String, path: String) -> Result<u64, String> {
    use tokio::io::{AsyncBufReadExt, AsyncSeekExt, BufReader};
    use tokio::fs::File;
    use std::path::Path;

    if !Path::new(&path).exists() {
        return Err("File not found".into());
    }

    // One tail task per event: a new stream (or stop_log_stream) bumps the
    // generation and the previous task exits on its next tick.
    let generation = bump_log_stream(&eventName);

    tokio::spawn(async move {
        let file = match File::open(&path).await {
            Ok(f) => f,
            Err(_) => return,
        };

        let mut reader = BufReader::new(file);
        let _ = reader.seek(std::io::SeekFrom::End(0)).await;

        let mut interval = tokio::time::interval(std::time::Duration::from_millis(1000));
        loop {
            interval.tick().await;
            if log_streams().lock().unwrap().get(&eventName) != Some(&generation) {
                return;
            }
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line).await {
                if n == 0 { break; }
                let _ = app.emit(&eventName, line.trim_end());
                line.clear();
            }
        }
    });

    Ok(generation)
}

/// Removes hand-written vhosts for `domain` (exact ServerName match) outside the
/// DevStack SITES block; returns how many were removed. Hosts lines are handled by the hosts
/// sync, so another site that now owns a similar or equal name is never touched.
#[tauri::command(async)]
fn remove_virtual_host(domain: String, vhosts_file: String) -> Result<usize, String> {
    let _config = crate::site_config::config_lock();
    let content = fs::read_to_string(&vhosts_file).map_err(|e| format!("Cannot read {vhosts_file}: {e}"))?;
    // ServerName only: a hand-written vhost that merely aliases the host serves other names too.
    let (updated, removed) = crate::site_config::remove_vhosts_outside_block(&content, &[domain], false);
    if removed > 0 {
        fs::write(&vhosts_file, updated).map_err(|e| format!("Cannot write {vhosts_file}: {e}"))?;
    }
    Ok(removed)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if ensure_elevated_on_startup() {
        return;
    }

    tauri::Builder::default()
        .manage(AppState {
            // Empty: a full scan here (~0.4 s) ran on the main thread before the window showed.
            // The first scan_processes / get_system_stats fill it on worker threads.
            sys: Mutex::new(System::new()),
            last_process_refresh: AtomicU64::new(0),
            last_stats_refresh: AtomicU64::new(0),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            pending_update: Mutex::new(None),
            devstack_dir: Mutex::new(detect_install_base_dir_internal().ok().flatten()),
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    quit_in_background(window.app_handle());
                }
            }
        })
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            greet,
            scan_processes,
            get_system_stats,
            check_ports_status,
            path_exists,
            find_redis_server,
            list_subdirs,
            find_project_manifests,
            list_node_versions,
            activate_node_version,
            deactivate_node_version,
            get_node_path_status,
            set_node_global_path,
            detect_install_base_dir,
            ensure_devstack_layout,
            ensure_install_marker,
            ensure_apache_log_files,
            open_main_devtools,
            is_app_elevated,
            relaunch_as_admin,
            check_app_update,
            install_app_update,
            open_external_target,
            get_start_on_boot,
            set_start_on_boot,
            kill_process_by_port,
            kill_process_by_port_admin,
            kill_process_by_name,
            kill_process_by_name_exact,
            set_devstack_dir,
            append_app_log,
            vc_runtime_installed,
            start_detached_process,
            update_ini_value,
            configure_apache_php,
            install_binary,
            run_mysql_query,
            open_file_default,
            create_dir,
            remove_dir,
            write_text_file,
            patch_apache_paths,
            patch_mysql_paths,
            enable_php_extension,
            disable_php_extension,
            get_php_ini_extensions,
            patch_php_ini_extensions,
            set_php_global_path,
            fetch_apache_versions,
            fetch_php_versions,
            remove_virtual_host,
            read_file_tail,
            stream_log_file,
            stop_log_stream,
            spawn_command_stream,
            cloudflare_is_authenticated,
            cloudflare_login,
            prepare_cloudflare_tunnel,
            download_file,
            download_file_with_progress,
            probe_public_url,
            cloudflare_quick_config,
            cloudflare_known_routes,
            proc_start,
            proc_stop,
            proc_stop_all,
            proc_list,
            open_devstack_terminal,
            apache_config_stale,
            apache_config_test,
            apply_apache_sites,
            build_ca_bundle,
            ensure_php_extension,
            install_php_ext_from_zip,
            mkcert_generate,
            mkcert_install,
            port_owner,
            read_text_file,
            sync_hosts_domains,
            write_managed_block,
            flush_dns_and_check,
            list_files,
            set_user_env,
            stop_windows_service,
            run_program,
            mysql_dump,
            mysql_exec,
            mysql_import,
            agent_api::agent_api_start,
            agent_api::agent_api_stop,
            agent_api::agent_api_respond
        ])
        .setup(|app| {
            let _ = cleanup_webview_state_for_fresh_install();

            let quit_i = MenuItem::with_id(app, "quit", "Quit DevStack", true, None::<&str>)?;
            let show_i = MenuItem::with_id(app, "show", "Show Main Window", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &quit_i])?;

            let _tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quit" => quit_in_background(app),
                    "show" => show_main_window(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .build(app)?;

            Ok(())
        })
        // Closing the main window is handled in on_window_event: hide, stop services, exit.
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{
        check_ports_status, download_zip_path_for, find_project_manifests, patch_httpd_conf, replace_dir, set_ini_value,
        temp_extract_dir_for, upsert_mysqld_values,
    };

    #[test]
    fn ini_value_is_set_on_any_line_and_missing_keys_are_reported() {
        let ini = "[mysqld]\r\nport=3306\r\n  Port = 3307\r\nportable=1\r\n";
        let out = set_ini_value(ini, "port", "3310").unwrap();
        assert_eq!(out, "[mysqld]\r\nport=3310\r\n  Port = 3310\r\nportable=1\r\n");
        assert!(set_ini_value(ini, "socket", "x").is_none());
        // Regex metacharacters in the key are literal.
        assert!(set_ini_value("a.b=1\n", "a.b", "2").unwrap().contains("a.b=2"));
        assert!(set_ini_value("axb=1\n", "a.b", "2").is_none());
    }

    #[test]
    fn file_tail_returns_the_last_lines_of_a_large_file() {
        let path = std::env::temp_dir().join(format!("devstack-tail-{}.log", std::process::id()));
        let body: String = (0..20_000).map(|i| format!("line {i} {}\r\n", "x".repeat(20))).collect();
        std::fs::write(&path, body).unwrap();
        let tail = super::read_file_tail(path.to_string_lossy().into_owned(), 3).unwrap();
        assert_eq!(tail.lines().map(|l| l.split(' ').nth(1).unwrap()).collect::<Vec<_>>(), ["19997", "19998", "19999"]);
        // Fewer lines than asked: the whole file.
        std::fs::write(&path, "a\nb\n").unwrap();
        assert_eq!(super::read_file_tail(path.to_string_lossy().into_owned(), 10).unwrap(), "a\nb");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn temp_extract_dir_keeps_the_full_version() {
        let dir = temp_extract_dir_for(std::path::Path::new(r"F:\devstack\bin\php\php-8.3.30"));
        assert_eq!(dir, std::path::PathBuf::from(r"F:\devstack\bin\php\php-8.3.30.tmp_extract"));
        let zip = download_zip_path_for(std::path::Path::new(r"F:\devstack\bin\php\php-8.3.30"));
        assert_eq!(zip, std::path::PathBuf::from(r"F:\devstack\bin\php\php-8.3.30.download.zip"));
    }

    #[test]
    fn unpack_install_extracts_the_downloaded_zip_into_place() {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!("devstack-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (dest, zip_path) = (root.join("redis-7.0.0"), root.join("redis-7.0.0.download.zip"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        zip.start_file("redis-7.0.0-win/redis-server.exe", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"exe").unwrap();
        zip.finish().unwrap();

        super::unpack_install("redis", "7.0.0", &dest, &zip_path, |_| {}).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("redis-server.exe")).unwrap(), "exe");
        assert!(!root.join("redis-7.0.0.tmp_extract").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_manifests_are_found_one_or_two_levels_down() {
        let root = std::env::temp_dir().join(format!("devstack-manifests-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["app", "work/api", "work/node_modules", "deep/a/b"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("devstack.json"), "{}").unwrap();
        }
        let www = format!("{}/", root.to_string_lossy().replace('\\', "/"));
        let mut found = find_project_manifests(www);
        found.sort();
        let base = root.to_string_lossy().replace('/', "\\");
        assert_eq!(found, vec![format!("{base}\\app\\devstack.json"), format!("{base}\\work\\api\\devstack.json")]);
        assert!(find_project_manifests(String::new()).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_dir_swaps_in_the_new_copy_and_drops_the_old_one() {
        let root = std::env::temp_dir().join(format!("devstack-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, dest) = (root.join("new"), root.join("php-1.0.0"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("php.exe"), "new").unwrap();
        std::fs::write(dest.join("php.exe"), "old").unwrap();
        std::fs::write(src.join("php.ini"), "default").unwrap();
        std::fs::write(dest.join("php.ini"), "tuned").unwrap();

        replace_dir(&src, &dest, &["php.ini"]).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("php.exe")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dest.join("php.ini")).unwrap(), "tuned");
        assert!(!src.exists() && !root.join("php-1.0.0.old").exists());

        // A missing source fails and leaves the existing install in place.
        assert!(replace_dir(&root.join("missing"), &dest, &[]).is_err());
        assert_eq!(std::fs::read_to_string(dest.join("php.exe")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn port_check_finds_listener_and_probes_free_ports_in_parallel() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap().port();
        // Bound then dropped: free ports that each wait out the connect timeout.
        let free: Vec<u16> = (0..40)
            .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port())
            .collect();
        let mut ports = vec![open, 0];
        ports.extend(&free);

        let started = std::time::Instant::now();
        let busy = check_ports_status(ports);
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
        assert_eq!(busy[..2], [true, false]);
        assert!(busy[2..].iter().all(|b| !b));
    }

    #[test]
    fn httpd_patch_keeps_custom_lines_and_is_idempotent() {
        let conf = "Define SRVROOT \"C:/old\"\r\nServerRoot \"C:/old\"\r\nListen 80\r\n#ServerName www.example.com:80\r\nDocumentRoot \"C:/old/htdocs\"\r\n#LoadModule proxy_module modules/mod_proxy.so\r\nTimeout 600 # my custom line\r\n";
        let once = patch_httpd_conf(conf, "F:/devstack/bin/apache/apache-2.4.66", "F:/devstack/www", 80);
        assert!(once.contains("Timeout 600 # my custom line"));
        assert!(once.contains("ServerRoot \"F:/devstack/bin/apache/apache-2.4.66\""));
        assert!(once.contains("\nLoadModule proxy_module modules/mod_proxy.so"));
        assert_eq!(patch_httpd_conf(&once, "F:/devstack/bin/apache/apache-2.4.66", "F:/devstack/www", 80), once);
    }

    #[test]
    fn httpd_patch_moves_http_port_and_keeps_443() {
        let conf = "Listen 443\r\nListen 80\r\nServerName localhost:80\r\n#ServerName www.example.com:80\r\nServerName localhost:80\r\n";
        let out = patch_httpd_conf(conf, "F:/a", "F:/www", 8080);
        assert!(out.contains("Listen 443\r\nListen 8080\r\nServerName localhost:8080\r\n#ServerName www.example.com:80\r\nServerName localhost:8080\r\n"), "{out:?}");
        assert_eq!(patch_httpd_conf(&out, "F:/a", "F:/www", 8080), out);
        let bound = patch_httpd_conf("Listen 127.0.0.1:80\r\n", "F:/a", "F:/www", 8080);
        assert!(bound.starts_with("Listen 127.0.0.1:8080\r\n"), "{bound:?}");
    }

    #[test]
    fn mysql_server_options_move_out_of_client_section() {
        let broken = "[mysqld]\nport=3306\nbasedir=F:/m\n\n[client]\nport=3306\ndefault-character-set=utf8mb4\ninnodb_buffer_pool_size=1G\nthread_cache_size=32\n";
        let forced = [("port", "3307".to_string()), ("basedir", "F:/m".to_string())];
        let defaults = [("innodb_buffer_pool_size", "512M".to_string()), ("thread_cache_size", "32".to_string())];
        let fixed = upsert_mysqld_values(broken, &forced, &defaults);
        let client = &fixed[fixed.find("[client]").unwrap()..];
        let mysqld = &fixed[..fixed.find("[client]").unwrap()];
        assert!(!client.contains("innodb_buffer_pool_size") && !client.contains("thread_cache_size"));
        assert!(client.contains("port=3307") && client.contains("default-character-set=utf8mb4"));
        // The misplaced 1G keeps its value when moved; it is not reset to the 512M default.
        assert!(mysqld.contains("innodb_buffer_pool_size=1G") && mysqld.contains("thread_cache_size=32"));
        assert!(mysqld.contains("port=3307"));
        assert_eq!(upsert_mysqld_values(&fixed, &forced, &defaults), fixed);
    }

    #[test]
    fn mysql_tuning_defaults_never_overwrite_user_values() {
        let user = "[mysqld]\r\nport=3306\r\ninnodb_buffer_pool_size=256M\r\n";
        let forced = [("port", "3306".to_string())];
        let defaults = [("innodb_buffer_pool_size", "512M".to_string()), ("table_open_cache", "4096".to_string())];
        let out = upsert_mysqld_values(user, &forced, &defaults);
        assert!(out.contains("innodb_buffer_pool_size=256M") && !out.contains("512M"));
        assert!(out.contains("table_open_cache=4096"));
        let fresh = upsert_mysqld_values("[mysqld]\r\n", &forced, &defaults);
        assert!(fresh.contains("innodb_buffer_pool_size=512M"));

        // Hyphenated spelling is the same option and is kept as written.
        let hyphen = upsert_mysqld_values("[mysqld]\r\ninnodb-buffer-pool-size=256M\r\n", &forced, &defaults);
        assert!(hyphen.contains("innodb-buffer-pool-size=256M") && !hyphen.contains("512M"));

        // BOM + commented header still parse as [mysqld]; empty / repeated misplaced values.
        let messy = "\u{feff}[mysqld] # server\r\nport=3306\r\n[client]\r\ninnodb_buffer_pool_size=\r\ntable_open_cache=100\r\ntable_open_cache=200\r\n";
        let out = upsert_mysqld_values(messy, &forced, &defaults);
        assert_eq!(out.matches("[mysqld]").count(), 1);
        assert!(out.contains("innodb_buffer_pool_size=512M") && out.contains("table_open_cache=200") && !out.contains("table_open_cache=100"));
        let mysqld = &out[..out.find("[client]").unwrap()];
        assert!(mysqld.contains("table_open_cache=200"));
    }
}
