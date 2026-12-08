//! 「切换项目 / 主机」 in the Window menu (⌘⇧H). The page switches the sidebar space itself; the menu
//! item shows the shortcut and is enabled only while the 远程主机（SSH） module is on.

use std::sync::Mutex;
use tauri::{
    menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem, WINDOW_SUBMENU_ID},
    AppHandle, Emitter, Manager, Wry,
};

pub const MENU_ID: &str = "bento-toggle-space";
const ACCELERATOR: &str = "CmdOrCtrl+Shift+H";

#[derive(Default)]
pub struct SpaceMenu(Mutex<Option<MenuItem<Wry>>>);

/// Appends the item to the default Window menu, after the window size tiers. Starts disabled
/// until the page reports the module state.
pub fn install_menu(app: &AppHandle, menu: &Menu<Wry>) -> tauri::Result<()> {
    let Some(window_menu) = menu.items()?.into_iter().find_map(|item| match item {
        MenuItemKind::Submenu(submenu) if submenu.id().as_ref() == WINDOW_SUBMENU_ID => Some(submenu),
        _ => None,
    }) else {
        return Ok(());
    };
    // Right after 最大窗口 (Minimize, Zoom, separator, three tiers), or at the end.
    let index = window_menu.items()?.len().min(6);
    let item = MenuItem::with_id(app, MENU_ID, "切换项目 / 主机", false, Some(ACCELERATOR))?;
    window_menu.insert(&PredefinedMenuItem::separator(app)?, index)?;
    window_menu.insert(&item, index + 1)?;
    *app.state::<SpaceMenu>().0.lock().unwrap_or_else(|error| error.into_inner()) = Some(item);
    Ok(())
}

pub fn is_menu(id: &str) -> bool {
    id == MENU_ID
}

pub fn handle_menu(app: &AppHandle) {
    crate::reopen_main_window(app);
    let _ = app.emit_to("main", "bento-toggle-space", ());
}

/// Called by the page whenever the 远程主机（SSH） module is turned on or off.
#[tauri::command]
pub fn set_space_menu_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    if let Some(item) = app.state::<SpaceMenu>().0.lock().unwrap_or_else(|error| error.into_inner()).as_ref() {
        item.set_enabled(enabled).map_err(|error| error.to_string())?;
    }
    Ok(())
}
