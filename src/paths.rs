//! XDG config and runtime paths. Nothing here is a hardcoded home directory.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::fsutil;

pub fn config_dir_from(xdg_config_home: Option<&str>, home: Option<&str>) -> Result<PathBuf> {
    if let Some(xdg) = xdg_config_home {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("aimborder"));
        }
    }
    match home {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home).join(".config").join("aimborder")),
        _ => Err(Error::new(
            "HOME is not set and XDG_CONFIG_HOME is empty; cannot locate the config directory",
        )),
    }
}

pub fn config_dir() -> Result<PathBuf> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    config_dir_from(xdg.as_deref(), home.as_deref())
}

/// `$XDG_STATE_HOME/aimborder`, or `$HOME/.local/state/aimborder` when that
/// variable is unset or empty.
pub fn state_dir_from(xdg_state_home: Option<&str>, home: Option<&str>) -> Result<PathBuf> {
    if let Some(xdg) = xdg_state_home {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("aimborder"));
        }
    }
    match home {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("aimborder")),
        _ => Err(Error::new(
            "HOME is not set and XDG_STATE_HOME is empty; cannot locate the state directory",
        )),
    }
}

pub fn state_dir() -> Result<PathBuf> {
    let xdg = std::env::var("XDG_STATE_HOME").ok();
    let home = std::env::var("HOME").ok();
    state_dir_from(xdg.as_deref(), home.as_deref())
}

pub fn resolve_config_path(override_path: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = override_path {
        if path.as_os_str().is_empty() {
            return Err(Error::new("--config path is empty"));
        }
        return Ok(path.to_path_buf());
    }
    Ok(config_dir()?.join("config.toml"))
}

pub fn validate_runtime_dir(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(Error::new("XDG_RUNTIME_DIR is empty"));
    }
    fsutil::validate_socket_parent(path)?;
    Ok(path.to_path_buf())
}

pub fn runtime_dir() -> Result<PathBuf> {
    let value =
        std::env::var("XDG_RUNTIME_DIR").map_err(|_| Error::new("XDG_RUNTIME_DIR is not set"))?;
    validate_runtime_dir(Path::new(&value))
}

pub fn socket_path_in(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("aimborder.sock")
}

pub fn default_socket_path() -> Result<PathBuf> {
    Ok(socket_path_in(&runtime_dir()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn config_dir_prefers_xdg_then_home() {
        let from_xdg = config_dir_from(Some("/tmp/cfg"), Some("/tmp/home")).unwrap();
        assert_eq!(from_xdg, PathBuf::from("/tmp/cfg/aimborder"));
        let from_home = config_dir_from(Some(""), Some("/tmp/home")).unwrap();
        assert_eq!(from_home, PathBuf::from("/tmp/home/.config/aimborder"));
        assert!(config_dir_from(None, None).is_err());
    }

    #[test]
    fn state_dir_prefers_xdg_then_home() {
        let from_xdg = state_dir_from(Some("/tmp/state"), Some("/tmp/home")).unwrap();
        assert_eq!(from_xdg, PathBuf::from("/tmp/state/aimborder"));
        let from_home = state_dir_from(Some(""), Some("/tmp/home")).unwrap();
        assert_eq!(from_home, PathBuf::from("/tmp/home/.local/state/aimborder"));
        let unset = state_dir_from(None, Some("/tmp/home")).unwrap();
        assert_eq!(unset, from_home);
        assert!(state_dir_from(None, None).is_err());
        assert!(state_dir_from(Some(""), Some("")).is_err());
    }

    #[test]
    fn runtime_dir_rejects_symlink_and_world_writable() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("run");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(validate_runtime_dir(&private).is_ok());

        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(validate_runtime_dir(&private).is_err());

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(validate_runtime_dir(&link).is_err());
    }
}
