use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    AppHandle, Emitter, Manager,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

#[derive(Default)]
pub struct QuitPending(AtomicBool);

#[derive(Clone, Copy)]
enum ExitAction {
    Quit,
    /// 为 true 时，确认重启后登记一次「重启并复检」。
    Restart(bool),
}

pub fn install_menu(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let menu = Menu::default(app)?;
    #[cfg(debug_assertions)]
    let before = crate::debug_e2e::menu_snapshot(&menu)?;
    // Tauri 2.11's default app submenu is first; compare against the native Quit's own text.
    let quit_text = PredefinedMenuItem::quit(app, None)?.text()?;
    let items = menu.items()?;
    let app_menu = items
        .first()
        .and_then(|item| item.as_submenu())
        .ok_or("无法找到系统应用菜单")?;
    let about = PredefinedMenuItem::about(app, None, None)?.text()?;
    let about_index = app_menu.items()?.iter().position(|item| {
        item.as_predefined_menuitem()
            .is_some_and(|item| item.text().ok().as_deref() == Some(&about))
    }).ok_or("无法找到系统菜单的关于项目")?;
    app_menu.insert(
        &MenuItem::with_id(app, "apphub-check-updates", "检查更新…", true, None::<&str>)?,
        about_index + 1,
    )?;
    app_menu.insert(
        // The webview routes ⌘, to project configuration on Overview and to Settings elsewhere.
        &MenuItem::with_id(app, "apphub-settings", "设置…", true, None::<&str>)?,
        about_index + 2,
    )?;
    let index = app_menu
        .items()?
        .iter()
        .position(|item| {
            item.as_predefined_menuitem()
                .is_some_and(|item| item.text().ok().as_deref() == Some(&quit_text))
        })
        .ok_or("无法找到系统菜单的退出项目")?;
    app_menu.remove_at(index)?;
    app_menu.insert(
        &MenuItem::with_id(app, "apphub-quit", "退出 Bento", true, Some("CmdOrCtrl+Q"))?,
        index,
    )?;
    let close_text = PredefinedMenuItem::close_window(app, None)?.text()?;
    for submenu in items.iter().filter_map(|item| item.as_submenu()) {
        if let Some(index) = submenu.items()?.iter().position(|item| {
            item.as_predefined_menuitem().is_some_and(|item| item.text().ok().as_deref() == Some(&close_text))
        }) {
            submenu.remove_at(index)?;
            submenu.insert(&MenuItem::with_id(app, "apphub-close", &close_text, true, Some("CmdOrCtrl+W"))?, index)?;
        }
    }
    crate::window_size::install_menu(app, &menu)?;
    crate::sidebar_space::install_menu(app, &menu)?;
    #[cfg(debug_assertions)]
    crate::debug_e2e::record_menu(before, crate::debug_e2e::menu_snapshot(&menu)?);
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id().as_ref() == "apphub-quit" {
            request(app);
        } else if event.id().as_ref() == "apphub-close" {
            if let Some(panel) = app.get_webview_window(crate::tray::PANEL).filter(|panel| panel.is_focused().unwrap_or(false)) {
                let _ = panel.hide();
            } else if app.get_webview_window("main").is_some_and(|window| window.is_visible().unwrap_or(false)) {
                let _ = app.emit_to("main", "bento-close-shortcut", ());
            }
        } else if event.id().as_ref() == "apphub-check-updates" {
            crate::reopen_main_window(app);
            let _ = app.emit("bento-check-updates", ());
        } else if event.id().as_ref() == "apphub-settings" {
            crate::reopen_main_window(app);
            let _ = app.emit("bento-open-settings", ());
        } else if crate::sidebar_space::is_menu(event.id().as_ref()) {
            crate::sidebar_space::handle_menu(app);
        } else if crate::window_size::is_menu(event.id().as_ref()) {
            crate::window_size::handle_menu(app, event.id().as_ref());
        } else if crate::pet::is_menu(event.id().as_ref()) {
            crate::pet::handle_menu(app, event.id().as_ref());
        } else {
            crate::tray::handle_menu(app, event.id().as_ref());
        }
    });
    Ok(())
}

pub fn request(app: &AppHandle) {
    request_exit(app, ExitAction::Quit);
}

pub fn request_restart(app: &AppHandle, recheck_permissions: bool) {
    request_exit(app, ExitAction::Restart(recheck_permissions));
}

fn request_exit(app: &AppHandle, action: ExitAction) {
    if app.state::<QuitPending>().0.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let ids: HashSet<String> = {
            let state = app.state::<crate::lifecycle::ProcessMap>();
            let data = state.lock().await;
            data.managed
                .keys()
                .cloned()
                .chain(data.stopping.values().map(|(id, _)| id.clone()))
                .collect()
        };
        let terminals = app
            .state::<crate::terminal::TerminalManager>()
            .list()
            .iter()
            .filter(|session| session.alive)
            .count();
        let unsaved = crate::remote::unsaved_files(&app);
        if ids.is_empty() && terminals == 0 && unsaved.is_empty() {
            finish(&app, action, true);
            return;
        }
        let names = tauri::async_runtime::spawn_blocking(move || {
            let mut names = Vec::new();
            let mut remaining = ids;
            if let Ok(response) = crate::get_projects_sync() {
                for project in response.projects {
                    if remaining.remove(&project.id) {
                        names.push(project.display_name.unwrap_or(project.name));
                    }
                }
            }
            names.extend(remaining);
            names
        })
        .await
        .unwrap_or_else(|_| vec!["运行中的项目".into()]);
        let mut lines = Vec::new();
        if !names.is_empty() {
            lines.push(format!("正在运行的项目：{}（将被停止）", names.join("、")));
        }
        if terminals > 0 {
            lines.push(format!(
                "打开的终端：{terminals} 个（其中运行的命令会被终止）"
            ));
        }
        if !unsaved.is_empty() {
            lines.push(format!("未保存的远程文件：{}（修改会丢失）", unsaved_summary(&unsaved)));
        }
        let message = lines.join("\n\n");
        let only_unsaved = lines.len() == 1 && !unsaved.is_empty();
        let (title, confirm_button) = match (action, only_unsaved) {
            (ExitAction::Quit, false) => ("退出 Bento？", "停止并退出"),
            (ExitAction::Restart(_), false) => ("重启 Bento？", "停止并重启"),
            (ExitAction::Quit, true) => ("退出 Bento？", "放弃修改并退出"),
            (ExitAction::Restart(_), true) => ("重启 Bento？", "放弃修改并重启"),
        };
        crate::reopen_main_window(&app);
        #[cfg(debug_assertions)]
        if let Some(confirm) = crate::debug_e2e::quit_answer(title, &message) {
            // Keep the simulated dialog open like a real one, so repeated requests can be tested.
            tokio::time::sleep(crate::debug_e2e::quit_answer_delay()).await;
            finish(&app, action, confirm);
            return;
        }
        let dialog_app = app.clone();
        app.dialog()
            .message(message)
            .title(title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(confirm_button.into(), "取消".into()))
            .show(move |confirmed| finish(&dialog_app, action, confirmed));
    });
}

fn unsaved_summary(files: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = files.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("、");
    if files.len() > SHOWN {
        text.push_str(&format!(" 等 {} 个", files.len()));
    }
    text
}

fn finish(app: &AppHandle, action: ExitAction, confirmed: bool) {
    if confirmed {
        match action {
            ExitAction::Quit => app.exit(0),
            ExitAction::Restart(recheck_permissions) => {
                // 只在用户确认后登记，取消或已有退出流程时不会在下次启动误开权限页。
                if recheck_permissions {
                    crate::permissions::mark_restart_recheck(app);
                }
                app.request_restart()
            }
        }
    } else {
        app.state::<QuitPending>().0.store(false, Ordering::SeqCst);
    }
}
