//! 「窗口大小」: three size tiers for the main window, chosen in Settings, the Window menu
//! or with ⌃⌘1 / ⌃⌘2 / ⌃⌘3. The choice is saved and re-applied, recomputed for the current
//! screen, on the next launch. Dragging the window edge does not change the saved tier.

pub mod tiers;

use serde::Serialize;
use std::sync::Mutex;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItemKind, PredefinedMenuItem, WINDOW_SUBMENU_ID},
    AppHandle, Emitter, Manager, WebviewWindow, Wry,
};
pub use tiers::Tier;

const MENU_PREFIX: &str = "bento-window-size-";
pub const CHANGED_EVENT: &str = "bento-window-size";

/// The Window menu's check items, so every way of switching keeps them in sync.
#[derive(Default)]
pub struct WindowSizeMenu(Mutex<Vec<(Tier, CheckMenuItem<Wry>)>>);

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TierInfo {
    tier: &'static str,
    label: &'static str,
    width: u32,
    height: u32,
    /// False when this screen is too small for the tier, so it equals the tier below.
    available: bool,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WindowSizeState {
    tier: &'static str,
    tiers: Vec<TierInfo>,
}

fn accelerator(tier: Tier) -> &'static str {
    match tier {
        Tier::Standard => "Ctrl+Cmd+1",
        Tier::Large => "Ctrl+Cmd+2",
        Tier::Largest => "Ctrl+Cmd+3",
    }
}

/// Adds the three tiers to the default Window menu, after Minimize / Zoom.
pub fn install_menu(app: &AppHandle, menu: &Menu<Wry>) -> tauri::Result<()> {
    let Some(window_menu) = menu.items()?.into_iter().find_map(|item| match item {
        MenuItemKind::Submenu(submenu) if submenu.id().as_ref() == WINDOW_SUBMENU_ID => Some(submenu),
        _ => None,
    }) else {
        return Ok(());
    };
    let current = saved_tier();
    let index = window_menu.items()?.len().min(2);
    let mut items = Vec::new();
    window_menu.insert(&PredefinedMenuItem::separator(app)?, index)?;
    for (offset, tier) in Tier::ALL.into_iter().enumerate() {
        let item = CheckMenuItem::with_id(
            app,
            format!("{MENU_PREFIX}{}", tier.as_str()),
            format!("{}窗口", tier.label()),
            true,
            tier == current,
            Some(accelerator(tier)),
        )?;
        window_menu.insert(&item, index + 1 + offset)?;
        items.push((tier, item));
    }
    *app.state::<WindowSizeMenu>().0.lock().unwrap_or_else(|error| error.into_inner()) = items;
    Ok(())
}

pub fn is_menu(id: &str) -> bool {
    id.starts_with(MENU_PREFIX)
}

pub fn handle_menu(app: &AppHandle, id: &str) {
    let Some(tier) = id.strip_prefix(MENU_PREFIX).and_then(Tier::parse) else { return };
    if let Err(error) = select(app, tier) {
        // Re-sync the check marks the click toggled, then explain why nothing changed.
        sync_menu(app, saved_tier());
        let _ = app.emit_to("main", "bento-window-size-error", error);
    }
}

fn sync_menu(app: &AppHandle, current: Tier) {
    for (tier, item) in app.state::<WindowSizeMenu>().0.lock().unwrap_or_else(|error| error.into_inner()).iter() {
        let _ = item.set_checked(*tier == current);
    }
}

fn saved_tier() -> Tier {
    crate::open_project_db().ok()
        .and_then(|conn| crate::settings::window_size(&conn).ok())
        .unwrap_or_default()
}

/// The work area of the window's screen in logical points, plus what centering needs.
struct Area {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

impl Area {
    fn logical(&self) -> (f64, f64) {
        (f64::from(self.width) / self.scale, f64::from(self.height) / self.scale)
    }
}

fn work_area(window: &WebviewWindow) -> Option<Area> {
    let monitor = window.current_monitor().ok().flatten()
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    (area.size.width > 0 && area.size.height > 0 && scale > 0.0).then(|| Area {
        x: area.position.x,
        y: area.position.y,
        width: area.size.width,
        height: area.size.height,
        scale,
    })
}

/// Sizes the window to `tier` for its current screen and centers it in the work area.
pub fn apply(window: &WebviewWindow, tier: Tier) -> tauri::Result<()> {
    let Some(area) = work_area(window) else {
        window.set_size(tauri::LogicalSize::new(1440.0, 900.0))?;
        return window.center();
    };
    if window.is_maximized().unwrap_or(false) {
        window.unmaximize()?;
    }
    let (width, height) = area.logical();
    let size = tiers::size(tier, width, height);
    window.set_size(tauri::LogicalSize::new(size.width, size.height))?;
    // Native size changes are queued; outer_size can still report the old size here.
    let (x, y) = tiers::centered(area.x, area.y, area.width, area.height, area.scale, size);
    window.set_position(tauri::PhysicalPosition::new(x, y))
}

/// First launch of the main window: the saved tier, recomputed for today's screen.
pub fn apply_saved(window: &WebviewWindow) -> tauri::Result<()> {
    apply(window, saved_tier())
}

/// Saves `tier`, resizes the main window and tells every surface about it.
pub fn select(app: &AppHandle, tier: Tier) -> Result<WindowSizeState, String> {
    let window = app.get_webview_window("main").ok_or("未找到主窗口")?;
    if window.is_fullscreen().unwrap_or(false) {
        return Err("请先退出全屏，再切换窗口大小".into());
    }
    crate::settings::set_window_size(&crate::open_project_db()?, tier)?;
    if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        crate::reopen_main_window(app);
    }
    apply(&window, tier).map_err(|error| format!("调整窗口大小失败：{error}"))?;
    sync_menu(app, tier);
    let state = state_for(&window, tier);
    let _ = app.emit_to("main", CHANGED_EVENT, state.clone());
    Ok(state)
}

fn state_for(window: &WebviewWindow, tier: Tier) -> WindowSizeState {
    let (width, height) = work_area(window).map(|area| area.logical()).unwrap_or((1440.0, 900.0));
    let sizes = tiers::sizes(width, height);
    let available = tiers::available(width, height);
    WindowSizeState {
        tier: tier.as_str(),
        tiers: Tier::ALL.into_iter().map(|item| TierInfo {
            tier: item.as_str(),
            label: item.label(),
            width: sizes[item.index()].width as u32,
            height: sizes[item.index()].height as u32,
            available: available[item.index()],
        }).collect(),
    }
}

#[tauri::command]
pub fn get_window_size(app: AppHandle) -> Result<WindowSizeState, String> {
    let window = app.get_webview_window("main").ok_or("未找到主窗口")?;
    Ok(state_for(&window, saved_tier()))
}

#[tauri::command]
pub fn set_window_size(app: AppHandle, tier: String) -> Result<WindowSizeState, String> {
    let tier = Tier::parse(&tier).ok_or("窗口大小只能是标准、较大或最大")?;
    select(&app, tier)
}
