//! Windows app identity for the media flyout / taskbar.
//!
//! Windows labels a media session in the SMTC flyout by resolving the playing
//! process's AppUserModelID (AUMID) to a Start Menu shortcut carrying the same
//! `System.AppUserModel.ID`. An unpackaged Win32 app with no explicit AUMID
//! and no matching shortcut is shown as "Unknown app". Synthism therefore
//! claims a stable AUMID before any window is created and keeps a matching
//! per-user Start Menu shortcut (plus any existing Desktop shortcut) pointing
//! at the running executable.

/// Stable AppUserModelID shared by the app, its shortcuts, and the installer.
pub const APP_USER_MODEL_ID: &str = "Synthism.Music.Player";
pub const APP_DISPLAY_NAME: &str = "Synthism";

/// Claims the process identity and makes sure the Start Menu shortcut exists.
/// Safe to call more than once and on every platform.
pub fn init() {
    #[cfg(windows)]
    imp::init();
}

/// Handles `synthism.exe --register-identity`, used by the installer to stamp
/// the AUMID onto newly created shortcuts without opening a window.
pub fn is_register_identity_arg(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--register-identity")
}

#[cfg(windows)]
mod imp {
    use super::APP_USER_MODEL_ID;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows::core::{Interface, BSTR, GUID, HSTRING, PCWSTR, PROPVARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
    use windows::Win32::UI::Shell::{
        IShellLinkW, SetCurrentProcessExplicitAppUserModelID, SHChangeNotify, SHCNE_CREATE,
        SHCNE_UPDATEITEM, SHCNF_PATHW,
    };

    /// `CLSID_ShellLink` = `{00021401-0000-0000-C000-000000000046}`.
    const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);

    /// `PKEY_AppUserModel_ID` = `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5`.
    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };
    /// `SLGP_RAWPATH`: the path exactly as stored in the shortcut.
    const SLGP_RAWPATH: u32 = 4;

    pub fn init() {
        if let Err(err) = set_process_app_id() {
            eprintln!("could not set Synthism AppUserModelID: {err}");
        }

        let Some(exe) = std::env::current_exe().ok() else {
            return;
        };
        if let Some(programs) = start_menu_programs_dir() {
            let _ = ensure_shortcut(&programs.join("Synthism.lnk"), &exe, true);
        }
        if let Some(desktop) = desktop_dir() {
            // Only stamp a Desktop shortcut the installer already created for
            // this executable; never create one from inside the app.
            let _ = ensure_shortcut(&desktop.join("Synthism.lnk"), &exe, false);
        }
    }

    fn set_process_app_id() -> windows::core::Result<()> {
        let app_id = HSTRING::from(APP_USER_MODEL_ID);
        // SAFETY: `app_id` is a valid, NUL-terminated wide string for the call.
        unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_id.as_ptr())) }
    }

    fn start_menu_programs_dir() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(PathBuf::from).map(|appdata| {
            appdata
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    }

    fn desktop_dir() -> Option<PathBuf> {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|profile| profile.join("Desktop"))
    }

    pub(super) struct ComGuard {
        uninit: bool,
    }

    impl ComGuard {
        pub(super) fn new() -> Self {
            // SAFETY: initializing COM on the calling thread; if the thread
            // already initialized it with another mode, keep using that one.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            Self {
                uninit: hr.is_ok(),
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.uninit {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Makes sure `lnk_path` points at `exe` and carries Synthism's AUMID.
    /// Returns `true` when the shortcut is ready. An existing shortcut that
    /// already has the right AUMID is left completely untouched; one that
    /// points at another executable is never hijacked.
    fn ensure_shortcut(lnk_path: &Path, exe: &Path, create_if_missing: bool) -> bool {
        let _com = ComGuard::new();
        let exists = lnk_path.exists();

        if exists {
            match read_shortcut(lnk_path) {
                Ok((aumid, target)) => {
                    if aumid == APP_USER_MODEL_ID {
                        return true;
                    }
                    let points_here = target
                        .as_deref()
                        .map(|target| same_path(target, exe))
                        .unwrap_or(false);
                    if !points_here {
                        return false;
                    }
                }
                Err(_) => {
                    // Unreadable/corrupt shortcut: only replace it when it is
                    // our own Start Menu entry.
                    if !create_if_missing {
                        return false;
                    }
                }
            }
        } else if !create_if_missing {
            return false;
        }

        match write_shortcut(lnk_path, exe) {
            Ok(()) => {
                notify_shell(lnk_path, exists);
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn read_shortcut(
        lnk_path: &Path,
    ) -> windows::core::Result<(String, Option<String>)> {
        // SAFETY: plain COM object creation on the initialized thread.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER)?;
            let persist: IPersistFile = link.cast()?;
            persist.Load(&HSTRING::from(lnk_path.as_os_str()), STGM_READ)?;

            let store: IPropertyStore = link.cast()?;
            let aumid = store
                .GetValue(&PKEY_APP_USER_MODEL_ID)
                .ok()
                .and_then(|value| BSTR::try_from(&value).ok())
                .map(|value| value.to_string())
                .unwrap_or_default();

            let mut buf = [0u16; 1024];
            let target = link
                .GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH)
                .ok()
                .map(|_| {
                    let len = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
                    String::from_utf16_lossy(&buf[..len])
                })
                .filter(|path| !path.is_empty());
            Ok((aumid, target))
        }
    }

    pub(super) fn write_shortcut(lnk_path: &Path, exe: &Path) -> windows::core::Result<()> {
        if let Some(parent) = lnk_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let work_dir = exe.parent().unwrap_or_else(|| Path::new(""));
        let exe_h = HSTRING::from(exe.as_os_str());
        let dir_h = HSTRING::from(work_dir.as_os_str());
        let lnk_h = HSTRING::from(lnk_path.as_os_str());
        let desc_h = HSTRING::from("Synthism Music Player");

        // SAFETY: all COM objects are created and released on this thread;
        // every HSTRING/PROPVARIANT outlives the call that borrows it.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&exe_h)?;
            link.SetWorkingDirectory(&dir_h)?;
            link.SetDescription(&desc_h)?;
            link.SetIconLocation(&exe_h, 0)?;

            let store: IPropertyStore = link.cast()?;
            let value = PROPVARIANT::from(APP_USER_MODEL_ID);
            store.SetValue(&PKEY_APP_USER_MODEL_ID, &value)?;
            store.Commit()?;

            let persist: IPersistFile = link.cast()?;
            persist.Save(&lnk_h, true)?;
        }
        Ok(())
    }

    fn notify_shell(lnk_path: &Path, existed: bool) {
        let wide: Vec<u16> = lnk_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let event = if existed { SHCNE_UPDATEITEM } else { SHCNE_CREATE };
        // SAFETY: `wide` is NUL-terminated and lives for the call; SHCNF_PATHW
        // tells the shell the item is a path string.
        unsafe {
            SHChangeNotify(
                event,
                SHCNF_PATHW,
                Some(wide.as_ptr() as *const std::ffi::c_void),
                None,
            );
        }
    }

    fn same_path(left: &str, right: &Path) -> bool {
        let left = normalize_path(Path::new(left));
        let right = normalize_path(right);
        !left.is_empty() && left == right
    }

    fn normalize_path(path: &Path) -> String {
        let text = path.to_string_lossy().replace('/', "\\");
        let text = text
            .strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .trim_end_matches('\\')
            .to_string();
        text.to_lowercase()
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn init() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::path::PathBuf;

    #[test]
    fn recognizes_register_identity_flag() {
        assert!(is_register_identity_arg(&["--register-identity".into()]));
        assert!(!is_register_identity_arg(&[
            "C:\\music\\library.db".into(),
            "--other".into()
        ]));
        assert!(!is_register_identity_arg(&[]));
    }

    #[cfg(windows)]
    #[test]
    fn writes_and_reads_shortcut_with_app_id() {
        let dir = tempfile::tempdir().unwrap();
        let exe = PathBuf::from(r"C:\Program Files\Synthism\synthism.exe");
        let lnk = dir.path().join("Synthism Test.lnk");
        let _com = imp::ComGuard::new();
        imp::write_shortcut(&lnk, &exe).unwrap();
        let (aumid, target) = imp::read_shortcut(&lnk).unwrap();
        assert_eq!(aumid, APP_USER_MODEL_ID);
        assert_eq!(target.as_deref(), Some(exe.to_string_lossy().as_ref()));
    }
}
