//! The WebView keeps the interface's settings and sign-in in a directory named
//! after the app's identifier, which was once another one.
use std::path::Path;

const FORMER: &str = "com.deepseek.code";
const CURRENT: &str = "dev.deepseek-code.code";

/// Moves the data of earlier versions. Call it before anything opens a window.
pub fn adopt_former() {
    #[cfg(target_os = "macos")]
    let parent = dirs::home_dir().map(|home| home.join("Library/WebKit"));
    #[cfg(not(target_os = "macos"))]
    let parent = dirs::data_local_dir();
    if let Some(error) = parent.and_then(|parent| adopt(&parent).err()) {
        eprintln!("Cannot take over the interface settings of the earlier version: {error}");
    }
}

fn adopt(parent: &Path) -> std::io::Result<()> {
    let (former, current) = (parent.join(FORMER), parent.join(CURRENT));
    if former.is_dir() && !current.exists() {
        std::fs::rename(former, current)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identifier_is_the_one_in_the_configuration() {
        let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config["identifier"], CURRENT);
    }

    #[test]
    fn earlier_data_moves_once_and_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (former, current) = (dir.path().join(FORMER), dir.path().join(CURRENT));
        adopt(dir.path()).unwrap();
        assert!(!current.exists());
        std::fs::create_dir(&former).unwrap();
        std::fs::write(former.join("settings"), "old").unwrap();
        adopt(dir.path()).unwrap();
        assert!(!former.exists());
        std::fs::create_dir(&former).unwrap();
        std::fs::write(former.join("settings"), "older").unwrap();
        adopt(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(current.join("settings")).unwrap(), "old");
    }
}
