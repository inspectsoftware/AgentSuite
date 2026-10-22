//! Start the daemon at sign-in: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value
//! `AgentSuite` = `"<this exe>" --start-daemon`.

use std::path::Path;

use crate::daemon::Failure;

#[cfg(windows)]
const VALUE: &str = "AgentSuite";

/// The Run key, or `AGENTSUITE_RUN_KEY` (another HKCU subkey) so tests never touch the real one.
#[cfg(windows)]
fn key() -> String {
    std::env::var("AGENTSUITE_RUN_KEY").ok().filter(|k| !k.is_empty()).unwrap_or_else(|| r"Software\Microsoft\Windows\CurrentVersion\Run".to_owned())
}

/// What Windows runs at sign-in.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" --start-daemon", exe.display())
}

#[cfg(windows)]
fn fail(e: std::io::Error) -> Failure {
    Failure::new(format!("cannot change HKCU\\{}: {e}", key()), "check that your account may edit its own registry settings")
}

#[cfg(windows)]
pub fn get() -> Result<bool, Failure> {
    match winreg::HKCU.open_subkey(key()) {
        Ok(k) => Ok(k.get_value::<String, _>(VALUE).is_ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(fail(e)),
    }
}

#[cfg(windows)]
pub fn set(on: bool) -> Result<(), Failure> {
    let (k, _) = winreg::HKCU.create_subkey(key()).map_err(fail)?;
    if on {
        let exe = std::env::current_exe().map_err(fail)?;
        return k.set_value(VALUE, &command_line(&exe)).map_err(fail);
    }
    match k.delete_value(VALUE) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fail(e)),
        _ => Ok(()),
    }
}

#[cfg(not(windows))]
pub fn get() -> Result<bool, Failure> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn set(_on: bool) -> Result<(), Failure> {
    Err(Failure::new("starting with the system is only built for Windows", "start the daemon from your login scripts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_quotes_the_exe() {
        let exe = Path::new(r"C:\Users\A B\AppData\Local\Programs\AgentSuite\AgentSuite.exe");
        assert_eq!(command_line(exe), r#""C:\Users\A B\AppData\Local\Programs\AgentSuite\AgentSuite.exe" --start-daemon"#);
    }

    /// Round trip in a throwaway HKCU key (never the real Run key).
    #[cfg(windows)]
    #[test]
    fn set_get_round_trip() {
        let test_key = format!(r"Software\AgentSuiteTest-{}", std::process::id());
        // SAFETY: the only test that reads or writes this variable.
        unsafe { std::env::set_var("AGENTSUITE_RUN_KEY", &test_key) };
        assert!(!get().unwrap());
        set(true).unwrap();
        assert!(get().unwrap());
        let value: String = winreg::HKCU.open_subkey(&test_key).unwrap().get_value(VALUE).unwrap();
        assert!(value.ends_with("\" --start-daemon"), "{value}");
        set(false).unwrap();
        set(false).unwrap();
        assert!(!get().unwrap());
        winreg::HKCU.delete_subkey_all(&test_key).unwrap();
    }
}
