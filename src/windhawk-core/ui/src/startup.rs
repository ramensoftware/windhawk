//! The run-at-startup shortcut: `Windhawk.lnk` in the current user's Startup
//! folder, which Windows runs at sign-in. The shortcut is read and written
//! through the shell's `IShellLinkW`, in a COM apartment each operation enters
//! on the calling thread.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Startup, IShellLinkW, KF_FLAG_CREATE, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    ShellLink,
};
use windows::core::{HSTRING, Interface};

use crate::com::ComApartment;

/// The shortcut's file name in the Startup folder.
const SHORTCUT_NAME: &str = "Windhawk.lnk";

/// The longest path Windows takes, in UTF-16 units: the buffer a stored target
/// is read into.
const PATH_BUFFER_LEN: usize = 32768;

/// What is in the shortcut's place in the Startup folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InPlace {
    /// A shortcut, and the file it runs: an empty path for one that runs
    /// something that is not a file.
    Shortcut(PathBuf),
    /// A file that does not load as a shortcut, and why.
    Unreadable(String),
}

/// The run-at-startup shortcut the handlers reach through
/// [`BridgeCtx`](crate::ipc::bridge::BridgeCtx). Injected as a trait so the
/// handlers are headless-testable (a fake keeps the target in memory); the
/// production [`ShellStartupShortcut`] works on the real file. `Send + Sync` so
/// the context that holds it can cross to the `wh_ipc` worker thread.
pub trait StartupShortcut: Send + Sync {
    /// What is in the shortcut's place, or `None` when nothing is.
    fn read(&self) -> Result<Option<InPlace>, String>;
    /// Write the shortcut over whatever is there: `target` run with
    /// `arguments`, in the folder that holds `target`.
    fn create(&self, target: &Path, arguments: &str) -> Result<(), String>;
    /// Delete the shortcut. One that is not there is no error.
    fn delete(&self) -> Result<(), String>;
}

/// The production shortcut, in the Startup folder of the account this process
/// runs as.
pub struct ShellStartupShortcut;

impl StartupShortcut for ShellStartupShortcut {
    fn read(&self) -> Result<Option<InPlace>, String> {
        with_com(|| {
            let link = shortcut_path(false)?;
            let in_link = |e| format!("{}: {e}", link.display());
            match link.try_exists() {
                Ok(true) => match read_shortcut(&link).map_err(in_link)? {
                    InPlace::Unreadable(e) => Ok(Some(InPlace::Unreadable(in_link(e)))),
                    shortcut => Ok(Some(shortcut)),
                },
                Ok(false) => Ok(None),
                Err(e) => Err(in_link(e.to_string())),
            }
        })
    }

    fn create(&self, target: &Path, arguments: &str) -> Result<(), String> {
        with_com(|| {
            let link = shortcut_path(true)?;
            write_shortcut(&link, target, arguments).map_err(|e| format!("{}: {e}", link.display()))
        })
    }

    fn delete(&self) -> Result<(), String> {
        with_com(|| {
            let link = shortcut_path(false)?;
            match std::fs::remove_file(&link) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(format!("{}: {e}", link.display()))
                }
                _ => Ok(()),
            }
        })
    }
}

/// Whether two paths name the same file as Windows compares names: with case
/// ignored, once each is made absolute (which also resolves `.` and `..` and
/// the separators).
pub fn same_path(a: &Path, b: &Path) -> bool {
    fn key(path: &Path) -> String {
        std::path::absolute(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .to_lowercase()
    }
    key(a) == key(b)
}

/// Run `body` inside a COM apartment entered on this thread.
fn with_com<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let Some(_com) = ComApartment::enter() else {
        return Err("COM initialization failed".to_owned());
    };
    body()
}

/// The shortcut's path in the Startup folder. `create` creates the folder
/// first when it is missing, for a shortcut about to be written there; without
/// it, a missing folder is named all the same, as one that holds no shortcut.
fn shortcut_path(create: bool) -> Result<PathBuf, String> {
    let flags = if create {
        KF_FLAG_CREATE
    } else {
        KF_FLAG_DONT_VERIFY
    };
    // SAFETY: on success SHGetKnownFolderPath hands back a NUL-terminated
    // CoTaskMem string, which is copied out here and freed right after.
    let folder = unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Startup, flags, None)
            .map_err(|e| format!("SHGetKnownFolderPath: {e}"))?;
        let folder = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0 as *const c_void));
        folder
    };
    Ok(PathBuf::from(folder).join(SHORTCUT_NAME))
}

/// A new, empty shell link object.
fn new_shell_link() -> Result<IShellLinkW, String> {
    // SAFETY: CoCreateInstance of the shell's in-process link class, inside the
    // apartment the caller entered.
    unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("CoCreateInstance: {e}"))
}

/// What the file at `link` is: a shortcut, with the target it stores, or a file
/// that does not load as one.
fn read_shortcut(link: &Path) -> Result<InPlace, String> {
    let shell_link = new_shell_link()?;
    let file: IPersistFile = shell_link
        .cast()
        .map_err(|e| format!("IPersistFile: {e}"))?;
    let mut buffer = vec![0u16; PATH_BUFFER_LEN];
    // SAFETY: COM calls on the live link object created above. The file name
    // outlives `Load`; `buffer` outlives the `GetPath` that writes into it, and
    // the null find-data pointer asks for none.
    unsafe {
        if let Err(e) = file.Load(&HSTRING::from(link.as_os_str()), STGM_READ) {
            return Ok(InPlace::Unreadable(format!("Load: {e}")));
        }
        shell_link
            .GetPath(&mut buffer, std::ptr::null_mut(), 0)
            .map_err(|e| format!("GetPath: {e}"))?;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(InPlace::Shortcut(PathBuf::from(OsString::from_wide(
        &buffer[..len],
    ))))
}

/// Write a shortcut file at `link` that runs `target` with `arguments`, in the
/// folder that holds `target`.
fn write_shortcut(link: &Path, target: &Path, arguments: &str) -> Result<(), String> {
    let shell_link = new_shell_link()?;
    // SAFETY: COM calls on the live link object created above, each handed a
    // string that outlives the call.
    unsafe {
        shell_link
            .SetPath(&HSTRING::from(target.as_os_str()))
            .map_err(|e| format!("SetPath: {e}"))?;
        shell_link
            .SetArguments(&HSTRING::from(arguments))
            .map_err(|e| format!("SetArguments: {e}"))?;
        if let Some(folder) = target.parent() {
            shell_link
                .SetWorkingDirectory(&HSTRING::from(folder.as_os_str()))
                .map_err(|e| format!("SetWorkingDirectory: {e}"))?;
        }
    }
    let file: IPersistFile = shell_link
        .cast()
        .map_err(|e| format!("IPersistFile: {e}"))?;
    // SAFETY: a COM call on the live persist interface of the link, handed a
    // file name that outlives the call.
    unsafe { file.Save(&HSTRING::from(link.as_os_str()), true) }.map_err(|e| format!("Save: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_shortcut_reads_back_its_target() {
        let temp = tempfile::TempDir::new().unwrap();
        let link = temp.path().join(SHORTCUT_NAME);
        // The target need not exist: a moved portable copy leaves a shortcut to
        // a file that is gone, and it still reads as that file.
        let target = temp.path().join("Windhawk").join("windhawk.exe");

        with_com(|| write_shortcut(&link, &target, "-tray-only")).unwrap();

        assert_eq!(
            with_com(|| read_shortcut(&link)).unwrap(),
            InPlace::Shortcut(target)
        );
    }

    #[test]
    fn a_file_that_is_no_shortcut_reads_as_unreadable() {
        let temp = tempfile::TempDir::new().unwrap();
        let link = temp.path().join(SHORTCUT_NAME);
        std::fs::write(&link, b"not a shortcut").unwrap();

        let found = with_com(|| read_shortcut(&link)).unwrap();
        assert!(
            matches!(&found, InPlace::Unreadable(e) if e.starts_with("Load: ")),
            "{found:?}"
        );
    }

    #[test]
    fn paths_compare_as_windows_names_do() {
        let exe = Path::new(r"C:\Tools\Windhawk\windhawk.exe");
        assert!(same_path(exe, Path::new(r"c:\tools\WINDHAWK\Windhawk.exe")));
        assert!(same_path(
            exe,
            Path::new(r"C:\Tools\Other\..\Windhawk\windhawk.exe")
        ));
        assert!(same_path(exe, Path::new("C:/Tools/Windhawk/windhawk.exe")));
        assert!(!same_path(
            exe,
            Path::new(r"D:\Tools\Windhawk\windhawk.exe")
        ));
        assert!(!same_path(exe, Path::new("")));
    }
}
