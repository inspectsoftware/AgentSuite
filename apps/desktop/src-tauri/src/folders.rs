//! Folders for Settings' "Watched folders": the shell's folder picker, and the check a folder
//! passes before it goes into `[watcher] folders`.

use std::path::{Path, PathBuf};

use crate::daemon::Failure;

/// `path` as it goes into config.toml: absolute, an existing folder, outside the data folder
/// `home` (the daemon watches its workspaces already, and its own writes there would echo
/// back as inbox items). Returns the folder's full path, without the `\\?\` prefix.
pub fn check(path: &str, home: &Path) -> Result<String, Failure> {
    let raw = path.trim().trim_matches('"');
    let p = Path::new(raw);
    if raw.is_empty() || !p.is_absolute() {
        return Err(Failure::new(format!("'{raw}' is not a full path"), "use a full path such as C:\\Users\\you\\Downloads, or pick the folder with Browse"));
    }
    let real = p.canonicalize().map_err(|e| Failure::new(format!("cannot open {raw}: {e}"), "check the folder exists, or pick it with Browse"))?;
    if !real.is_dir() {
        return Err(Failure::new(format!("{raw} is a file, not a folder"), "pick the folder that holds it"));
    }
    if let Ok(h) = home.canonicalize()
        && (real.starts_with(&h) || h.starts_with(&real))
    {
        return Err(Failure::new(
            format!("{raw} holds or is inside the AgentSuite data folder {}", home.display()),
            "pick a folder outside the data folder; the project workspaces are watched already",
        ));
    }
    Ok(plain(real))
}

/// A canonical Windows path without its verbatim prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\s\x` → `\\s\x`).
fn plain(p: PathBuf) -> String {
    let s = p.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
    }
}

/// Asks the human for a folder with the shell's dialog, owned by window `owner`: `Some(path)`,
/// or `None` when they cancel. Runs on its own thread (COM, single-threaded apartment).
#[cfg(windows)]
pub fn pick(owner: Option<isize>) -> Result<Option<String>, Failure> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    let fail = |e: windows::core::Error| Failure::new(format!("the folder picker failed: {e}"), "type the folder's full path instead");
    // SAFETY: plain COM calls on this thread, which initializes COM first and balances it; the
    // returned path is copied before CoTaskMemFree frees it.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows::core::Result<Option<String>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            if let Err(e) = dialog.Show(owner.map(|h| HWND(h as _))) {
                return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(None) } else { Err(e) };
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path.ok())
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        picked.map_err(fail)
    }
}

#[cfg(not(windows))]
pub fn pick(_owner: Option<isize>) -> Result<Option<String>, Failure> {
    Err(Failure::new("the folder picker is only built for Windows", "type the folder's full path instead"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_existing_folders_outside_the_data_folder() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let ok = check(&format!("  \"{}\" ", other.path().display()), home.path()).unwrap();
        assert!(!ok.starts_with(r"\\?\"), "{ok}");
        assert_eq!(Path::new(&ok).canonicalize().unwrap(), other.path().canonicalize().unwrap());
        assert!(check("relative\\dir", home.path()).unwrap_err().fix.unwrap().contains("full path"));
        assert!(check("", home.path()).is_err());
        assert!(check(&file.display().to_string(), home.path()).unwrap_err().error.contains("is a file"));
        assert!(check(&other.path().join("missing").display().to_string(), home.path()).unwrap_err().error.contains("cannot open"));
        let inside = home.path().join("workspaces");
        std::fs::create_dir(&inside).unwrap();
        assert!(check(&inside.display().to_string(), home.path()).unwrap_err().error.contains("data folder"));
        assert!(check(&home.path().display().to_string(), home.path()).is_err());
    }

    #[test]
    fn verbatim_prefixes_are_dropped() {
        assert_eq!(plain(PathBuf::from(r"\\?\C:\Users\me")), r"C:\Users\me");
        assert_eq!(plain(PathBuf::from(r"\\?\UNC\server\share")), r"\\server\share");
        assert_eq!(plain(PathBuf::from("/home/me")), "/home/me");
    }
}
