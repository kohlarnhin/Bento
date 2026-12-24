//! The 文件 view of a project: its local files, and the server folder it uploads to.
//!
//! A project usually goes to one server folder, so the target (host, folder, and the last
//! root/overwrite choices) is saved per project in the settings table as `deploy.<project id>`.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

const ENTRY_LIMIT: usize = 5000;

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalEntry {
    pub name: String,
    /// Path relative to the project folder, `/`-separated.
    pub rel: String,
    /// Absolute path on this Mac.
    pub path: String,
    pub dir: bool,
    pub link: bool,
    pub size: Option<u64>,
    pub modified: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Deploy {
    pub host_id: String,
    pub remote_dir: String,
    #[serde(default)]
    pub sudo: bool,
    #[serde(default)]
    pub overwrite: bool,
}

fn key(project_id: &str) -> String {
    format!("deploy.{project_id}")
}

fn project_root(conn: &Connection, project_id: &str) -> Result<PathBuf, String> {
    let path: Option<String> = conn.query_row("SELECT path FROM projects WHERE id = ?1", [project_id], |row| row.get(0))
        .optional().map_err(|error| format!("查询项目失败：{error}"))?;
    let path = path.ok_or("项目不存在")?;
    Ok(PathBuf::from(crate::expand_tilde(&path)))
}

/// `rel` inside `root`; refuses anything that climbs out of it.
fn inside(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = Path::new(rel.trim_start_matches('/'));
    if rel.components().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)) {
        return Err("路径不在项目目录内".into());
    }
    Ok(root.join(rel))
}

pub fn list(root: &Path, rel: &str) -> Result<Vec<LocalEntry>, String> {
    let dir = inside(root, rel)?;
    let read = std::fs::read_dir(&dir).map_err(|error| format!("无法读取 {}：{error}", dir.display()))?;
    let base = rel.trim_matches('/');
    let mut entries: Vec<LocalEntry> = read.flatten().take(ENTRY_LIMIT).filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let link = entry.file_type().ok()?.is_symlink();
        // A link shows as what it points to; a broken one as a file.
        let meta = std::fs::metadata(entry.path()).or_else(|_| entry.metadata()).ok()?;
        let dir = meta.is_dir();
        Some(LocalEntry {
            rel: if base.is_empty() { name.clone() } else { format!("{base}/{name}") },
            path: entry.path().to_string_lossy().into_owned(),
            size: (!dir).then(|| meta.len()),
            modified: meta.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map(|age| age.as_secs() as i64),
            name, dir, link,
        })
    }).collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

pub fn read_deploy(conn: &Connection, project_id: &str) -> Result<Option<Deploy>, String> {
    let saved: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = ?1", [key(project_id)], |row| row.get(0))
        .optional().map_err(|error| error.to_string())?;
    Ok(saved.and_then(|text| serde_json::from_str(&text).ok()))
}

pub fn write_deploy(conn: &Connection, project_id: &str, deploy: Option<&Deploy>) -> Result<(), String> {
    match deploy {
        None => conn.execute("DELETE FROM settings WHERE key = ?1", [key(project_id)]).map(|_| ()),
        Some(deploy) => {
            if deploy.host_id.trim().is_empty() || deploy.remote_dir.trim().is_empty() {
                return Err("请选择服务器并填写目录".into());
            }
            let text = serde_json::to_string(deploy).map_err(|error| error.to_string())?;
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = CURRENT_TIMESTAMP",
                params![key(project_id), text],
            ).map(|_| ())
        }
    }.map_err(|error| format!("保存上传配置失败：{error}"))
}

#[tauri::command]
pub async fn project_files_list(project_id: String, rel: String) -> Result<Vec<LocalEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = project_root(&crate::open_project_db()?, &project_id)?;
        list(&root, &rel)
    }).await.map_err(|error| format!("读取项目文件失败：{error}"))?
}

#[tauri::command]
pub fn project_deploy_get(project_id: String) -> Result<Option<Deploy>, String> {
    read_deploy(&crate::open_project_db()?, &project_id)
}

#[tauri::command]
pub fn project_deploy_set(project_id: String, deploy: Option<Deploy>) -> Result<(), String> {
    let conn = crate::open_project_db()?;
    project_root(&conn, &project_id)?;
    write_deploy(&conn, &project_id, deploy.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_first_and_stays_inside_the_project() {
        let root = std::env::temp_dir().join(format!("bento-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/lib")).unwrap();
        std::fs::write(root.join("b.txt"), "hi").unwrap();
        std::fs::write(root.join("A.md"), "x").unwrap();
        let top = list(&root, "").unwrap();
        assert_eq!(top.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["src", "A.md", "b.txt"]);
        assert_eq!(top[2].size, Some(2));
        assert_eq!(list(&root, "src").unwrap()[0].rel, "src/lib");
        assert!(list(&root, "../").is_err());
        assert!(list(&root, "src/../../etc").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deploy_round_trips_in_settings() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT DEFAULT CURRENT_TIMESTAMP)").unwrap();
        assert_eq!(read_deploy(&conn, "p").unwrap(), None);
        let deploy = Deploy { host_id: "h".into(), remote_dir: "/srv/app".into(), sudo: true, overwrite: false };
        write_deploy(&conn, "p", Some(&deploy)).unwrap();
        assert_eq!(read_deploy(&conn, "p").unwrap(), Some(deploy));
        assert!(write_deploy(&conn, "p", Some(&Deploy { host_id: "h".into(), remote_dir: " ".into(), sudo: false, overwrite: false })).is_err());
        write_deploy(&conn, "p", None).unwrap();
        assert_eq!(read_deploy(&conn, "p").unwrap(), None);
    }
}
