//! Saving files so that they're always whole: whoever reads one, or a computer
//! that loses power, finds either the old contents or the new.

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

/// Replace a file's contents in a single step. Only its owner can read it.
pub fn save(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    // Someone may keep their settings elsewhere, with a link to them.
    let path = &path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let failed = || format!("Failed to save {}", path.display());
    let folder = path.parent().with_context(failed)?;

    let mut new = tempfile::Builder::new()
        .prefix(".saving-")
        .tempfile_in(folder)
        .with_context(failed)?;
    new.write_all(contents.as_ref()).with_context(failed)?;
    new.as_file().sync_all().with_context(failed)?;

    // On Windows, somebody can be holding on to the old file, like a virus scanner.
    let mut tries = 1;
    while let Err(e) = new.persist(path) {
        if tries == 40 || e.error.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(e.error).with_context(failed);
        }
        tries += 1;
        new = e.file;
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// What's in a file, or nothing if it isn't there.
pub fn read(path: &Path) -> Result<Option<String>> {
    let mut tries = 1;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(Some(text)),
            Err(e) => match e.kind() {
                std::io::ErrorKind::NotFound => return Ok(None),
                // Windows can refuse it for a moment, while it's being replaced.
                std::io::ErrorKind::PermissionDenied if cfg!(windows) && tries < 40 => {}
                _ => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
            },
        }
        tries += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Hold on to this from reading settings.json until it's saved. The app has
/// several reasons to change it at the same time, and none may undo another.
pub fn changing_settings() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Change settings.json, and leave alone what isn't changed: the app, `tl` and
/// newer versions all keep things there. One that can't be read is never
/// overwritten, because there's more in it than what's being changed.
pub fn change_settings(
    treeline_dir: &Path,
    change: impl FnOnce(&mut Map<String, Value>),
) -> Result<()> {
    let _changing = changing_settings();
    let path = treeline_dir.join("settings.json");
    let mut settings = match read(&path)? {
        Some(text) => serde_json::from_str(&text).with_context(|| {
            format!(
                "There's a mistake in {}. Fix or remove that file, and try again",
                path.display()
            )
        })?,
        None => Map::new(),
    };
    change(&mut settings);
    save(&path, serde_json::to_string_pretty(&settings)?)
}

/// The object at `key`, which is made if it isn't there.
pub fn object<'a>(parent: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let value = parent.entry(key).or_insert(Value::Null);
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_never_see_half_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let texts = ["a".repeat(200_000), "b".repeat(100_000)];
        save(&path, &texts[0]).unwrap();
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                for i in 0..200 {
                    save(&path, &texts[i % 2]).unwrap();
                }
            });
            while !writer.is_finished() {
                let text = read(&path).unwrap().expect("it's always there");
                assert!(texts.contains(&text), "{} bytes", text.len());
            }
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real.json"), dir.path().join("link.json"));
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save(&link, "new").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
    }

    #[test]
    fn changes_at_the_same_time_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            for name in ["a", "b", "c", "d"] {
                let dir = dir.path();
                s.spawn(move || {
                    for i in 0..25 {
                        change_settings(dir, |s| {
                            object(s, name).insert(i.to_string(), true.into());
                        })
                        .unwrap();
                    }
                });
            }
        });
        change_settings(dir.path(), |s| {
            for name in ["a", "b", "c", "d"] {
                assert_eq!(object(s, name).len(), 25);
            }
        })
        .unwrap();
    }

    #[test]
    fn changing_a_setting_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        change_settings(dir.path(), |s| {
            object(s, "app").insert("demoMode".into(), true.into());
        })
        .unwrap();
        change_settings(dir.path(), |s| {
            object(s, "newer").insert("x".into(), 1.into());
        })
        .unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({"app": {"demoMode": true}, "newer": {"x": 1}})
        );

        let mistake = r#"{"app": {"theme": "light"},}"#;
        std::fs::write(&path, mistake).unwrap();
        let error = change_settings(dir.path(), |s| s.clear()).unwrap_err();
        assert!(error.to_string().contains("settings.json"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), mistake);
    }
}
