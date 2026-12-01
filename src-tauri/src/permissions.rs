use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Permission {
    FullDiskAccess,
    Desktop,
    Documents,
    Downloads,
    ScreenCapture,
    Accessibility,
    Automation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[serde(rename_all = "camelCase")]
pub(crate) enum PermissionStatus {
    Granted,
    Denied,
    Unknown,
    Unavailable,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionsStatus {
    full_disk_access: PermissionStatus,
    desktop: PermissionStatus,
    documents: PermissionStatus,
    downloads: PermissionStatus,
    screen_capture: PermissionStatus,
    accessibility: PermissionStatus,
    automation: PermissionStatus,
}

#[tauri::command]
pub(crate) async fn permissions_status() -> Result<PermissionsStatus, String> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(macos::status)
            .await
            .map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    Err("unsupported".into())
}

#[tauri::command]
pub(crate) async fn permission_request(permission: Permission) -> Result<PermissionStatus, String> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || macos::request(permission))
            .await
            .map_err(|error| error.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = permission;
        Err("unsupported".into())
    }
}

#[tauri::command]
pub(crate) async fn permission_recheck(permission: Permission) -> Result<PermissionStatus, String> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || macos::recheck(permission))
            .await
            .map_err(|error| error.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = permission;
        Err("unsupported".into())
    }
}

#[tauri::command]
pub(crate) async fn permission_open_settings(permission: Permission) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || macos::open_settings(permission))
            .await
            .map_err(|error| error.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = permission;
        Err("unsupported".into())
    }
}

#[tauri::command]
pub(crate) fn permissions_restart(app: tauri::AppHandle) {
    crate::quit::request_restart(&app, true);
}

const RESTART_RECHECK_FILE: &str = "permissions-restart-recheck";

fn restart_recheck_path(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    use tauri::Manager;
    app.path().app_data_dir().ok().map(|dir| dir.join(RESTART_RECHECK_FILE))
}

/// 确认重启后写入一次性标记；写入失败只会失去重启后的结果提示。
pub(crate) fn mark_restart_recheck(app: &tauri::AppHandle) {
    let Some(path) = restart_recheck_path(app) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(error) = std::fs::write(&path, b"1") {
        eprintln!("Bento permissions: 无法记录重启复检：{error}");
    }
}

/// 读取重启复检标记。存在时显示主窗口，登录时启动的 Bento 也能看到复检结果。
/// 标记在用户确认看到结果后才清除，没看到结果就退出时下次启动仍会提示。
#[tauri::command]
pub(crate) fn permissions_restart_recheck_pending(app: tauri::AppHandle) -> bool {
    let pending = restart_recheck_path(&app).is_some_and(|path| path.is_file());
    if pending {
        crate::reopen_main_window(&app);
    }
    pending
}

/// 用户确认看到复检结果后清除标记。
#[tauri::command]
pub(crate) fn permissions_clear_restart_recheck(app: tauri::AppHandle) {
    if let Some(path) = restart_recheck_path(&app) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(any(target_os = "macos", test))]
fn read_access_status<T>(result: std::io::Result<T>) -> PermissionStatus {
    match result {
        Ok(_) => PermissionStatus::Granted,
        Err(error) if matches!(error.raw_os_error(), Some(libc::EPERM | libc::EACCES)) => {
            PermissionStatus::Denied
        }
        Err(_) => PermissionStatus::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn read_access_probe_classifies_success_and_os_access_denials() {
        assert_eq!(read_access_status(Ok(())), PermissionStatus::Granted);
        for code in [libc::EPERM, libc::EACCES] {
            assert_eq!(
                read_access_status::<()>(Err(Error::from_raw_os_error(code))),
                PermissionStatus::Denied
            );
        }
    }

    #[test]
    fn read_access_probe_distinguishes_missing_paths_and_other_errors() {
        for error in [
            Error::from_raw_os_error(libc::ENOENT),
            Error::from_raw_os_error(libc::ENOTDIR),
            Error::from_raw_os_error(libc::EIO),
            ErrorKind::PermissionDenied.into(),
        ] {
            assert_eq!(
                read_access_status::<()>(Err(error)),
                PermissionStatus::Unavailable
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{read_access_status, Permission, PermissionStatus, PermissionsStatus};
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
    use std::{
        ffi::{c_long, c_void},
        fs::{self, File},
        mem::{self, MaybeUninit},
        process::Command,
        thread,
        time::Duration,
    };

    const SYSTEM_EVENTS: &str = "com.apple.systemevents";
    const PROC_NOT_FOUND: i32 = -600;
    const EVENT_NOT_PERMITTED: i32 = -1743;
    const EVENT_REQUIRES_CONSENT: i32 = -1744;
    const TYPE_APPLICATION_BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
    const TYPE_WILD_CARD: u32 = u32::from_be_bytes(*b"****");

    // AEDataModel.h 在 64 位 macOS 上也使用 2 字节对齐。
    #[repr(C, packed(2))]
    struct AEDesc {
        descriptor_type: u32,
        data_handle: *mut c_void,
    }

    type DetermineAutomationPermission = unsafe extern "C" fn(*const AEDesc, u32, u32, u8) -> i32;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {}

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: &CFDictionary<CFString, CFBoolean>) -> u8;
        static kAXTrustedCheckOptionPrompt: &'static CFString;
    }

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn AECreateDesc(
            type_code: u32,
            data: *const c_void,
            size: c_long,
            result: *mut AEDesc,
        ) -> i16;
        fn AEDisposeDesc(descriptor: *mut AEDesc) -> i16;
    }

    impl From<bool> for PermissionStatus {
        fn from(granted: bool) -> Self {
            if granted {
                Self::Granted
            } else {
                Self::Denied
            }
        }
    }

    fn full_disk_access_status() -> PermissionStatus {
        let Some(home) = dirs::home_dir() else {
            return PermissionStatus::Unavailable;
        };
        read_access_status(File::open(
            home.join("Library/Application Support/com.apple.TCC/TCC.db"),
        ))
    }

    fn screen_capture_status(ask_user: bool) -> PermissionStatus {
        // 动态查找 macOS 10.15 的 API，以兼容 Intel 构建的部署目标。
        let name = if ask_user {
            c"CGRequestScreenCaptureAccess"
        } else {
            c"CGPreflightScreenCaptureAccess"
        };
        let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        if symbol.is_null() {
            return PermissionStatus::Unknown;
        }
        let check: unsafe extern "C" fn() -> bool = unsafe { mem::transmute(symbol) };
        PermissionStatus::from(unsafe { check() })
    }

    fn request_accessibility() -> PermissionStatus {
        let key = unsafe { kAXTrustedCheckOptionPrompt };
        let options = CFDictionary::from_slices(&[key], &[CFBoolean::new(true)]);
        PermissionStatus::from(unsafe { AXIsProcessTrustedWithOptions(&options) } != 0)
    }

    fn check_system_events(
        determine: DetermineAutomationPermission,
        ask_user: bool,
    ) -> Result<i32, String> {
        let mut target = MaybeUninit::<AEDesc>::uninit();
        // AECreateDesc 成功时会复制应用标识并初始化描述符。
        let result = unsafe {
            AECreateDesc(
                TYPE_APPLICATION_BUNDLE_ID,
                SYSTEM_EVENTS.as_ptr().cast(),
                SYSTEM_EVENTS.len() as c_long,
                target.as_mut_ptr(),
            )
        };
        if result != 0 {
            return Err(format!("无法定位 System Events（{result}）"));
        }
        let result = unsafe {
            determine(
                target.as_ptr(),
                TYPE_WILD_CARD,
                TYPE_WILD_CARD,
                u8::from(ask_user),
            )
        };
        unsafe { AEDisposeDesc(target.as_mut_ptr()) };
        Ok(result)
    }

    enum AutomationCheck {
        Passive,
        Recheck,
        Request,
    }

    fn automation_status(check: AutomationCheck) -> Result<PermissionStatus, String> {
        // AEDeterminePermissionToAutomateTarget 自 macOS 10.14 起可用。
        let symbol = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                c"AEDeterminePermissionToAutomateTarget".as_ptr(),
            )
        };
        if symbol.is_null() {
            return Ok(PermissionStatus::Unknown);
        }
        let determine: DetermineAutomationPermission = unsafe { mem::transmute(symbol) };
        probe_automation(
            check,
            |ask_user| check_system_events(determine, ask_user),
            || open(&["-g", "-j", "-b", SYSTEM_EVENTS]),
        )
    }

    const SYSTEM_EVENTS_LAUNCH_FAILED: &str =
        "无法启动 System Events，暂时无法检测自动化权限，请稍后重试。";

    fn probe_automation(
        check: AutomationCheck,
        mut probe: impl FnMut(bool) -> Result<i32, String>,
        launch: impl FnOnce() -> Result<(), String>,
    ) -> Result<PermissionStatus, String> {
        let ask_user = matches!(check, AutomationCheck::Request);
        let explicit = !matches!(check, AutomationCheck::Passive);
        let mut result = probe(ask_user)?;
        if explicit && result == PROC_NOT_FOUND {
            // 只有用户主动操作时才启动 System Events，复检始终不弹授权提示。
            launch().map_err(|error| {
                // 原始诊断只写日志，界面显示中文说明。
                eprintln!("Bento permissions: 启动 System Events 失败：{error}");
                SYSTEM_EVENTS_LAUNCH_FAILED.to_owned()
            })?;
            for _ in 0..20 {
                result = probe(ask_user)?;
                if result != PROC_NOT_FOUND {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        match result {
            0 => Ok(PermissionStatus::Granted),
            EVENT_NOT_PERMITTED | EVENT_REQUIRES_CONSENT => Ok(PermissionStatus::Denied),
            PROC_NOT_FOUND if explicit => Err("等待 System Events 启动超时。".into()),
            _ if explicit => Err(format!("无法检测 System Events 的自动化权限（{result}）")),
            _ => Ok(PermissionStatus::Unknown),
        }
    }

    fn probe_folder(path: Option<std::path::PathBuf>) -> PermissionStatus {
        // 读取受保护的文件夹可能弹出授权提示，仅在用户主动操作时读取。
        path.map_or(PermissionStatus::Unavailable, |path| {
            read_access_status(
                fs::read_dir(path).and_then(|mut entries| entries.next().transpose()),
            )
        })
    }

    pub(super) fn status() -> PermissionsStatus {
        let full_disk_access = full_disk_access_status();
        let folder_status = if full_disk_access == PermissionStatus::Granted {
            PermissionStatus::Granted
        } else {
            PermissionStatus::Unknown
        };
        PermissionsStatus {
            full_disk_access,
            desktop: folder_status,
            documents: folder_status,
            downloads: folder_status,
            screen_capture: screen_capture_status(false),
            accessibility: PermissionStatus::from(unsafe { AXIsProcessTrusted() } != 0),
            automation: automation_status(AutomationCheck::Passive)
                .unwrap_or(PermissionStatus::Unknown),
        }
    }

    pub(super) fn request(permission: Permission) -> Result<PermissionStatus, String> {
        match permission {
            Permission::FullDiskAccess => Err("请在系统设置中开启完全磁盘访问。".into()),
            Permission::ScreenCapture => Ok(screen_capture_status(true)),
            Permission::Accessibility => Ok(request_accessibility()),
            Permission::Automation => automation_status(AutomationCheck::Request),
            Permission::Desktop => Ok(probe_folder(dirs::desktop_dir())),
            Permission::Documents => Ok(probe_folder(dirs::document_dir())),
            Permission::Downloads => Ok(probe_folder(dirs::download_dir())),
        }
    }

    pub(super) fn recheck(permission: Permission) -> Result<PermissionStatus, String> {
        match permission {
            Permission::Automation => automation_status(AutomationCheck::Recheck),
            Permission::ScreenCapture => Ok(screen_capture_status(false)),
            Permission::Desktop | Permission::Documents | Permission::Downloads => {
                request(permission)
            }
            _ => Err("此权限通过系统权限状态复检。".into()),
        }
    }

    fn open(args: &[&str]) -> Result<(), String> {
        let output = Command::new("/usr/bin/open")
            .args(args)
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            if stderr.is_empty() {
                return Err(format!("/usr/bin/open 退出（{}）", output.status));
            }
            Err(stderr.to_owned())
        }
    }

    pub(super) fn open_settings(permission: Permission) -> Result<(), String> {
        let pane = match permission {
            Permission::FullDiskAccess => "Privacy_AllFiles",
            Permission::ScreenCapture => "Privacy_ScreenCapture",
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::Automation => "Privacy_Automation",
            Permission::Desktop | Permission::Documents | Permission::Downloads => {
                "Privacy_FilesAndFolders"
            }
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        open(&[&url])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn automation_recheck_launches_missing_target_and_probes_without_prompting() {
            let mut replies = [PROC_NOT_FOUND, 0].into_iter();
            let mut launches = 0;
            let result = probe_automation(
                AutomationCheck::Recheck,
                |ask_user| {
                    assert!(!ask_user);
                    Ok(replies.next().unwrap())
                },
                || {
                    launches += 1;
                    Ok(())
                },
            );
            assert_eq!(result, Ok(PermissionStatus::Granted));
            assert_eq!(launches, 1);
            assert_eq!(replies.next(), None);
        }

        #[test]
        fn automation_recheck_reports_launch_failure() {
            let result = probe_automation(
                AutomationCheck::Recheck,
                |ask_user| {
                    assert!(!ask_user);
                    Ok(PROC_NOT_FOUND)
                },
                || Err("LaunchServices 错误 -10814".into()),
            );
            assert_eq!(result, Err(SYSTEM_EVENTS_LAUNCH_FAILED.into()));
            assert!(!result.unwrap_err().contains("LaunchServices"));
        }

        #[test]
        fn passive_automation_check_never_launches_or_prompts() {
            let result = probe_automation(
                AutomationCheck::Passive,
                |ask_user| {
                    assert!(!ask_user);
                    Ok(PROC_NOT_FOUND)
                },
                || panic!("被动检测启动了 System Events"),
            );
            assert_eq!(result, Ok(PermissionStatus::Unknown));
        }
    }
}
