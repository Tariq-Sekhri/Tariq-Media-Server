//! Directory mounts and the Windows folder picker.
use super::*;

pub(crate) fn display_absolute_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned()
    }
}

pub(crate) fn comparable_path(path: &Path) -> String {
    display_absolute_path(path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub(crate) fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = comparable_path(left);
    let right = comparable_path(right);
    left == right
        || left
            .strip_prefix(&right)
            .is_some_and(|rest| rest.starts_with('\\'))
        || right
            .strip_prefix(&left)
            .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(windows)]
pub(crate) fn create_directory_mount(source: &Path, mount_path: &Path) -> std::io::Result<()> {
    junction::create(source, mount_path)
}

#[cfg(not(windows))]
pub(crate) fn create_directory_mount(source: &Path, mount_path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, mount_path)
}

#[cfg(windows)]
pub(crate) fn remove_directory_mount(mount_path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(mount_path).is_err() {
        return Ok(());
    }
    if !junction::exists(mount_path)? {
        return Err(std::io::Error::other(
            "the managed mount path is no longer an NTFS junction",
        ));
    }
    junction::delete(mount_path)?;
    std::fs::remove_dir(mount_path)
}

#[cfg(not(windows))]
pub(crate) fn remove_directory_mount(mount_path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(mount_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::remove_file(mount_path),
        Ok(_) => Err(std::io::Error::other(
            "the managed mount path is no longer a symbolic link",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn create_picker_parent_window() -> windows_sys::Win32::Foundation::HWND {
    use std::sync::Once;
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            BringWindowToTop, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
            RegisterClassW, SW_SHOW, SetForegroundWindow, ShowWindow, WNDCLASSW, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_POPUP,
        },
    };

    static CLASS_NAME: [u16; 10] = [
        b'T' as u16,
        b'm' as u16,
        b's' as u16,
        b'P' as u16,
        b'i' as u16,
        b'c' as u16,
        b'k' as u16,
        b'e' as u16,
        b'r' as u16,
        0,
    ];
    static REGISTER_CLASS: Once = Once::new();

    unsafe {
        REGISTER_CLASS.call_once(|| {
            let wnd_class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: CLASS_NAME.as_ptr(),
            };
            RegisterClassW(&wnd_class);
        });

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS_NAME.as_ptr(),
            CLASS_NAME.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        BringWindowToTop(hwnd);
        hwnd
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn destroy_picker_parent_window(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
    if !hwnd.is_null() {
        unsafe {
            DestroyWindow(hwnd);
        }
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn pick_folder_on_windows() -> Option<PathBuf> {
    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
        Win32WindowHandle, WindowHandle,
    };
    use std::num::NonZeroIsize;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };

    struct WindowParent(windows_sys::Win32::Foundation::HWND);

    impl HasWindowHandle for WindowParent {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let hwnd = NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?;
            let handle = Win32WindowHandle::new(hwnd);
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
        }
    }

    impl HasDisplayHandle for WindowParent {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }

    let owned_parent = create_picker_parent_window();
    let use_owned = !owned_parent.is_null();
    let parent_hwnd = if use_owned {
        owned_parent
    } else {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        unsafe { GetForegroundWindow() }
    };
    if parent_hwnd.is_null() {
        return None;
    }
    let parent = WindowParent(parent_hwnd);
    unsafe {
        let com_result = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let com_started = com_result == 0;
        let picked = rfd::FileDialog::new()
            .set_title("Choose a folder for TMS")
            .set_parent(&parent)
            .pick_folder();
        if com_started {
            CoUninitialize();
        }
        if use_owned {
            destroy_picker_parent_window(owned_parent);
        }
        picked
    }
}

/// TMS normally starts at boot as SYSTEM (Session 0), where a native dialog is
/// invisible. Queue a request for the per-user broker running on the interactive
/// desktop, then read its one-time result file.
#[cfg(windows)]
pub(crate) fn pick_library_folder_on_windows() -> Option<PathBuf> {
    use std::time::Duration;

    let request_id = uuid::Uuid::new_v4();
    let temp = PathBuf::from(r"C:\Users\Public\Documents\TMS Folder Picker");
    if std::fs::create_dir_all(&temp).is_err() {
        return None;
    }
    let ready = temp.join("broker.ready");
    let broker_is_ready = std::fs::metadata(&ready)
        .and_then(|metadata| metadata.modified())
        .and_then(|modified| modified.elapsed().map_err(std::io::Error::other))
        .is_ok_and(|elapsed| elapsed < Duration::from_secs(15));
    if !broker_is_ready {
        tracing::warn!("Interactive Windows folder picker broker is not running");
        return None;
    }
    // The broker runs its own copy of the picker. This shared folder is
    // writable by other accounts, so a request must never contain code.
    let request = temp.join(format!("tms-folder-picker-{request_id}.request"));
    let result = temp.join(format!("tms-folder-picker-{request_id}.txt"));
    let error = temp.join(format!("tms-folder-picker-{request_id}.txt.error"));
    if std::fs::write(&request, b"").is_err() {
        return None;
    }
    tracing::info!(request_id = %request_id, "Queued interactive Windows folder picker");
    for _ in 0..1_200 {
        if let Ok(value) = std::fs::read_to_string(&result) {
            let _ = std::fs::remove_file(&result);
            let _ = std::fs::remove_file(&request);
            let value = value.trim_start_matches('\u{feff}').trim();
            let selected = (!value.is_empty()).then(|| PathBuf::from(value));
            tracing::info!(request_id = %request_id, selected = selected.is_some(), "Interactive Windows folder picker completed");
            return selected;
        }
        if let Ok(message) = std::fs::read_to_string(&error) {
            let _ = std::fs::remove_file(&error);
            let _ = std::fs::remove_file(&request);
            tracing::warn!(request_id = %request_id, error = %message.trim(), "Interactive Windows folder picker failed");
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::fs::remove_file(&request);
    tracing::warn!(request_id = %request_id, "Interactive Windows folder picker timed out");
    None
}

#[cfg(windows)]
pub(crate) fn available_filesystem_roots() -> Vec<FolderBrowserEntry> {
    (b'A'..=b'Z')
        .filter_map(|letter| {
            let path = PathBuf::from(format!("{}:\\", letter as char));
            path.is_dir().then(|| FolderBrowserEntry {
                name: format!("{}: drive", letter as char),
                path: display_absolute_path(&path),
            })
        })
        .collect()
}

#[cfg(not(windows))]
pub(crate) fn available_filesystem_roots() -> Vec<FolderBrowserEntry> {
    vec![FolderBrowserEntry {
        name: "Filesystem".to_owned(),
        path: "/".to_owned(),
    }]
}
