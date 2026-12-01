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

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[serde(rename_all = "camelCase")]
pub(crate) enum PermissionStatus {
    Granted,
    Denied,
    Unknown,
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
    crate::quit::request_restart(&app);
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Permission, PermissionStatus, PermissionsStatus};
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
    use std::{
        ffi::{c_long, c_void},
        fs::{self, File},
        io::{self, ErrorKind},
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

    // AEDataModel.h uses #pragma pack(push, 2), including on 64-bit macOS.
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

    fn read_status<T>(result: io::Result<T>) -> PermissionStatus {
        match result {
            Ok(_) => PermissionStatus::Granted,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => PermissionStatus::Denied,
            Err(_) => PermissionStatus::Unknown,
        }
    }

    fn full_disk_access_status() -> PermissionStatus {
        let Some(home) = dirs::home_dir() else {
            return PermissionStatus::Unknown;
        };
        read_status(File::open(
            home.join("Library/Application Support/com.apple.TCC/TCC.db"),
        ))
    }

    fn screen_capture_status(ask_user: bool) -> PermissionStatus {
        // Resolve the macOS 10.15 APIs lazily to preserve the deployment target on Intel.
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
        // AECreateDesc copies the bundle ID bytes and initializes the descriptor on success.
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

    fn automation_status(ask_user: bool) -> Result<PermissionStatus, String> {
        // AEDeterminePermissionToAutomateTarget is available from macOS 10.14.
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
        let mut result = check_system_events(determine, ask_user)?;
        if ask_user && result == PROC_NOT_FOUND {
            // The API needs a running target. Launch it only for an explicit request.
            open(&["-g", "-j", "-b", SYSTEM_EVENTS])?;
            for _ in 0..20 {
                result = check_system_events(determine, true)?;
                if result != PROC_NOT_FOUND {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        match result {
            0 => Ok(PermissionStatus::Granted),
            EVENT_NOT_PERMITTED | EVENT_REQUIRES_CONSENT => Ok(PermissionStatus::Denied),
            PROC_NOT_FOUND if ask_user => Err("System Events 尚未启动，请重新请求授权。".into()),
            _ if ask_user => Err(format!("无法请求自动化权限（{result}）")),
            _ => Ok(PermissionStatus::Unknown),
        }
    }

    fn request_folder(path: Option<std::path::PathBuf>) -> PermissionStatus {
        // Reading a protected folder may prompt, so this runs only on explicit request.
        path.map_or(PermissionStatus::Unknown, |path| {
            read_status(fs::read_dir(path))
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
            automation: automation_status(false).unwrap_or(PermissionStatus::Unknown),
        }
    }

    pub(super) fn request(permission: Permission) -> Result<PermissionStatus, String> {
        match permission {
            Permission::FullDiskAccess => Err("请在系统设置中开启完全磁盘访问。".into()),
            Permission::ScreenCapture => Ok(screen_capture_status(true)),
            Permission::Accessibility => Ok(request_accessibility()),
            Permission::Automation => automation_status(true),
            Permission::Desktop => Ok(request_folder(dirs::desktop_dir())),
            Permission::Documents => Ok(request_folder(dirs::document_dir())),
            Permission::Downloads => Ok(request_folder(dirs::download_dir())),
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
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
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
}
