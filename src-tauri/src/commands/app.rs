use crate::state::AppState;
use ide_command::desktop_command;
use ide_core::settings::Settings;
use ide_core::{EventSink, IdeError, IdeResult};
use ide_language::LanguageInfo;
use ide_workspace::settings::SettingsScope;
use ide_workspace::{RecentProject, RecentProjectGroup};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::PathBuf;
use tauri::{Manager, State, Window};

#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub platform: String,
    pub windows_build_number: Option<u32>,
    pub config_dir: ide_core::IpcPath,
    /// User data (plugins, scratches, Local History); follows `OPENIDEA_DATA_DIR`.
    pub data_dir: ide_core::IpcPath,
    /// Linux on a Wayland display: GTK draws the frameless windows' shadow and resize edges.
    pub wayland: bool,
    /// Caption buttons of the frameless title bar: the desktop's layout on Linux.
    pub window_buttons: ide_core::platform::WindowButtonLayout,
}

use ide_host::ops::project::LightEditInfo;
pub use ide_host::ops::project::ProjectInfo;

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    state.note_ipc();
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        platform: std::env::consts::OS.into(),
        windows_build_number: ide_core::platform::windows_build_number(),
        config_dir: state.config_dir.clone().into(),
        data_dir: state.data_dir.clone().into(),
        #[cfg(target_os = "linux")]
        wayland: crate::linux_window_state::is_wayland(),
        #[cfg(not(target_os = "linux"))]
        wayland: false,
        #[cfg(target_os = "linux")]
        window_buttons: ide_core::platform::WindowButtonLayout::for_linux(
            crate::linux_window_state::decoration_layout().as_deref(),
            |key| std::env::var(key).ok(),
        ),
        #[cfg(not(target_os = "linux"))]
        window_buttons: Default::default(),
    }
}

/// The directories the app currently uses, for the Configuration directory
/// settings row (Settings › System Settings).
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppHome {
    pub config_dir: ide_core::IpcPath,
    pub data_dir: ide_core::IpcPath,
    /// The base itself (config/ and system/ under it); absent only when the
    /// home directory is unknown and the platform dirs are the fallback.
    pub base: Option<ide_core::IpcPath>,
    /// Whether `base` is the built-in default (`~/.openidea`), so the settings
    /// row offers a reset only for a chosen base.
    pub is_default: bool,
    pub env_override: bool,
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn app_home() -> AppHome {
    let resolved = crate::paths::current();
    let base = match &resolved.layout {
        crate::paths::Layout::Custom(base) => Some(base.clone().into()),
        crate::paths::Layout::Default => None,
    };
    AppHome {
        config_dir: resolved.locations.config.clone().into(),
        data_dir: resolved.locations.data.clone().into(),
        base,
        is_default: resolved.is_default(),
        env_override: std::env::var_os("OPENIDEA_HOME").is_some(),
    }
}

/// Records a switch to `path` (Settings › Configuration directory). The new
/// directory takes effect on the next start, when the migration dialog asks
/// whether to move the existing data.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn app_home_set(path: String) -> IdeResult<()> {
    let resolved = crate::paths::current();
    if std::env::var_os("OPENIDEA_HOME").is_some() {
        return Err(IdeError::internal("OPENIDEA_HOME is set and takes precedence"));
    }
    let target = PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(IdeError::internal("the configuration directory must be an absolute path"));
    }
    if let crate::paths::Layout::Custom(base) = &resolved.layout
        && base == &target
    {
        // The same directory: nothing to switch, but choosing it again
        // revives the prompt a decline may have silenced.
        crate::paths::clear_skip_marker(&resolved.defaults.config);
        return Ok(());
    }
    std::fs::create_dir_all(&target).map_err(|e| IdeError::internal(e.to_string()))?;
    let current = match &resolved.layout {
        crate::paths::Layout::Custom(base) => Some(base.as_path()),
        crate::paths::Layout::Default => None,
    };
    if crate::paths::base_conflicts(&target, &resolved.defaults, current, resolved.default_base.as_deref()) {
        return Err(IdeError::internal(
            "the configuration directory must not be inside or contain an existing data directory",
        ));
    }
    // The pointer records where the data actually lives (see `paths::data_home`),
    // so the next start can offer to migrate it; a new switch also asks again.
    crate::paths::write_pointer(
        &resolved.defaults.config,
        &crate::paths::Layout::Custom(target),
        Some(&crate::paths::data_home(resolved)),
    )
    .map_err(|e| IdeError::internal(e.to_string()))?;
    crate::paths::clear_skip_marker(&resolved.defaults.config);
    Ok(())
}

/// Records a switch back to the built-in default base; mirrors `app_home_set`.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn app_home_reset() -> IdeResult<()> {
    let resolved = crate::paths::current();
    if std::env::var_os("OPENIDEA_HOME").is_some() {
        return Err(IdeError::internal("OPENIDEA_HOME is set and takes precedence"));
    }
    // Already on the built-in base: nothing to record (an idempotent no-op).
    if resolved.is_default() {
        return Ok(());
    }
    // The `default` sentinel resolves to the built-in base on the next start.
    crate::paths::write_pointer(
        &resolved.defaults.config,
        &crate::paths::Layout::Default,
        Some(&crate::paths::data_home(resolved)),
    )
    .map_err(|e| IdeError::internal(e.to_string()))?;
    crate::paths::clear_skip_marker(&resolved.defaults.config);
    Ok(())
}

/// What a migration would do, for the startup dialog: move `entries` from
/// the previous location into the resolved one.
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MigrationStatus {
    pub pending: bool,
    pub entries: usize,
    pub from: Vec<ide_core::IpcPath>,
    pub to: Vec<ide_core::IpcPath>,
}

/// The directories a layout writes (the platform's three roots, deduplicated,
/// or a base's two sides).
fn side_dirs(layout: &crate::paths::Layout, defaults: &crate::paths::PlatformDirs) -> Vec<ide_core::IpcPath> {
    crate::paths::all_roots(layout, defaults).into_iter().map(Into::into).collect()
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn migration_status() -> MigrationStatus {
    let resolved = crate::paths::current();
    let from = crate::paths::previous_layout(resolved);
    let entries = from
        .as_ref()
        .map(|f| crate::paths::migration_pending(f, &resolved.layout, &resolved.defaults).unwrap_or(0))
        .unwrap_or(0);
    MigrationStatus {
        pending: entries > 0,
        entries,
        from: from.as_ref().map(|f| side_dirs(f, &resolved.defaults)).unwrap_or_default(),
        to: side_dirs(&resolved.layout, &resolved.defaults),
    }
}

/// Moves the previous location's data into the resolved one (after a
/// switch): migrate, rewrite stored paths, move the previous directories to
/// the trash, and drop the pointer's previous line so the dialog stays gone.
/// With any failed entry the previous location is kept and asked about again
/// on the next start.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn migration_apply(state: State<'_, AppState>) -> crate::paths::Migration {
    let resolved = crate::paths::current();
    let Some(from) = crate::paths::previous_layout(resolved) else {
        return crate::paths::Migration::default();
    };
    let to = &resolved.layout;
    // A target the boot filled with fresh files is replaceable; so is one a
    // previous failed migration already marked.
    let replace = state.fresh_target || crate::paths::migration_incomplete(resolved);
    let result = crate::paths::migrate(&from, to, &resolved.defaults, replace);
    if result.failed == 0 {
        if let Err(e) = crate::paths::rewrite(&from, to, &resolved.defaults) {
            tracing::warn!("migration: rewriting stored paths failed: {e}");
        }
        // Launchers installed under the old base embed its absolute paths.
        crate::paths::repair_moved_tool_launchers(&from, to, &resolved.defaults);
        if let Err(e) = crate::paths::trash(&from, &resolved.defaults) {
            tracing::warn!("migration: moving the previous directories to the trash failed: {e}");
        }
        // The trash may have taken the pointer file with it (it sits inside
        // the platform config dir): drop it when the target is the platform
        // layout, else rewrite it so the new base stays authoritative.
        match to {
            crate::paths::Layout::Default => crate::paths::remove_pointer(&resolved.defaults.config),
            crate::paths::Layout::Custom(base) => {
                let _ = crate::paths::write_pointer(
                    &resolved.defaults.config,
                    &crate::paths::Layout::Custom(base.clone()),
                    None,
                );
            }
        }
    }
    tracing::info!("migration: {} entries moved into the resolved location ({} failed)", result.moved, result.failed);
    result
}

/// The dialog's "Don't migrate"; `remember` records "don't ask again" until
/// the next switch.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn migration_decline(remember: bool) -> IdeResult<()> {
    let resolved = crate::paths::current();
    if remember {
        crate::paths::write_skip_marker(&resolved.defaults.config).map_err(|e| IdeError::internal(e.to_string()))?;
    }
    Ok(())
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn recent_projects(app: tauri::AppHandle) -> Vec<RecentProject> {
    let state = app.state::<AppState>();
    state.note_ipc();
    let items = state.recent.list();
    // Reading every project's `.git/HEAD` may touch slow disks: off the async runtime.
    match tauri::async_runtime::spawn_blocking(move || ide_workspace::recent::with_live_branches(items)).await {
        Ok(items) => items,
        Err(_) => state.recent.list(),
    }
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn remove_recent_project(state: State<'_, AppState>, path: PathBuf) -> IdeResult<()> {
    state.recent.remove(&path)?;
    crate::jump_list::refresh(&state.app, state.recent.list());
    Ok(())
}

/// The welcome screen's project groups.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn recent_project_groups(state: State<'_, AppState>) -> Vec<RecentProjectGroup> {
    state.recent.groups()
}

/// Replaces the project groups; returns them as saved (names trimmed and unique, each
/// project in one group, only recent projects).
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn set_recent_project_groups(
    state: State<'_, AppState>,
    groups: Vec<RecentProjectGroup>,
) -> IdeResult<Vec<RecentProjectGroup>> {
    state.recent.set_groups(groups)
}

pub(crate) async fn open_project(window: Window, path: PathBuf) -> IdeResult<ProjectInfo> {
    // Opening touches the disk (index cache, watcher, git): keep it off the async runtime threads.
    let app = window.app_handle().clone();
    let label = window.label().to_owned();
    // Replacing this window's project (the UI skips reopening the same one).
    if app.state::<AppState>().project(&label).is_ok() {
        crate::windows::close_auxiliary_windows(&app, &label);
    }
    let opened = tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().open_project(&label, &path))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))??;
    let info = ide_host::ops::project::opened_info(opened);
    let _ = window.set_title(&info.display_name);
    if let Err(error) = crate::window_groups::ensure_merged_into_existing(window.app_handle(), window.label()) {
        tracing::warn!(%error, "cannot merge project window into existing window");
    }
    window.state::<AppState>().sink.emit(ide_core::IdeEvent::WindowGroupsChanged);
    // Every project window is part of the session reopened at the next start.
    if let Err(error) = crate::window_groups::persist(window.app_handle()).await {
        tracing::warn!(%error, "cannot persist windows after opening a project");
    }
    Ok(info)
}

/// Edits the loose file `path` in this window without a project (LightEdit);
/// a window already in LightEdit keeps its files. Returns the effective (global) settings.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn light_edit_open(window: Window, path: PathBuf) -> IdeResult<LightEditInfo> {
    let app = window.app_handle().clone();
    let label = window.label().to_owned();
    if app.state::<AppState>().project(&label).is_ok_and(|p| !p.light) {
        crate::windows::close_auxiliary_windows(&app, &label);
        crate::window_groups::detach(&app, &label)?;
        crate::window_groups::persist(&app).await?;
    }
    let opened = tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().open_light(&label, Some(&path)))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))??;
    Ok(opened.into())
}

/// LightEdit without a file (File › New File from a welcome window); returns
/// the effective (global) settings.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn light_edit_open_untitled(window: Window) -> IdeResult<LightEditInfo> {
    let app = window.app_handle().clone();
    let label = window.label().to_owned();
    let log_label = label.clone();
    let result = async {
        if app.state::<AppState>().project(&label).is_ok_and(|p| !p.light) {
            crate::windows::close_auxiliary_windows(&app, &label);
            crate::window_groups::detach(&app, &label)?;
            crate::window_groups::persist(&app).await?;
        }
        tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().open_light(&label, None))
            .await
            .map_err(|e| IdeError::internal(e.to_string()))?
    };
    match result.await {
        Ok(opened) => Ok(opened.into()),
        Err(e) => {
            tracing::warn!("light_edit_open_untitled ({log_label}): {e}");
            Err(e)
        }
    }
}

fn project_info(project: &crate::state::Project) -> ProjectInfo {
    ide_host::ops::project::info(project)
}

/// File › Rename Project…: the project's display name (title bar, recent
/// projects); an empty `name` restores the folder name. Stored in the project's settings.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn project_rename(window: Window, state: State<'_, AppState>, name: String) -> IdeResult<ProjectInfo> {
    let project = ide_host::ops::project::rename(&state.host, window.label(), &name)?;
    let info = project_info(&project);
    state.record_project(&project)?;
    let _ = window.set_title(&info.display_name);
    state.sink.emit(ide_core::IdeEvent::WindowGroupsChanged);
    Ok(info)
}

// Not on the main thread: closing stops the project's language servers, runs and file watcher.
pub(crate) fn close_project(window: Window) {
    let state = window.state::<AppState>();
    crate::windows::close_auxiliary_windows(window.app_handle(), window.label());
    let _ = crate::window_groups::detach(window.app_handle(), window.label());
    state.close_project(window.label());
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        let _ = crate::window_groups::persist(&app).await;
    });
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn languages(state: State<'_, AppState>) -> Vec<LanguageInfo> {
    state.note_ipc();
    // Includes plugin languages (built-in definitions win on id clashes).
    state.languages.all().iter().map(LanguageInfo::from).collect()
}

pub(crate) fn settings_get(window: Window) -> Settings {
    let state = window.state::<AppState>();
    state.note_ipc();
    ide_host::ops::project::settings_get(&state.host, window.label())
}

pub(crate) fn settings_removed_theme(window: Window) -> Option<String> {
    let state = window.state::<AppState>();
    state.note_ipc();
    ide_host::ops::project::settings_removed_theme(&state.host, window.label())
}

/// `value` is JSON text, e.g. `14` or `"dark"`. Every window (for a project
/// value: that project's windows) is told (`IdeEvent::SettingsChanged`) so it
/// re-reads its effective settings.
pub(crate) fn settings_set(window: Window, scope: SettingsScope, key: String, value: String) -> IdeResult<Settings> {
    let app = window.app_handle().clone();
    let window = window.label().to_owned();
    // The merge validates its result by deserializing the whole `Settings`, which needs
    // ~250 KiB of stack in a debug build (measured by bisecting a thread's stack size; the
    // same with and without a settings file, so it is the type, not the data). A WebView2
    // IPC callback reaches this command with ~750 KiB of the main thread's 1 MiB already
    // used, so the merge — and anything else called from that callback — can overflow it.
    // A worker thread starts from a clean stack, where the default 2 MiB is ample.
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        settings_set_now(&state, &window, scope, &key, &value)
    })
    .join()
    .map_err(|_| IdeError::internal("settings worker panicked"))?
}

fn settings_set_now(
    state: &AppState,
    window: &str,
    scope: SettingsScope,
    key: &str,
    value: &str,
) -> IdeResult<Settings> {
    let applied = ide_host::ops::project::set_settings(&state.host, window, scope, key, value)?;
    ide_host::ops::project::apply_setting(&state.host, window, key);
    if key == "toolDownloads" || key.starts_with("toolDownloads.") {
        state.plugins.set_downloads(state.host.global_settings.effective().tool_downloads);
    }
    if key == "debugger" || key == "debugger.builtInServerPort" {
        let port = state.host.global_settings.effective().debugger.built_in_server_port;
        state.built_in_server.apply(state.app.clone(), state.host.clone(), port);
    }
    if !applied.project_scope
        && (key == "general" || key == "general.openProjectIn")
        && state.host.global_settings.effective().general.open_project_in == "tab"
    {
        let app = state.app.clone();
        let caller = window.to_owned();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = crate::window_groups::merge_all_if_needed(&app, Some(&caller)).await {
                tracing::warn!(%error, "cannot merge open project windows after enabling setting");
                return;
            }
            if crate::windows::auxiliary_parent(&caller).is_some()
                && let Some(aux) = app.get_webview_window(&caller)
            {
                let _ = aux.set_focus();
            }
        });
    }
    if !applied.project_scope {
        state.updates.wake.notify_one();
    }
    // A project value concerns only that project's window (and its settings window).
    let event = ide_core::IdeEvent::SettingsChanged { key: key.to_owned() };
    if applied.project_scope {
        let owner = AppState::owner_window(window);
        for label in [owner.to_owned(), crate::windows::settings_label(owner)] {
            let sink = crate::events::TauriSink { app: state.app.clone(), window: Some(label) };
            sink.emit(event.clone());
            if let Some(root) = &applied.roots_changed {
                sink.emit(ide_core::IdeEvent::ProjectRootsChanged { root: root.clone() });
            }
        }
    } else {
        state.sink.emit(event);
    }
    Ok(applied.settings)
}

/// File › Manage IDE Settings › Export Settings…: the global settings plus the
/// frontend's IDE-level `storage` (live / file templates, macros) to `path`.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_export(
    state: State<'_, AppState>,
    path: PathBuf,
    storage: std::collections::BTreeMap<String, String>,
) -> IdeResult<()> {
    ide_host::ops::agent::move_user_mcp_values(&state.host);
    state.global_settings.export_bundle(&path, storage)
}

#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SettingsImport {
    /// Effective settings of the calling window after the import.
    pub settings: Settings,
    /// IDE state the frontend keeps (written back to its storage).
    pub storage: std::collections::BTreeMap<String, String>,
}

/// Import Settings…: replaces the global settings with the file's; every window re-reads them.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_import(window: Window, state: State<'_, AppState>, path: PathBuf) -> IdeResult<SettingsImport> {
    let (_, storage) = state.global_settings.import_bundle(&path)?;
    let settings = global_settings_replaced(&window, &state);
    Ok(SettingsImport { settings, storage })
}

/// After the global settings file was replaced: every window and service re-reads it. Returns
/// the calling window's effective settings.
fn global_settings_replaced(window: &Window, state: &AppState) -> Settings {
    ide_host::ops::agent::move_user_mcp_values(&state.host);
    for project in state.projects() {
        let effective = project.settings.reload();
        project
            .documents
            .set_file_defaults(ide_workspace::FileDefaults::from_settings(&effective, Some(&project.root)));
        let lsp = project.lsp.clone();
        tauri::async_runtime::spawn(async move { lsp.reconfigure().await });
    }
    crate::commands::ssh::apply_ssh_settings(state);
    state.host.mcp.apply(&state.host);
    state.host.apply_proxy();
    state.host.apply_git_executable();
    state.updates.wake.notify_one();
    state.sink.emit(ide_core::IdeEvent::SettingsChanged { key: String::new() });
    ide_host::ops::project::settings_get(&state.host, window.label())
}

#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSyncOutcome {
    pub result: ide_host::ops::settings_sync::SettingsSyncResult,
    /// Effective settings of the calling window when the sync changed them.
    pub settings: Option<Settings>,
}

type SyncStorage = std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>;

/// Settings › Settings Sync › Sync Now, or an automatic sync. `storage`: the frontend's syncable
/// entries by category. `interactive`: whether git may ask for credentials.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_sync_now(
    window: Window,
    state: State<'_, AppState>,
    storage: SyncStorage,
    mode: Option<ide_host::ops::settings_sync::SettingsSyncMode>,
    interactive: bool,
) -> IdeResult<SettingsSyncOutcome> {
    let host = state.host.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        ide_host::ops::settings_sync::sync_now(&host, &storage, mode, interactive)
    })
    .await
    .map_err(|e| IdeError::internal(e.to_string()))??;
    let settings = result.settings_changed.then(|| global_settings_replaced(&window, &state));
    Ok(SettingsSyncOutcome { result, settings })
}

/// Whether the settings differ from what this computer last synced (no network).
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_sync_has_local_changes(state: State<'_, AppState>, storage: SyncStorage) -> IdeResult<bool> {
    let host = state.host.clone();
    tauri::async_runtime::spawn_blocking(move || ide_host::ops::settings_sync::has_local_changes(&host, &storage))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
}

/// Settings › Settings Sync › Test Connection: reads the configured repository with the
/// saved credentials, without writing anything.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_sync_test_connection(state: State<'_, AppState>) -> IdeResult<()> {
    let host = state.host.clone();
    tauri::async_runtime::spawn_blocking(move || ide_host::ops::settings_sync::test_connection(&host))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
}

/// Import Settings… with a JetBrains `settings.zip` or an IDE's settings folder: reads it; the
/// frontend maps and applies it.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_read_jetbrains(path: PathBuf) -> IdeResult<ide_workspace::settings::JetBrainsSettings> {
    tauri::async_runtime::spawn_blocking(move || ide_workspace::settings::read_jetbrains_settings(&path))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
}

/// The settings folders of the JetBrains IDEs installed for this user, to import from.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn settings_list_jetbrains_ides() -> IdeResult<Vec<ide_host::plugins::intellij::InstalledIdeSettings>> {
    tauri::async_runtime::spawn_blocking(|| Ok(ide_host::plugins::intellij::installed_ide_settings()))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
}

/// Import Recent Projects from JetBrains IDE: merges the recent projects and project groups of the IDE
/// whose settings folder is `path` (nothing when it has none); `dry_run` only counts them.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn recent_import_jetbrains(
    state: State<'_, AppState>,
    path: PathBuf,
    dry_run: bool,
) -> IdeResult<ide_workspace::recent::JetBrainsRecentImport> {
    let app = state.app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let xml = match std::fs::read_to_string(path.join("options").join("recentProjects.xml")) {
            Ok(xml) => xml,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                return Ok(Default::default());
            }
            Err(e) => return Err(e.into()),
        };
        let state = app.state::<AppState>();
        let summary = state.recent.import_jetbrains(&xml, dirs::home_dir().as_deref(), &path, dry_run)?;
        if summary.imported > 0 {
            crate::jump_list::refresh(&state.app, state.recent.list());
        }
        Ok(summary)
    })
    .await
    .map_err(|e| IdeError::internal(e.to_string()))?
}

pub(crate) fn project_current(window: Window) -> Option<ProjectInfo> {
    let state = window.state::<AppState>();
    state.project(window.label()).ok().filter(|p| !p.light).map(|p| project_info(&p))
}

// Off the IPC thread: Gradle source roots may walk the project for builds, slow on a network share.
pub(crate) fn project_roots(window: Window) -> IdeResult<ide_workspace::ProjectRoots> {
    let state = window.state::<AppState>();
    state.note_ipc();
    ide_host::ops::project::project_roots(&state.host, window.label())
}

// Off the IPC thread: each member's `for_project().layer(Project)` re-parses both settings layers
// and validates the merge against the whole `Settings` type, which a debug build's stack-heavy
// recursion can overflow from the WebView2 callback (see the `settings_set` note above).
pub(crate) fn project_workspace_members(window: Window) -> IdeResult<Vec<ide_host::ops::project::WorkspaceMember>> {
    let state = window.state::<AppState>();
    state.note_ipc();
    ide_host::ops::project::project_workspace_members(&state.host, window.label())
}

pub(crate) fn project_workspace_member_set(window: Window, root: PathBuf, key: String, value: String) -> IdeResult<()> {
    let state = window.state::<AppState>();
    state.note_ipc();
    ide_host::ops::project::project_workspace_member_set(&state.host, window.label(), root, key, value)
}

#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// Routes frontend logs into the backend `tracing` pipeline.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub fn log_frontend(level: LogLevel, message: String) {
    match level {
        LogLevel::Debug => tracing::debug!(target: "frontend", "{message}"),
        LogLevel::Info => tracing::info!(target: "frontend", "{message}"),
        LogLevel::Warn => tracing::warn!(target: "frontend", "{message}"),
        LogLevel::Error => tracing::error!(target: "frontend", "{message}"),
    }
}

pub(crate) async fn project_trust_set(window: Window, path: PathBuf, trusted: bool, folder: bool) -> IdeResult<()> {
    let state = window.state::<AppState>();
    state.host.set_project_trust(&path, trusted, folder).await?;
    if !trusted {
        state.plugins.restrict_project(&dunce::canonicalize(&path).unwrap_or(path));
    }
    Ok(())
}

#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn project_trust_add_location(state: State<'_, AppState>, path: PathBuf) -> IdeResult<()> {
    state.trust.add_location(&path)?;
    state.host.refresh_project_trust().await
}

pub(crate) async fn project_trust_remove_location(window: Window, path: PathBuf) -> IdeResult<()> {
    let state = window.state::<AppState>();
    state.trust.remove_location(&path)?;
    state.host.refresh_project_trust().await?;
    for project in state.host.projects().into_iter().filter(|p| !p.is_trusted()) {
        state.plugins.restrict_project(&project.root);
    }
    Ok(())
}

/// The active Xcode's app icon as a PNG `data:` URL (macOS), for the New Project wizard's Xcode
/// Project entry; `None` without Xcode or elsewhere, and the wizard draws its own glyph.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn xcode_app_icon() -> Option<String> {
    tauri::async_runtime::spawn_blocking(crate::xcode_icon::data_url).await.ok().flatten()
}

ide_command::desktop_domain!(
    app_home,
    app_home_reset,
    app_home_set,
    app_info,
    languages,
    light_edit_open,
    light_edit_open_untitled,
    log_frontend,
    migration_apply,
    migration_decline,
    migration_status,
    project_rename,
    project_trust_add_location,
    recent_import_jetbrains,
    recent_project_groups,
    recent_projects,
    remove_recent_project,
    set_recent_project_groups,
    settings_export,
    settings_import,
    settings_sync_now,
    settings_sync_has_local_changes,
    settings_sync_test_connection,
    settings_list_jetbrains_ides,
    settings_read_jetbrains,
    xcode_app_icon,
);
