use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

/// Conservative upper bound below both macOS (`sun_path[104]`) and Linux
/// (`sun_path[108]`), leaving room for the trailing NUL terminator.
pub const MAX_SOCKET_PATH_BYTES: usize = 100;

pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("session name must contain 1..80 lowercase letters, digits or hyphens");
    }
    Ok(())
}

pub fn check_socket_path_len(path: &Path) -> Result<()> {
    let bytes = path.as_os_str().as_bytes().len();
    if bytes > MAX_SOCKET_PATH_BYTES {
        bail!(
            "session socket path is {bytes} bytes (max {MAX_SOCKET_PATH_BYTES}): {}",
            path.display()
        );
    }
    Ok(())
}

pub fn session_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is unset")?;
    let dir = PathBuf::from(home).join(".terminator-rust/sessions");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

pub fn socket_path(name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let path = session_dir()?.join(format!("{name}.sock"));
    check_socket_path_len(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{check_socket_path_len, validate_name, MAX_SOCKET_PATH_BYTES};
    use std::path::PathBuf;

    #[test]
    fn names_cannot_escape_socket_dir() {
        for name in ["", "../x", "Foo", "a_b", "a/b", "a b"] {
            assert!(validate_name(name).is_err(), "{name}");
        }
        assert!(validate_name("project-42").is_ok());
    }

    #[test]
    fn socket_path_len_rejects_sun_path_overflow() {
        let ok = PathBuf::from(format!("/{}", "a".repeat(MAX_SOCKET_PATH_BYTES - 1)));
        assert!(check_socket_path_len(&ok).is_ok());
        let too_long = PathBuf::from(format!("/{}", "a".repeat(MAX_SOCKET_PATH_BYTES)));
        assert!(check_socket_path_len(&too_long).is_err());
    }
}
