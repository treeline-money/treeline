//! With real databases and passwords. Whatever happens, there has to be a database
//! that opens with its password.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use tempfile::TempDir;

use super::*;
use crate::adapters::duckdb::DuckDbRepository;
use crate::services::{BackupService, EncryptionService, HubService, PushOutcome, SyncBundle};

/// A database with one thing in it, and maybe a password.
struct Data {
    name: &'static str,
    password: Option<&'static str>,
    folder: TempDir,
}

fn data(name: &'static str, password: Option<&'static str>) -> Data {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(DATABASE);
    let repo = DuckDbRepository::new(&path, None).unwrap();
    repo.ensure_schema().unwrap();
    repo.execute_sql(&format!("CREATE TABLE whose AS SELECT '{name}' AS name"))
        .unwrap();
    repo.checkpoint().unwrap();
    drop(repo);
    if let Some(password) = password {
        let backups = BackupService::new(folder.path().into(), DATABASE.into());
        EncryptionService::new(folder.path().into(), path)
            .encrypt(password, &backups)
            .unwrap();
    }
    Data {
        name,
        password,
        folder,
    }
}

impl Data {
    fn database(&self) -> Vec<u8> {
        fs::read(self.folder.path().join(DATABASE)).unwrap()
    }

    fn encryption(&self) -> Option<Vec<u8>> {
        fs::read(self.folder.path().join(ENCRYPTION)).ok()
    }

    fn bundle(&self) -> Vec<u8> {
        SyncBundle::create(self.folder.path()).unwrap()
    }

    fn copy(&self) -> TempDir {
        let copy = tempfile::tempdir().unwrap();
        fs::write(copy.path().join(DATABASE), self.database()).unwrap();
        if let Some(text) = self.encryption() {
            fs::write(copy.path().join(ENCRYPTION), text).unwrap();
        }
        copy
    }
}

/// None, two passwords, and the first one again: that gives another key.
fn all() -> Vec<Data> {
    vec![
        data("open", None),
        data("open too", None),
        data("locked", Some("correct horse")),
        data("locked again", Some("correct horse")),
        data("locked otherwise", Some("battery staple")),
    ]
}

/// Whose data is in this folder, opened the way everybody does it: with the password,
/// if `encryption.json` says there is one.
fn whose(folder: &Path, all: &[Data]) -> Result<String> {
    // It's slow on purpose, so only once for each.
    static KEYS: Mutex<Option<HashMap<(String, String), String>>> = Mutex::new(None);
    let path = folder.join(DATABASE);
    let service = EncryptionService::new(folder.into(), path.clone());
    let read = |key: Option<&str>| -> Result<String> {
        let repo = DuckDbRepository::new(&path, key)?;
        let found = repo.execute_query("SELECT name FROM whose")?;
        Ok(found.rows[0][0].as_str().unwrap().to_string())
    };
    if !service.is_encrypted()? {
        return read(None);
    }
    let about = fs::read_to_string(folder.join(ENCRYPTION))?;
    let mut last = anyhow::anyhow!("no password");
    for password in ["correct horse", "battery staple"] {
        let id = (password.to_string(), about.clone());
        let key = {
            let mut keys = KEYS.lock().unwrap();
            let keys = keys.get_or_insert_with(HashMap::new);
            if !keys.contains_key(&id) {
                let key = service.derive_key_for_connection(password)?;
                keys.insert(id.clone(), key);
            }
            keys[&id].clone()
        };
        match read(Some(&key)) {
            Ok(name) => {
                let data = all.iter().find(|d| d.name == name).unwrap();
                assert_eq!(data.password, Some(password), "{name}");
                return Ok(name);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// What's in the folder if it's stopped after this many steps.
const STEPS: usize = 7;
fn stopped_after(step: usize, old: &Data, new: &Data) -> TempDir {
    let folder = old.copy();
    let path = |name: &str| -> PathBuf { folder.path().join(name) };
    let (database, encryption) = (new.database(), new.encryption());
    let half = database.len() / 2;
    if step >= 1 {
        write_note(folder.path(), &database, encryption.as_deref()).unwrap();
    }
    match step {
        2 => fs::write(path("treeline.duckdb.incoming"), &database[..half]).unwrap(),
        3 => fs::write(path("treeline.duckdb.incoming"), &database).unwrap(),
        4.. => fs::write(path(DATABASE), &database).unwrap(),
        _ => {}
    }
    if step >= 5 {
        let note = fs::read(path(NOTE)).unwrap();
        follow_note(folder.path()).unwrap();
        if step == 5 {
            fs::write(path(NOTE), note).unwrap();
        }
    }
    folder
}

#[test]
fn stopping_at_any_step_leaves_the_old_or_the_new_data_and_it_opens() {
    let all = all();
    let broken_without: usize = std::thread::scope(|threads| {
        let old = all.iter();
        let work = old.map(|old| threads.spawn(|| stop_replacing(old, &all)));
        let work: Vec<_> = work.collect();
        work.into_iter().map(|w| w.join().unwrap()).sum()
    });
    // To know that this test would notice
    assert!(broken_without > 10, "{broken_without}");
}

/// Returns how often the data wouldn't open if there were no note.
fn stop_replacing(old: &Data, all: &[Data]) -> usize {
    let mut broken_without = 0;
    for (n, new) in all.iter().enumerate() {
        for step in 0..STEPS {
            let expected = if step < 4 { old.name } else { new.name };
            let case = format!("from {} to {}, step {step}", old.name, new.name);
            let stopped = || stopped_after(step, old, new);

            let folder = stopped();
            let _ = fs::remove_file(folder.path().join(NOTE));
            broken_without += usize::from(whose(folder.path(), all).is_err());

            // The next thing somebody does: open it...
            let folder = stopped();
            assert_eq!(whose(folder.path(), all).unwrap(), expected, "{case}");
            assert!(!folder.path().join(NOTE).exists(), "{case}");

            // ...start the hub...
            let folder = stopped();
            finish_replacing(folder.path()).unwrap();
            assert!(!folder.path().join(NOTE).exists(), "{case}");
            assert_eq!(whose(folder.path(), all).unwrap(), expected, "{case}");

            // ...get it from there...
            let folder = stopped();
            let bundle = SyncBundle::create(folder.path()).unwrap();
            SyncBundle::check_can_be_opened(&bundle).unwrap();
            let other = tempfile::tempdir().unwrap();
            SyncBundle::extract(&bundle, other.path()).unwrap();
            assert_eq!(whose(other.path(), all).unwrap(), expected, "{case}");

            // ...or send something else to it. The backup has to open too.
            let folder = stopped();
            let third = &all[(n + step) % all.len()];
            let hub = HubService::new(folder.path().into(), DATABASE.into());
            let said = hub.accept_push(&third.bundle(), None).unwrap();
            assert_eq!(whose(folder.path(), all).unwrap(), third.name, "{case}");
            let left = contents(folder.path()).into_iter().map(|(name, _)| name);
            let left: Vec<_> = left.filter(|f| f.contains("incoming")).collect();
            assert!(left.is_empty(), "{case}: {left:?}");
            let PushOutcome::Accepted { backup_name, .. } = said else {
                panic!("{case}: {said:?}");
            };
            BackupService::new(folder.path().into(), DATABASE.into())
                .restore(&backup_name.unwrap())
                .unwrap();
            assert_eq!(whose(folder.path(), all).unwrap(), expected, "{case}");
        }
    }
    broken_without
}

/// The database after a merge, and the state of the hub that went into it, come together
/// or not at all.
#[test]
fn stopping_at_any_step_leaves_what_the_hub_had_with_the_merged_data() {
    let lock = Some("correct horse");
    let old = data("old", lock);
    let merged = data("merged", None);
    // The merged data has the password that's there already.
    let merged = {
        let key =
            EncryptionService::new(old.folder.path().into(), old.folder.path().join(DATABASE))
                .derive_key_for_connection("correct horse")
                .unwrap();
        let path = merged.folder.path().join(DATABASE);
        EncryptionService::new(merged.folder.path().into(), path.clone())
            .rewrite(&path, None, Some(&key))
            .unwrap();
        merged.database()
    };
    let hub = b"what the hub had".to_vec();
    let link = |folder: &Path| -> HubConfig { HubConfig::load(folder).unwrap().unwrap() };
    let start = || {
        let folder = old.copy();
        let linked = r#"{"url":"http://hub","accessToken":"a","refreshToken":"b",
                         "baseHash":"before","restored":true,"another":"setting"}"#;
        fs::write(folder.path().join("hub.json"), linked).unwrap();
        fs::write(folder.path().join(COMMON), b"what it had before").unwrap();
        folder
    };
    let is_done = |folder: &Path, case: &str| {
        assert_eq!(fs::read(folder.join(DATABASE)).unwrap(), merged, "{case}");
        assert_eq!(fs::read(folder.join(COMMON)).unwrap(), hub, "{case}");
        let link = link(folder);
        assert_eq!(link.base_hash, Some(compute_bytes_hash(&hub)), "{case}");
        assert!(!link.restored, "{case}");
        assert_eq!(link.extra["another"], "setting", "{case}");
        assert_eq!(fs::read(folder.join(ENCRYPTION)).ok(), old.encryption());
    };
    let nothing_left = |folder: &Path, case: &str| {
        for name in [NOTE, NEXT_COMMON] {
            assert!(!folder.join(name).exists(), "{case}: {name}");
        }
    };

    let whole = start();
    replace_by_merged(whole.path(), &merged, &hub).unwrap();
    is_done(whole.path(), "not stopped");
    nothing_left(whole.path(), "not stopped");

    let note = {
        let note = Note {
            database: compute_bytes_hash(&merged),
            encryption: Some(String::from_utf8(old.encryption().unwrap()).unwrap()),
            common: Some(compute_bytes_hash(&hub)),
        };
        serde_json::to_string(&note).unwrap()
    };
    for step in 0..6 {
        let case = format!("step {step}");
        let folder = start();
        let path = |name: &str| folder.path().join(name);
        fs::write(path(NOTE), &note).unwrap();
        match step {
            0 => {}
            1 => fs::write(path(NEXT_COMMON), &hub[..5]).unwrap(),
            2 => fs::write(path(NEXT_COMMON), &hub).unwrap(),
            _ => {
                fs::write(path(NEXT_COMMON), &hub).unwrap();
                fs::write(path(DATABASE), &merged).unwrap();
            }
        }
        if step >= 4 {
            fs::rename(path(NEXT_COMMON), path(COMMON)).unwrap();
        }
        if step >= 5 {
            let mut link = link(folder.path());
            link.synced(Some(compute_bytes_hash(&hub)));
            link.save(folder.path()).unwrap();
        }
        finish_replacing(folder.path()).unwrap();
        nothing_left(folder.path(), &case);
        if step >= 3 {
            is_done(folder.path(), &case);
        } else {
            assert_eq!(fs::read(path(DATABASE)).unwrap(), old.database(), "{case}");
            assert_eq!(fs::read(path(COMMON)).unwrap(), b"what it had before");
            assert_eq!(link(folder.path()).base_hash.unwrap(), "before", "{case}");
        }
    }
}

/// Everything in a folder, to see that nothing changed.
fn contents(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .flatten()
        .filter(|f| f.file_type().unwrap().is_file() && f.file_name() != "treeline.duckdb.lock")
        .map(|f| {
            let name = f.file_name().into_string().unwrap();
            (name, fs::read(f.path()).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_note_that_isnt_about_this_database_changes_nothing() {
    let (open, locked) = (data("open", None), data("locked", Some("correct horse")));
    let before = contents(locked.copy().path());
    let no_password = |hash: &str| format!(r#"{{"database":"{hash}","encryption":null}}"#);
    let of_open = compute_bytes_hash(&open.database());
    for note in [
        no_password(&of_open).into_bytes(),
        no_password("").into_bytes(),
        b"{}".to_vec(),
        b"null".to_vec(),
        Vec::new(),
        vec![0; 300],
        br#"{"encrypted":false}"#.to_vec(),
        // What an older version can have left there
        locked.encryption().unwrap(),
        locked.encryption().unwrap()[..50].to_vec(),
    ] {
        let folder = locked.copy();
        fs::write(folder.path().join(NOTE), &note).unwrap();
        finish_replacing(folder.path()).unwrap();
        let note = String::from_utf8_lossy(&note);
        assert_eq!(contents(folder.path()), before, "{note}");
    }
}

#[test]
fn if_the_database_cant_be_read_nothing_is_removed() {
    let locked = data("locked", Some("correct horse"));
    let folder = locked.copy();
    // A folder in its place can't be read by anybody, also not by root.
    fs::remove_file(folder.path().join(DATABASE)).unwrap();
    fs::create_dir(folder.path().join(DATABASE)).unwrap();
    let note = r#"{"database":"x","encryption":null}"#;
    fs::write(folder.path().join(NOTE), note).unwrap();
    let before = contents(folder.path());
    assert!(finish_replacing(folder.path()).is_err());
    finish_replacing_if_free(folder.path());
    assert_eq!(contents(folder.path()), before);
}

#[test]
fn somebody_still_at_it_isnt_disturbed() {
    let (open, locked) = (data("open", None), data("locked", Some("correct horse")));
    let folder = stopped_after(4, &open, &locked);
    let before = contents(folder.path());
    let lock = lock_database(&folder.path().join(DATABASE)).unwrap();
    finish_replacing_if_free(folder.path());
    assert_eq!(contents(folder.path()), before);
    drop(lock);
    finish_replacing_if_free(folder.path());
    assert_eq!(whose(folder.path(), &[open, locked]).unwrap(), "locked");
}

fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut data = Vec::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut data));
    for (name, contents) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap();
    data
}

#[test]
fn data_nobody_could_open_is_refused() {
    let all = all();
    let locked = &all[2];
    let database = locked.database();
    let no_salt = br#"{"encrypted":true,"salt":"","algorithm":"argon2id","version":1,"argon2_params":{"time_cost":1,"memory_cost":8,"parallelism":1,"hash_len":32}}"#;
    let encryption = locked.encryption().unwrap();
    let damaged: [&[u8]; 5] = [
        b"",
        b"{}",
        &encryption[..encryption.len() / 2],
        br#"{"encrypted":false}"#,
        no_salt,
    ];
    let mut bundles = vec![bundle(&[(DATABASE, &database)])];
    bundles.extend(damaged.map(|text| bundle(&[(ENCRYPTION, text), (DATABASE, &database)])));
    for bundle in &bundles {
        for before in &all {
            let folder = before.copy();
            let files = contents(folder.path());
            let hub = HubService::new(folder.path().into(), DATABASE.into());
            let error = hub.accept_push(bundle, None).unwrap_err().to_string();
            assert!(error.contains("encryption.json"), "{error}");
            assert_eq!(contents(folder.path()), files);
        }
    }
}

#[test]
fn what_the_database_says_counts_not_what_comes_with_it() {
    let all = all();
    let (open, locked) = (&all[0], &all[2]);
    let of_locked = locked.encryption().unwrap();
    // An older hub kept the file after the password was turned off.
    let both = [(ENCRYPTION, &of_locked[..]), (DATABASE, &open.database())];
    // The order in the file doesn't matter either.
    let reversed = [both[1], both[0]];
    for files in [both, reversed] {
        for before in &all {
            let folder = before.copy();
            SyncBundle::extract(&bundle(&files), folder.path()).unwrap();
            assert!(!folder.path().join(ENCRYPTION).exists());
            assert_eq!(whose(folder.path(), &all).unwrap(), "open");
        }
    }
    // Without a database, there's nothing it could be about.
    let folder = open.copy();
    SyncBundle::extract(&bundle(&[(ENCRYPTION, &of_locked)]), folder.path()).unwrap();
    assert_eq!(whose(folder.path(), &all).unwrap(), "open");
    let folder = locked.copy();
    SyncBundle::extract(&bundle(&[(ENCRYPTION, b"{}")]), folder.path()).unwrap();
    assert_eq!(whose(folder.path(), &all).unwrap(), "locked");
    // Nobody can send a note.
    let note = format!(
        r#"{{"database":"{}","encryption":null}}"#,
        compute_bytes_hash(&locked.database())
    );
    SyncBundle::extract(&bundle(&[(NOTE, note.as_bytes())]), folder.path()).unwrap();
    assert_eq!(whose(folder.path(), &all).unwrap(), "locked");
}

#[test]
fn what_isnt_a_whole_database_never_removes_anything() {
    let locked = data("locked", Some("correct horse"));
    let open = data("open", None).database();
    for end in [0, 1, 8, 12, 20] {
        assert_eq!(has_password(&open[..end]), None);
        assert_eq!(has_password(&locked.database()[..end]), None);
        let folder = locked.copy();
        let _ = SyncBundle::extract(&bundle(&[(DATABASE, &open[..end])]), folder.path());
        assert_eq!(
            fs::read(folder.path().join(ENCRYPTION)).unwrap(),
            locked.encryption().unwrap()
        );
    }
    assert_eq!(has_password(&open), Some(false));
    assert_eq!(has_password(&locked.database()), Some(true));
}

#[cfg(unix)]
#[test]
fn a_normal_sync_doesnt_touch_encryption_json() {
    use std::os::unix::fs::MetadataExt;
    let locked = data("locked", Some("correct horse"));
    let hub = locked.copy();
    let of_hub = hub.path().join(ENCRYPTION);
    // Not replaced, not written, not even its permissions
    let looks = || {
        let file = fs::metadata(&of_hub).unwrap();
        (
            file.ino(),
            file.mtime_nsec(),
            file.ctime_nsec(),
            file.mode(),
        )
    };
    let before = looks();
    for _ in 0..3 {
        HubService::new(hub.path().into(), DATABASE.into())
            .accept_push(&locked.bundle(), None)
            .unwrap();
        finish_replacing(hub.path()).unwrap();
        EncryptionService::new(hub.path().into(), hub.path().join(DATABASE))
            .get_status()
            .unwrap();
    }
    assert_eq!(looks(), before);
    assert_eq!(whose(hub.path(), &[locked]).unwrap(), "locked");
}

/// Put this in a folder as a backup, and restore it.
fn restore(folder: &Path, database: &str, name: &str, backup: &[u8]) -> Result<()> {
    fs::create_dir_all(folder.join("backups")).unwrap();
    fs::write(folder.join("backups").join(name), backup).unwrap();
    BackupService::new(folder.into(), database.into()).restore(name)
}

#[test]
fn a_restored_backup_opens_with_the_password_it_had() {
    let all = all();
    for before in &all {
        for backup in &all {
            let case = format!("{} over {}", backup.name, before.name);
            let folder = before.copy();
            restore(folder.path(), DATABASE, "a.zip", &backup.bundle()).unwrap();
            assert_eq!(whose(folder.path(), &all).unwrap(), backup.name, "{case}");
            assert_eq!(
                fs::read(folder.path().join(ENCRYPTION)).ok(),
                backup.encryption()
            );
            assert!(!folder.path().join(NOTE).exists(), "{case}");

            // Stopped right after the database was replaced
            let database = backup.database();
            let encryption = backup.encryption().unwrap_or_default();
            let mut files = vec![(DATABASE, &database[..]), ("no such folder/file", b"")];
            if backup.password.is_some() {
                files.push((ENCRYPTION, &encryption));
            }
            let folder = before.copy();
            restore(folder.path(), DATABASE, "a.zip", &bundle(&files)).unwrap_err();
            assert_eq!(whose(folder.path(), &all).unwrap(), backup.name, "{case}");
        }
        // Before there were zips
        let folder = before.copy();
        restore(folder.path(), DATABASE, "a.duckdb", &all[0].database()).unwrap();
        assert_eq!(whose(folder.path(), &all).unwrap(), "open");
    }
}

#[test]
fn a_backup_nobody_could_open_changes_nothing() {
    let all = all();
    let locked = &all[2];
    let whole = locked.bundle();
    for (name, backup) in [
        ("a.zip", bundle(&[(DATABASE, &locked.database())])),
        (
            "a.zip",
            bundle(&[(ENCRYPTION, &locked.encryption().unwrap())]),
        ),
        ("a.zip", whole[..whole.len() / 2].to_vec()),
        ("a.zip", Vec::new()),
        ("a.duckdb", locked.database()),
    ] {
        for before in &all {
            let folder = before.copy();
            let files = contents(folder.path());
            restore(folder.path(), DATABASE, name, &backup).unwrap_err();
            assert_eq!(contents(folder.path()), files);
        }
    }
}

/// It's in the same folder as the real data, and so are its backups.
#[test]
fn restoring_the_demo_leaves_the_real_password_alone() {
    let all = all();
    let demo = "demo.duckdb";
    for real in &all {
        for backup in &all {
            let folder = real.copy();
            fs::write(folder.path().join(demo), all[1].database()).unwrap();
            let restored = restore(folder.path(), demo, "a.zip", &backup.bundle());
            assert_eq!(restored.is_ok(), backup.password.is_none());
            assert_eq!(whose(folder.path(), &all).unwrap(), real.name);
            let expected = if restored.is_ok() { backup } else { &all[1] };
            assert_eq!(
                fs::read(folder.path().join(demo)).unwrap(),
                expected.database()
            );
        }
    }
}
