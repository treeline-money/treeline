//! Keychain service integration tests, against the real OS keychain and real
//! encrypted databases.
//!
//! The keychain used to hold one shared key for whichever database stored one
//! last, so opening or unlocking a second encrypted database (a test, a demo,
//! a folder used with TL_DB_PASSWORD) overwrote or deleted the main
//! database's key. These tests pin down that keys now stay with their
//! database, and that keys saved by older versions in the shared entry keep
//! working without new keychain entries.
//!
//! They use a test-only service name, never the real "treeline" entry, and
//! skip where no keychain is available (headless Linux CI). All tests share
//! the keychain, so they're serialized.
//!
//! Run with: cargo test --test keychain_tests -- --nocapture

use std::sync::Mutex;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::{BackupService, EncryptionService, KeychainService};

static KEYCHAIN_LOCK: Mutex<()> = Mutex::new(());
const TEST_SERVICE: &str = "treeline-test";
const USER: &str = "encryption-key";

fn use_test_service() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Safety: set once, before any test touches the keychain.
        unsafe { std::env::set_var(treeline_core::services::keychain::SERVICE_ENV, TEST_SERVICE) };
    });
}

macro_rules! require_keychain {
    () => {
        use_test_service();
        if !KeychainService::is_available() {
            eprintln!("SKIPPED: OS keychain not available on this platform");
            return;
        }
    };
}

/// The shared entry, read and written the way older Treeline versions did.
fn shared() -> keyring::Entry {
    keyring::Entry::new(TEST_SERVICE, USER).unwrap()
}
fn shared_value() -> Option<String> {
    shared().get_password().ok()
}
fn database_value(enc: &EncryptionService) -> Option<String> {
    keyring::Entry::new(TEST_SERVICE, &format!("{}-{}", USER, enc.key_id().unwrap()))
        .unwrap()
        .get_password()
        .ok()
}

struct Db {
    _dir: TempDir,
    enc: EncryptionService,
    key: String,
}

/// A fresh encrypted Treeline database in its own folder.
fn encrypted_db(password: &str) -> Db {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("treeline.duckdb");
    {
        let repo = DuckDbRepository::new(&db_path, None).unwrap();
        repo.ensure_schema().unwrap();
    }
    let enc = EncryptionService::new(dir.path().to_path_buf(), db_path);
    let backups = BackupService::new(dir.path().to_path_buf(), "treeline.duckdb".to_string());
    enc.encrypt(password, &backups).unwrap();
    let key = enc.derive_key_for_connection(password).unwrap();
    Db {
        _dir: dir,
        enc,
        key,
    }
}

/// Remove every test entry this test may have created.
fn cleanup(dbs: &[&Db]) {
    let _ = shared().delete_credential();
    for db in dbs {
        if let Ok(id) = db.enc.key_id() {
            let _ = keyring::Entry::new(TEST_SERVICE, &format!("{}-{}", USER, id))
                .unwrap()
                .delete_credential();
        }
    }
}

#[test]
fn first_key_goes_in_the_shared_entry() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    cleanup(&[&main]);

    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    assert_eq!(shared_value().as_deref(), Some(main.key.as_str()));
    assert_eq!(
        database_value(&main.enc),
        None,
        "no extra entry, so no new keychain prompts"
    );
    assert_eq!(
        KeychainService::get_key_for(&main.enc).as_deref(),
        Some(main.key.as_str())
    );
    // Storing the same key again changes nothing.
    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    assert_eq!(database_value(&main.enc), None);
    cleanup(&[&main]);
}

#[test]
fn a_second_database_never_overwrites_the_main_key() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    let other = encrypted_db("other-pwd");
    cleanup(&[&main, &other]);

    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    // Unlocking another database (what TL_DB_PASSWORD with another folder did).
    KeychainService::store_key_for(&other.enc, &other.key).unwrap();

    assert_eq!(
        shared_value().as_deref(),
        Some(main.key.as_str()),
        "main key untouched"
    );
    assert_eq!(
        database_value(&other.enc).as_deref(),
        Some(other.key.as_str())
    );
    assert_eq!(
        KeychainService::get_key_for(&main.enc).as_deref(),
        Some(main.key.as_str())
    );
    assert_eq!(
        KeychainService::get_key_for(&other.enc).as_deref(),
        Some(other.key.as_str())
    );
    cleanup(&[&main, &other]);
}

#[test]
fn opening_another_database_never_deletes_the_main_key() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    let other = encrypted_db("other-pwd");
    cleanup(&[&main, &other]);

    // The main key as an older version stored it.
    shared().set_password(&main.key).unwrap();
    // Another database finds a key that doesn't open it. This used to be
    // treated as stale and deleted.
    assert_eq!(KeychainService::get_key_for(&other.enc), None);
    assert_eq!(
        shared_value().as_deref(),
        Some(main.key.as_str()),
        "main key kept"
    );
    assert_eq!(
        KeychainService::get_key_for(&main.enc).as_deref(),
        Some(main.key.as_str())
    );
    assert_eq!(
        database_value(&main.enc),
        None,
        "reading an old key creates nothing new"
    );
    cleanup(&[&main, &other]);
}

#[test]
fn locking_removes_only_that_databases_key() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    let other = encrypted_db("other-pwd");
    cleanup(&[&main, &other]);
    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    KeychainService::store_key_for(&other.enc, &other.key).unwrap();

    KeychainService::delete_key_for(&other.enc).unwrap();
    assert_eq!(database_value(&other.enc), None);
    assert_eq!(
        shared_value().as_deref(),
        Some(main.key.as_str()),
        "main key kept"
    );

    KeychainService::delete_key_for(&main.enc).unwrap();
    assert_eq!(shared_value(), None);
    assert_eq!(KeychainService::get_key_for(&main.enc), None);
    cleanup(&[&main, &other]);
}

#[test]
fn decrypting_forgets_only_that_databases_key() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    let other = encrypted_db("other-pwd");
    cleanup(&[&main, &other]);
    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    KeychainService::store_key_for(&other.enc, &other.key).unwrap();
    let (main_id, other_id) = (main.enc.key_id().unwrap(), other.enc.key_id().unwrap());

    // Decrypt the other database: its key goes, the main one stays.
    let backups = BackupService::new(
        other._dir.path().to_path_buf(),
        "treeline.duckdb".to_string(),
    );
    other.enc.decrypt("other-pwd", &backups).unwrap();
    KeychainService::forget_key(&other_id, &other.key).unwrap();
    assert_eq!(shared_value().as_deref(), Some(main.key.as_str()));
    assert!(
        keyring::Entry::new(TEST_SERVICE, &format!("{USER}-{other_id}"))
            .unwrap()
            .get_password()
            .is_err()
    );

    // Decrypt the main one: the shared entry holds exactly its key, so it goes.
    let backups = BackupService::new(
        main._dir.path().to_path_buf(),
        "treeline.duckdb".to_string(),
    );
    main.enc.decrypt("main-pwd", &backups).unwrap();
    KeychainService::forget_key(&main_id, &main.key).unwrap();
    assert_eq!(shared_value(), None);
    let _ = shared().delete_credential();
}

#[test]
fn re_encrypting_the_main_database_still_unlocks() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("old-pwd");
    cleanup(&[&main]);
    KeychainService::store_key_for(&main.enc, &main.key).unwrap();

    // Decrypt and encrypt again with a new password, without telling the
    // keychain (as a CLI session elsewhere might): the shared key is now stale.
    let dir = main._dir.path().to_path_buf();
    let backups = BackupService::new(dir.clone(), "treeline.duckdb".to_string());
    main.enc.decrypt("old-pwd", &backups).unwrap();
    main.enc.encrypt("new-pwd", &backups).unwrap();
    let new_key = main.enc.derive_key_for_connection("new-pwd").unwrap();
    assert_eq!(
        KeychainService::get_key_for(&main.enc),
        None,
        "stale key doesn't unlock"
    );

    KeychainService::store_key_for(&main.enc, &new_key).unwrap();
    assert_eq!(
        KeychainService::get_key_for(&main.enc).as_deref(),
        Some(new_key.as_str())
    );
    cleanup(&[&main]);
}

#[test]
fn a_broken_per_database_key_is_cleared() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    let other = encrypted_db("other-pwd");
    cleanup(&[&main, &other]);
    shared().set_password(&main.key).unwrap();
    let entry = keyring::Entry::new(
        TEST_SERVICE,
        &format!("{}-{}", USER, other.enc.key_id().unwrap()),
    )
    .unwrap();
    entry.set_password(&"0".repeat(64)).unwrap();

    assert_eq!(KeychainService::get_key_for(&other.enc), None);
    assert!(
        entry.get_password().is_err(),
        "its own broken entry is removed"
    );
    assert_eq!(shared_value().as_deref(), Some(main.key.as_str()));
    cleanup(&[&main, &other]);
}

#[test]
fn key_id_is_stable_and_not_secret() {
    let main = encrypted_db("main-pwd");
    let id = main.enc.key_id().unwrap();
    assert_eq!(id.len(), 16);
    assert_eq!(id, main.enc.key_id().unwrap());
    assert!(
        !main.key.contains(&id),
        "derived from the salt, not the key"
    );
    // Moving the folder keeps the identifier.
    let moved = TempDir::new().unwrap();
    for f in ["treeline.duckdb", "encryption.json"] {
        std::fs::copy(main._dir.path().join(f), moved.path().join(f)).unwrap();
    }
    let moved_enc = EncryptionService::new(
        moved.path().to_path_buf(),
        moved.path().join("treeline.duckdb"),
    );
    assert_eq!(moved_enc.key_id().unwrap(), id);
}

#[test]
fn checking_for_a_keychain_leaves_stored_keys_alone() {
    let _lock = KEYCHAIN_LOCK.lock().unwrap();
    require_keychain!();
    let main = encrypted_db("main-pwd");
    cleanup(&[&main]);

    assert!(KeychainService::is_available(), "with no key stored");
    KeychainService::store_key_for(&main.enc, &main.key).unwrap();
    assert!(KeychainService::is_available(), "with a key stored");
    assert_eq!(shared_value().as_deref(), Some(main.key.as_str()));

    cleanup(&[&main]);
}
