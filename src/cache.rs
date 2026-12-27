//! Private files: 0600 in a 0700 directory on tmpfs, replaced in one step.

use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;

use serde_json::{Value, json};

pub fn runtime_dir() -> PathBuf {
    let base = env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| {
        let uid = fs::metadata("/proc/self").map_or(0, |info| info.uid());
        PathBuf::from(format!("/run/user/{uid}"))
    })
    .join("omeetingbar")
}

/// The JSON object in a file; an empty one when there is none.
pub fn load(path: &Path) -> Value {
    let read = fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    read.filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// The same, and an empty one for a file with more bytes than that.
pub fn load_up_to(path: &Path, limit: u64) -> Value {
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|file| file.take(limit + 1).read_to_end(&mut bytes));
    let is_whole = read.is_ok_and(|length| length as u64 <= limit);
    let value = is_whole.then(|| serde_json::from_slice(&bytes).ok()).flatten();
    value.filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// Holds others off until it is dropped.
pub fn lock(path: &Path) -> io::Result<File> {
    if let Some(directory) = path.parent().filter(|directory| !directory.is_dir()) {
        DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    }
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path)?;
    file.lock()?;
    Ok(file)
}

pub fn write(path: &Path, value: &Value) -> io::Result<()> {
    let directory = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !directory.is_dir() {
        DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    } else if directory == runtime_dir() {
        // Never on some other directory that --out names.
        fs::set_permissions(directory, Permissions::from_mode(0o700))?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = directory.join(format!(".{name}-{}.tmp", process::id()));
    // One left by a run with the same process id that was killed.
    let _ = fs::remove_file(&temporary);
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(format!("{value}\n").as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_too_large_counts_as_none() {
        let path = env::temp_dir().join(format!("omeetingbar-cache-{}", process::id()));
        fs::write(&path, r#"{"a":1}"#).unwrap();
        assert_eq!(load_up_to(&path, 7), json!({"a": 1}));
        assert_eq!(load_up_to(&path, 6), json!({}));
        fs::write(&path, "[1]").unwrap();
        assert_eq!(load_up_to(&path, 7), json!({}));
        fs::remove_file(&path).unwrap();
        assert_eq!(load_up_to(&path, 7), json!({}));
    }
}
