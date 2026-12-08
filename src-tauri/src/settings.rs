use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, Theme};

const FONT_SIZE: &str = "terminal.fontSize";
const MAX_PER_PROJECT: &str = "terminal.maxPerProject";
const DEFAULT_APPLIED: &str = "autostart.defaultApplied";
const APPEARANCE: &str = "appearance.theme";
const QUICK_COMMANDS: &str = "terminal.quickCommands";
pub const COMMAND_NOTICES: &str = "terminal.commandNotices";
pub const AGENT_NOTICES: &str = "terminal.agentNotices";
pub const PROGRAM_NOTICES: &str = "terminal.programNotices";
pub const SHOW_TRAY: &str = "tray.enabled";
pub const SHOW_PET: &str = "pet.enabled";
/// Where the pet shows, each on its own: on Bento's top edge, and in the screen corner.
pub const SHOW_PET_TOP: &str = "pet.top.enabled";
pub const SHOW_PET_CORNER: &str = "pet.corner.enabled";
/// Main window size tier, changed only through `window_size::select` so the window follows.
const WINDOW_SIZE: &str = "window.size";
/// 「远程主机（SSH）」 module. Unset until the app decides it once from the saved hosts
/// (on with any host, off without; see src/lib/sidebarSpaces.ts), then only the user changes it.
pub const REMOTE_ENABLED: &str = "remote.enabled";

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    fn apply(self, app: &AppHandle) -> Result<(), String> {
        let theme = self.theme();
        app.get_webview_window("main").ok_or("未找到主窗口")?.set_theme(theme)
            .map_err(|error| format!("应用窗口外观失败：{error}"))?;
        if let Some(panel) = app.get_webview_window(crate::tray::PANEL) {
            panel.set_theme(theme).map_err(|error| format!("应用菜单栏外观失败：{error}"))?;
        }
        Ok(())
    }

    fn theme(self) -> Option<Theme> {
        match self {
            Self::System => None,
            Self::Light => Some(Theme::Light),
            Self::Dark => Some(Theme::Dark),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Settings {
    #[serde(rename = "terminal.fontSize")]
    pub terminal_font_size: u8,
    #[serde(rename = "terminal.maxPerProject")]
    pub terminal_max_per_project: u8,
    #[serde(rename = "autostart.defaultApplied")]
    pub autostart_default_applied: bool,
    #[serde(rename = "appearance.theme")]
    appearance: Appearance,
    #[serde(rename = "terminal.quickCommands")]
    quick_commands: bool,
    #[serde(rename = "terminal.commandNotices")]
    command_notices: bool,
    #[serde(rename = "terminal.agentNotices")]
    agent_notices: bool,
    #[serde(rename = "terminal.programNotices")]
    program_notices: bool,
    #[serde(rename = "tray.enabled")]
    show_tray: bool,
    #[serde(rename = "pet.enabled")]
    show_pet: bool,
    #[serde(rename = "pet.top.enabled")]
    show_pet_top: bool,
    #[serde(rename = "pet.corner.enabled")]
    show_pet_corner: bool,
    #[serde(rename = "remote.enabled")]
    remote_enabled: Option<bool>,
}

pub fn enabled(conn: &Connection, key: &str) -> Result<bool, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [key], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    Ok(saved.as_deref() != Some("false"))
}

/// A saved on/off switch, or None when it was never saved.
pub fn saved_switch(conn: &Connection, key: &str) -> Result<Option<bool>, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [key], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    Ok(saved.map(|value| value != "false"))
}

pub fn read(conn: &Connection) -> Result<Settings, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [FONT_SIZE], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    let terminal_font_size = saved.and_then(|value| value.parse::<u8>().ok())
        .filter(|size| (12..=20).contains(size)).unwrap_or(14);
    Ok(Settings {
        terminal_font_size,
        terminal_max_per_project: max_per_project(conn)?,
        autostart_default_applied: default_applied(conn)?,
        appearance: read_appearance(conn)?,
        quick_commands: enabled(conn, QUICK_COMMANDS)?,
        command_notices: enabled(conn, COMMAND_NOTICES)?,
        agent_notices: enabled(conn, AGENT_NOTICES)?,
        program_notices: enabled(conn, PROGRAM_NOTICES)?,
        show_tray: enabled(conn, SHOW_TRAY)?,
        show_pet: enabled(conn, SHOW_PET)?,
        show_pet_top: enabled(conn, SHOW_PET_TOP)?,
        show_pet_corner: enabled(conn, SHOW_PET_CORNER)?,
        remote_enabled: saved_switch(conn, REMOTE_ENABLED)?,
    })
}

fn read_appearance(conn: &Connection) -> Result<Appearance, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [APPEARANCE], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    Ok(saved.as_deref().and_then(Appearance::parse).unwrap_or_default())
}

pub fn initialize_appearance(app: &AppHandle) -> Result<(), String> {
    let appearance = read_appearance(&crate::open_project_db()?)?;
    if appearance != Appearance::System {
        appearance.apply(app)?;
    }
    Ok(())
}

pub fn saved_window_theme() -> Option<Theme> {
    read_appearance(&crate::open_project_db().ok()?).ok()?.theme()
}

/// The saved window size tier; anything unreadable falls back to「标准」.
pub fn window_size(conn: &Connection) -> Result<crate::window_size::Tier, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [WINDOW_SIZE], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    Ok(saved.as_deref().and_then(crate::window_size::Tier::parse).unwrap_or_default())
}

pub fn set_window_size(conn: &Connection, tier: crate::window_size::Tier) -> Result<(), String> {
    save(conn, WINDOW_SIZE, tier.as_str())
}

pub fn max_per_project(conn: &Connection) -> Result<u8, String> {
    let saved: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [MAX_PER_PROJECT], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())?;
    Ok(saved.and_then(|value| value.parse::<u8>().ok())
        .filter(|max| (1..=6).contains(max)).unwrap_or(2))
}

pub fn default_applied(conn: &Connection) -> Result<bool, String> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM settings WHERE key = ?1)", [DEFAULT_APPLIED], |row| row.get(0))
        .map_err(|error| error.to_string())
}

pub fn record_default_applied(conn: &Connection) -> Result<(), String> {
    save(conn, DEFAULT_APPLIED, "true")
}

fn save(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = CURRENT_TIMESTAMP",
        params![key, value],
    ).map(|_| ()).map_err(|error| format!("保存设置失败：{error}"))
}

pub fn set(conn: &Connection, key: &str, value: Value) -> Result<(), String> {
    match key {
        FONT_SIZE => {
            let size = value.as_u64().filter(|size| (12..=20).contains(size))
                .ok_or("终端字号必须是 12–20 的整数")?;
            save(conn, key, &size.to_string())
        }
        MAX_PER_PROJECT => {
            let max = value.as_u64().filter(|max| (1..=6).contains(max))
                .ok_or("每个项目最多终端数必须是 1–6 的整数")?;
            save(conn, key, &max.to_string())
        }
        APPEARANCE => {
            let choice = value.as_str().filter(|choice| Appearance::parse(choice).is_some())
                .ok_or("外观必须是跟随系统、浅色或深色")?;
            save(conn, key, choice)
        }
        QUICK_COMMANDS | COMMAND_NOTICES | AGENT_NOTICES | PROGRAM_NOTICES | SHOW_TRAY | SHOW_PET | SHOW_PET_TOP | SHOW_PET_CORNER | REMOTE_ENABLED => {
            let enabled = value.as_bool().ok_or("该设置只能开启或关闭")?;
            save(conn, key, if enabled { "true" } else { "false" })
        }
        DEFAULT_APPLIED => Err("该设置由 Bento 自动管理".into()),
        _ => Err("未知设置".into()),
    }
}

#[tauri::command]
pub fn get_settings() -> Result<Settings, String> {
    read(&crate::open_project_db()?)
}

#[tauri::command]
pub fn set_setting(app: AppHandle, key: String, value: Value) -> Result<(), String> {
    let mut conn = crate::open_project_db()?;
    if key == SHOW_TRAY {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        let previous = enabled(&transaction, SHOW_TRAY)?;
        set(&transaction, &key, value)?;
        crate::tray::set_enabled(&app, enabled(&transaction, SHOW_TRAY)?)?;
        if let Err(error) = transaction.commit() {
            let _ = crate::tray::set_enabled(&app, previous);
            return Err(format!("保存菜单栏设置失败：{error}"));
        }
        return Ok(());
    }
    if key == SHOW_PET {
        set(&conn, &key, value)?;
        return crate::pet::set_enabled(&app, enabled(&conn, SHOW_PET)?);
    }
    if key == SHOW_PET_TOP || key == SHOW_PET_CORNER {
        set(&conn, &key, value)?;
        crate::pet::set_places(&app, enabled(&conn, SHOW_PET_TOP)?, enabled(&conn, SHOW_PET_CORNER)?);
        return Ok(());
    }
    if key == COMMAND_NOTICES {
        set(&conn, &key, value)?;
        app.state::<crate::terminal::TerminalManager>().set_command_notices(enabled(&conn, COMMAND_NOTICES)?);
        return Ok(());
    }
    if key == AGENT_NOTICES {
        set(&conn, &key, value)?;
        app.state::<crate::terminal::TerminalManager>().set_agent_notices(enabled(&conn, AGENT_NOTICES)?);
        return Ok(());
    }
    if key == PROGRAM_NOTICES {
        set(&conn, &key, value)?;
        app.state::<crate::terminal::TerminalManager>().set_program_notices(enabled(&conn, PROGRAM_NOTICES)?);
        return Ok(());
    }
    if key != APPEARANCE {
        return set(&conn, &key, value);
    }
    let transaction = conn.transaction().map_err(|error| error.to_string())?;
    let previous = read_appearance(&transaction)?;
    set(&transaction, &key, value)?;
    read_appearance(&transaction)?.apply(&app)?;
    if let Err(error) = transaction.commit() {
        let _ = previous.apply(&app);
        return Err(format!("保存外观失败：{error}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project_rows(conn: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
        let mut stmt = conn.prepare("SELECT * FROM projects ORDER BY id").unwrap();
        stmt.query_map([], |row| (0..row.as_ref().column_count()).map(|i| row.get(i)).collect())
            .unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn settings_migration_preserves_all_seven_existing_project_rows() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        conn.execute("DROP TABLE settings", []).unwrap();
        for i in 0..7 {
            conn.execute("INSERT INTO projects (id,name,path,port,start_command,sort_order,env,commands,created_at,updated_at)
                VALUES (?1,?2,'/tmp/项目',?3,'pnpm dev',?4,'[]','[]','2025-01-02','2025-03-04')",
                params![format!("p{i}"), format!("项目 {i}"), 6000 + i, i]).unwrap();
        }
        let before = project_rows(&conn);
        crate::init_db(&conn).unwrap();
        crate::init_db(&conn).unwrap();
        assert_eq!(project_rows(&conn), before);
        assert_eq!(read(&conn).unwrap(), Settings { terminal_font_size: 14, terminal_max_per_project: 2,
            autostart_default_applied: false, appearance: Appearance::System,
            quick_commands: true, command_notices: true, agent_notices: true, program_notices: true, show_tray: true, show_pet: true,
            show_pet_top: true, show_pet_corner: true, remote_enabled: None });
        set(&conn, FONT_SIZE, json!(18)).unwrap();
        assert_eq!(read(&conn).unwrap().terminal_font_size, 18);
        assert_eq!(project_rows(&conn), before);
    }

    /// 「在窗口顶部显示」/「在屏幕右下角显示」 were read but never accepted by `set`, so the
    /// switches answered 「未知设置」. Every on/off key `read` reports must be settable.
    #[test]
    fn every_switch_read_can_be_set() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        for key in [QUICK_COMMANDS, COMMAND_NOTICES, AGENT_NOTICES, PROGRAM_NOTICES, SHOW_TRAY, SHOW_PET, SHOW_PET_TOP, SHOW_PET_CORNER, REMOTE_ENABLED] {
            set(&conn, key, json!(false)).unwrap_or_else(|error| panic!("{key}: {error}"));
            assert!(!enabled(&conn, key).unwrap(), "{key}");
            assert_eq!(serde_json::to_value(read(&conn).unwrap()).unwrap()[key], json!(false), "{key}");
            set(&conn, key, json!(true)).unwrap();
            assert!(enabled(&conn, key).unwrap(), "{key}");
            assert!(set(&conn, key, json!("yes")).is_err(), "{key} only takes a boolean");
        }
        assert_eq!(set(&conn, "pet.nonsense", json!(true)).unwrap_err(), "未知设置");
    }

    /// The remote module stays unset (null) until the app decides it once, then keeps the saved value.
    #[test]
    fn remote_module_is_unset_until_saved() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        assert_eq!(serde_json::to_value(read(&conn).unwrap()).unwrap()[REMOTE_ENABLED], serde_json::Value::Null);
        set(&conn, REMOTE_ENABLED, json!(true)).unwrap();
        assert_eq!(read(&conn).unwrap().remote_enabled, Some(true));
        set(&conn, REMOTE_ENABLED, json!(false)).unwrap();
        assert_eq!(read(&conn).unwrap().remote_enabled, Some(false));
    }

    #[test]
    fn appearance_defaults_to_system_and_round_trips_each_choice() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        assert_eq!(read_appearance(&conn).unwrap(), Appearance::System);
        for (choice, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light), ("system", Appearance::System)] {
            set(&conn, APPEARANCE, json!(choice)).unwrap();
            assert_eq!(read_appearance(&conn).unwrap(), appearance);
            assert_eq!(serde_json::to_value(read(&conn).unwrap()).unwrap()[APPEARANCE], choice);
        }
        assert!(set(&conn, APPEARANCE, json!("invalid")).is_err());
        assert!(set(&conn, APPEARANCE, json!(true)).is_err());
        save(&conn, APPEARANCE, "invalid").unwrap();
        assert_eq!(read_appearance(&conn).unwrap(), Appearance::System);
    }

    #[test]
    fn window_size_defaults_to_standard_and_round_trips_each_tier() {
        use crate::window_size::Tier;
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        let before = serde_json::to_value(read(&conn).unwrap()).unwrap();
        assert_eq!(window_size(&conn).unwrap(), Tier::Standard);
        for tier in Tier::ALL {
            set_window_size(&conn, tier).unwrap();
            assert_eq!(window_size(&conn).unwrap(), tier);
        }
        // Only window_size::select may change it, so the window always follows the setting.
        assert!(set(&conn, WINDOW_SIZE, json!("large")).is_err());
        save(&conn, WINDOW_SIZE, "huge").unwrap();
        assert_eq!(window_size(&conn).unwrap(), Tier::Standard);
        assert_eq!(serde_json::to_value(read(&conn).unwrap()).unwrap(), before);
    }

    #[test]
    fn legacy_sidebar_preference_is_ignored_and_preserved() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        let current = serde_json::to_value(read(&conn).unwrap()).unwrap();
        let legacy_key = "sidebar.compact";
        save(&conn, legacy_key, "false").unwrap();
        crate::init_db(&conn).unwrap();
        assert_eq!(serde_json::to_value(read(&conn).unwrap()).unwrap(), current);
        assert!(set(&conn, legacy_key, json!(true)).is_err());
        let saved: String = conn.query_row("SELECT value FROM settings WHERE key = ?1", [legacy_key], |row| row.get(0)).unwrap();
        assert_eq!(saved, "false");
    }

    #[test]
    fn legacy_terminal_restore_key_is_ignored_without_losing_other_settings() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        set(&conn, FONT_SIZE, json!(18)).unwrap();
        set(&conn, MAX_PER_PROJECT, json!(4)).unwrap();
        set(&conn, APPEARANCE, json!("dark")).unwrap();
        for key in [QUICK_COMMANDS, COMMAND_NOTICES, AGENT_NOTICES, PROGRAM_NOTICES, SHOW_TRAY, SHOW_PET] {
            set(&conn, key, json!(false)).unwrap();
        }
        record_default_applied(&conn).unwrap();
        let expected = read(&conn).unwrap();

        for legacy in ["true", "false"] {
            save(&conn, "terminal.restore", legacy).unwrap();
            crate::init_db(&conn).unwrap();
            let settings = read(&conn).unwrap();
            assert_eq!(settings, expected);
            assert!(serde_json::to_value(settings).unwrap().get("terminal.restore").is_none());
        }
        assert!(set(&conn, "terminal.restore", json!(true)).is_err());
    }

    #[test]
    fn quick_commands_default_on_for_existing_settings_and_persist_across_connections() {
        let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "bento-quick-commands-{}-{}.db", std::process::id(), created.as_nanos()
        ));
        let quick_commands = |conn: &Connection| {
            serde_json::to_value(read(conn).unwrap()).unwrap()[QUICK_COMMANDS].as_bool().unwrap()
        };

        let conn = Connection::open(&path).unwrap();
        crate::init_db(&conn).unwrap();
        set(&conn, COMMAND_NOTICES, json!(false)).unwrap();
        assert!(quick_commands(&conn));
        assert!(set(&conn, QUICK_COMMANDS, json!("false")).is_err());
        set(&conn, QUICK_COMMANDS, json!(false)).unwrap();
        drop(conn);

        let conn = Connection::open(&path).unwrap();
        crate::init_db(&conn).unwrap();
        assert!(!quick_commands(&conn));
        assert!(!read(&conn).unwrap().command_notices);
        set(&conn, QUICK_COMMANDS, json!(true)).unwrap();
        drop(conn);

        let conn = Connection::open(&path).unwrap();
        assert!(quick_commands(&conn));
        drop(conn);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fresh_settings_validate_known_user_keys_and_persist_defaults_safely() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init_db(&conn).unwrap();
        assert_eq!(read(&conn).unwrap().terminal_font_size, 14);
        assert_eq!(max_per_project(&conn).unwrap(), 2);
        assert!(read(&conn).unwrap().agent_notices);
        assert!(set(&conn, AGENT_NOTICES, json!("false")).is_err());
        set(&conn, AGENT_NOTICES, json!(false)).unwrap();
        assert!(!read(&conn).unwrap().agent_notices);
        assert!(read(&conn).unwrap().program_notices);
        assert!(set(&conn, PROGRAM_NOTICES, json!(1)).is_err());
        set(&conn, PROGRAM_NOTICES, json!(false)).unwrap();
        assert!(!read(&conn).unwrap().program_notices);
        assert!(read(&conn).unwrap().command_notices);
        for value in [json!(0), json!(7), json!(-1), json!(2.5), json!(2.0), json!("2"), json!(true), Value::Null] {
            assert!(set(&conn, MAX_PER_PROJECT, value).is_err());
        }
        for max in 1..=6 {
            set(&conn, MAX_PER_PROJECT, json!(max)).unwrap();
            assert_eq!(read(&conn).unwrap().terminal_max_per_project, max);
        }
        for invalid in ["invalid", "0", "7", "2.5", "-1"] {
            save(&conn, MAX_PER_PROJECT, invalid).unwrap();
            assert_eq!(max_per_project(&conn).unwrap(), 2);
        }
        for value in [json!(11), json!(21), json!(-1), json!(14.5), json!("18"), json!(true), Value::Null] {
            assert!(set(&conn, FONT_SIZE, value).is_err());
        }
        assert!(set(&conn, "unknown", json!(18)).is_err());
        assert!(set(&conn, DEFAULT_APPLIED, json!(true)).is_err());
        for size in [12, 18, 20] {
            set(&conn, FONT_SIZE, json!(size)).unwrap();
            assert_eq!(read(&conn).unwrap().terminal_font_size, size);
        }
        conn.execute("UPDATE settings SET value = 'invalid' WHERE key = ?1", [FONT_SIZE]).unwrap();
        assert_eq!(read(&conn).unwrap().terminal_font_size, 14);
        record_default_applied(&conn).unwrap();
        assert!(read(&conn).unwrap().autostart_default_applied);
    }
}
