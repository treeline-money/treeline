//! Encryption service integration tests
//!
//! Tests for EncryptionService: encrypt, decrypt, status, key derivation, error cases.
//! All tests use real DuckDB databases in TempDir (no demo databases).
//!
//! Run with: cargo test --test encryption_tests -- --nocapture

use tempfile::TempDir;

use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::{BackupService, EncryptionService};

// ============================================================================
// Test Helpers
// ============================================================================

/// Set up a test environment: creates a TempDir with a real DuckDB database
/// containing schema and sample data. Returns (temp_dir, encryption_service, backup_service).
fn setup_test_env() -> (TempDir, EncryptionService, BackupService) {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("treeline.duckdb");

    // Create a real database with schema and some data
    let repo = DuckDbRepository::new(&db_path, None).expect("Failed to create repository");
    repo.ensure_schema().expect("Failed to initialize schema");

    // Insert sample data into base tables (sys_accounts, sys_transactions)
    repo.execute_sql(
        "INSERT INTO sys_accounts (account_id, name, created_at, updated_at) \
         VALUES ('00000000-0000-0000-0000-000000000001', 'Test Checking', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    )
    .expect("Failed to insert test account");
    repo.execute_sql(
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, transaction_date, posted_date, created_at, updated_at) \
         VALUES ('00000000-0000-0000-0000-000000000010', '00000000-0000-0000-0000-000000000001', 42.50, '2024-06-15', '2024-06-15', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    )
    .expect("Failed to insert test transaction");

    // Drop the repo so the DB file is not locked
    drop(repo);

    let encryption_service = EncryptionService::new(temp_dir.path().to_path_buf(), db_path.clone());
    let backup_service =
        BackupService::new(temp_dir.path().to_path_buf(), "treeline.duckdb".to_string());

    (temp_dir, encryption_service, backup_service)
}

/// Verify that the database contains the expected sample data
fn verify_data_intact(db_path: &std::path::Path, encryption_key: Option<&str>) {
    let repo = DuckDbRepository::new(db_path, encryption_key).expect("Failed to open database");
    let result = repo
        .execute_query("SELECT name FROM sys_accounts WHERE account_id = '00000000-0000-0000-0000-000000000001'")
        .expect("Failed to query accounts");
    assert_eq!(result.row_count, 1, "Should find the test account");
    assert_eq!(
        result.rows[0][0],
        serde_json::json!("Test Checking"),
        "Account name should match"
    );

    let result = repo
        .execute_query("SELECT amount FROM sys_transactions WHERE transaction_id = '00000000-0000-0000-0000-000000000010'")
        .expect("Failed to query transactions");
    assert_eq!(result.row_count, 1, "Should find the test transaction");
}

// ============================================================================
// EncryptionService Tests
// ============================================================================

#[test]
fn test_encrypt_database() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();

    // Before encryption
    assert!(!encryption_service.is_encrypted().unwrap());

    // Encrypt
    let result = encryption_service.encrypt("test-password-123", &backup_service);
    assert!(result.is_ok(), "Encrypt should succeed: {:?}", result.err());
    let result = result.unwrap();
    assert!(result.encrypted, "Result should show encrypted=true");
    assert!(
        result.backup_name.is_none(),
        "It would be readable by anyone"
    );

    // After encryption
    assert!(
        encryption_service.is_encrypted().unwrap(),
        "is_encrypted() should return true"
    );

    // Verify encryption.json was created
    let enc_file = _temp_dir.path().join("encryption.json");
    assert!(enc_file.exists(), "encryption.json should be created");
}

#[test]
fn test_decrypt_database() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();
    let db_path = _temp_dir.path().join("treeline.duckdb");
    let password = "decrypt-test-pwd";

    // Encrypt first
    encryption_service
        .encrypt(password, &backup_service)
        .expect("Encrypt should succeed");
    assert!(encryption_service.is_encrypted().unwrap());

    // Verify data accessible with key
    let key_hex = encryption_service
        .derive_key_for_connection(password)
        .unwrap();
    verify_data_intact(&db_path, Some(&key_hex));

    // Decrypt
    let result = encryption_service.decrypt(password, &backup_service);
    assert!(result.is_ok(), "Decrypt should succeed: {:?}", result.err());
    let result = result.unwrap();
    assert!(!result.encrypted, "Result should show encrypted=false");
    assert!(result.backup_name.is_some(), "Should create a backup");

    // After decryption
    assert!(
        !encryption_service.is_encrypted().unwrap(),
        "is_encrypted() should return false"
    );

    // Verify encryption.json was removed
    let enc_file = _temp_dir.path().join("encryption.json");
    assert!(!enc_file.exists(), "encryption.json should be removed");

    // Verify data intact without encryption key
    verify_data_intact(&db_path, None);
}

#[test]
fn test_encrypt_already_encrypted() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();

    // Encrypt once
    encryption_service
        .encrypt("password1", &backup_service)
        .expect("First encrypt should succeed");

    // Try to encrypt again — should fail
    let result = encryption_service.encrypt("password2", &backup_service);
    assert!(result.is_err(), "Should not allow double encryption");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("already encrypted"),
        "Error should mention already encrypted"
    );
}

#[test]
fn test_decrypt_not_encrypted() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();

    // Try to decrypt a non-encrypted database
    let result = encryption_service.decrypt("password", &backup_service);
    assert!(
        result.is_err(),
        "Should not allow decrypting unencrypted DB"
    );
    assert!(
        result.unwrap_err().to_string().contains("not encrypted"),
        "Error should mention not encrypted"
    );
}

#[test]
fn test_derive_key_for_connection() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();
    let db_path = _temp_dir.path().join("treeline.duckdb");
    let password = "key-derivation-test";

    // Encrypt
    encryption_service
        .encrypt(password, &backup_service)
        .unwrap();

    // Derive key
    let key_hex = encryption_service.derive_key_for_connection(password);
    assert!(
        key_hex.is_ok(),
        "Key derivation should succeed: {:?}",
        key_hex.err()
    );
    let key_hex = key_hex.unwrap();

    // Key should be 64 hex chars (32 bytes)
    assert_eq!(key_hex.len(), 64, "Key should be 64 hex chars (256 bits)");

    // Use the derived key to open the encrypted database and run a query
    verify_data_intact(&db_path, Some(&key_hex));
}

#[test]
fn test_derive_key_not_encrypted() {
    let (_temp_dir, encryption_service, _backup_service) = setup_test_env();

    // Try to derive key for non-encrypted database
    let result = encryption_service.derive_key_for_connection("password");
    assert!(result.is_err(), "Should fail for non-encrypted database");
    assert!(result.unwrap_err().to_string().contains("not encrypted"));
}

#[test]
fn test_wrong_password() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();
    let db_path = _temp_dir.path().join("treeline.duckdb");

    // Encrypt with one password
    encryption_service
        .encrypt("correct-password", &backup_service)
        .unwrap();

    // Derive key with wrong password — key derivation itself succeeds
    // (Argon2 will produce a key from any password), but opening the DB should fail
    let wrong_key = encryption_service
        .derive_key_for_connection("wrong-password")
        .unwrap();

    // Attempting to open the database with the wrong key should fail
    let result = DuckDbRepository::new(&db_path, Some(&wrong_key));
    assert!(result.is_err(), "Opening with wrong key should fail");
}

#[test]
fn test_is_encrypted_no_metadata() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("treeline.duckdb");

    // Create a database but no encryption.json
    let repo = DuckDbRepository::new(&db_path, None).unwrap();
    repo.ensure_schema().unwrap();
    drop(repo);

    let encryption_service = EncryptionService::new(temp_dir.path().to_path_buf(), db_path);

    assert!(
        !encryption_service.is_encrypted().unwrap(),
        "Should return false when no encryption.json exists"
    );
}

#[test]
fn test_get_status_unencrypted() {
    let (_temp_dir, encryption_service, _backup_service) = setup_test_env();

    let status = encryption_service.get_status().unwrap();
    assert!(!status.encrypted, "Should report not encrypted");
    assert!(status.algorithm.is_none());
    assert!(status.version.is_none());
}

#[test]
fn test_get_status_encrypted() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();

    encryption_service
        .encrypt("status-test", &backup_service)
        .unwrap();

    let status = encryption_service.get_status().unwrap();
    assert!(status.encrypted, "Should report encrypted");
    assert_eq!(status.algorithm, Some("argon2id".to_string()));
    assert_eq!(status.version, Some(1));
}

#[test]
fn test_encrypt_decrypt_roundtrip_data_integrity() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();
    let db_path = _temp_dir.path().join("treeline.duckdb");
    let password = "roundtrip-test";

    // Verify data before encryption
    verify_data_intact(&db_path, None);

    // Encrypt
    encryption_service
        .encrypt(password, &backup_service)
        .unwrap();

    // Verify data after encryption (with key)
    let key_hex = encryption_service
        .derive_key_for_connection(password)
        .unwrap();
    verify_data_intact(&db_path, Some(&key_hex));

    // Decrypt
    encryption_service
        .decrypt(password, &backup_service)
        .unwrap();

    // Verify data after decryption (without key)
    verify_data_intact(&db_path, None);
}

#[test]
fn test_decrypt_wrong_password_fails() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();

    // Encrypt
    encryption_service
        .encrypt("correct-password", &backup_service)
        .unwrap();

    // Try to decrypt with wrong password — should fail with "Invalid password"
    let result = encryption_service.decrypt("wrong-password", &backup_service);
    assert!(result.is_err(), "Decrypt with wrong password should fail");
    assert!(
        result.unwrap_err().to_string().contains("Invalid password"),
        "Error should mention invalid password"
    );
}

#[test]
fn test_key_derivation_deterministic() {
    let (_temp_dir, encryption_service, backup_service) = setup_test_env();
    let password = "deterministic-test";

    encryption_service
        .encrypt(password, &backup_service)
        .unwrap();

    // Derive key twice with the same password — should produce identical keys
    let key1 = encryption_service
        .derive_key_for_connection(password)
        .unwrap();
    let key2 = encryption_service
        .derive_key_for_connection(password)
        .unwrap();

    assert_eq!(key1, key2, "Same password should derive same key");
}

/// Whether a database file, or the one in a backup, is encrypted
fn is_encrypted_file(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 21];
    let file = std::fs::File::open(path).unwrap();
    if path.extension().unwrap() == "zip" {
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut db = zip.by_name("treeline.duckdb").unwrap();
        db.read_exact(&mut header).unwrap();
    } else {
        std::io::BufReader::new(file)
            .read_exact(&mut header)
            .unwrap();
    }
    assert_eq!(&header[8..12], b"DUCK");
    header[20] & 1 == 1
}

#[test]
fn encrypting_leaves_nothing_readable_and_nothing_lost() {
    let (dir, encryption, backups) = setup_test_env();
    let dir = dir.path();
    let db = dir.join("treeline.duckdb");
    let hub_copy = dir.join(".treeline.base.duckdb");
    std::fs::write(dir.join("settings.json"), r#"{"plugins": {"kept": 1}}"#).unwrap();

    let zip = backups.create(None).unwrap().name;
    backups.restore(&zip).unwrap(); // Makes one of its own first
    std::fs::copy(&db, dir.join("backups/treeline-2025-01-02T03-04-05.duckdb")).unwrap();
    std::fs::copy(&db, &hub_copy).unwrap();
    let before = backups.list().unwrap();
    assert_eq!(before.len(), 3);

    let result = encryption.encrypt("a password", &backups).unwrap();
    assert!(result.unencrypted_backups.is_empty());

    let key = encryption.derive_key_for_connection("a password").unwrap();
    assert!(is_encrypted_file(&hub_copy));
    verify_data_intact(&hub_copy, Some(&key));
    let after = backups.list().unwrap();
    assert_eq!(after.len(), 3, "only the readable new one is gone");
    for (backup, older) in after.iter().zip(&before) {
        assert_eq!(backup.created_at, older.created_at);
        let path = dir.join("backups").join(&backup.name);
        assert!(is_encrypted_file(&path), "{}", backup.name);
    }
    for entry in std::fs::read_dir(dir.join("backups")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(after.iter().any(|b| b.name == name), "left behind: {name}");
    }

    // And they can still be restored, with the same password.
    for backup in &after {
        std::fs::remove_file(&db).unwrap();
        std::fs::remove_file(dir.join("encryption.json")).unwrap();
        backups.restore(&backup.name).unwrap();
        let key = encryption.derive_key_for_connection("a password").unwrap();
        encryption.validate_key(&key).unwrap();
        verify_data_intact(&db, Some(&key));
    }

    encryption.decrypt("a password", &backups).unwrap();
    assert!(!is_encrypted_file(&hub_copy));
    verify_data_intact(&hub_copy, None);
}

#[test]
fn a_backup_that_cant_be_encrypted_is_reported() {
    let (dir, encryption, backups) = setup_test_env();
    let damaged = "treeline-2025-01-02T03-04-05-000000.zip";
    backups.create(None).unwrap();
    std::fs::write(dir.path().join("backups").join(damaged), "not a zip").unwrap();

    let result = encryption.encrypt("a password", &backups).unwrap();
    assert_eq!(result.unencrypted_backups, [damaged]);
    assert_eq!(backups.list().unwrap().len(), 2);
}

#[test]
fn whats_left_of_an_unfinished_backup_is_cleaned_up() {
    let (dir, _, backups) = setup_test_env();
    let folder = dir.path().join("backups");
    std::fs::create_dir_all(folder.join(".unfinished-1")).unwrap();
    std::fs::write(folder.join(".unfinished-1/treeline.duckdb"), "x").unwrap();
    std::fs::write(folder.join(".unfinished-2"), "x").unwrap();
    assert!(backups.list().unwrap().is_empty());

    backups.create(None).unwrap();
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

/// They were taken for new each time, so they were never cleaned up and pushed
/// out newer backups.
#[test]
fn backups_made_before_a_restore_get_old_too() {
    let (dir, _, backups) = setup_test_env();
    let first = backups.create(None).unwrap().name;
    backups.restore(&first).unwrap();
    let old = "treeline-pre-restore-2025-01-02T03-04-05-000000.zip";
    std::fs::copy(
        dir.path().join("backups").join(&first),
        dir.path().join("backups").join(old),
    )
    .unwrap();
    let names = || -> Vec<String> {
        let list = backups.list().unwrap();
        list.into_iter().map(|b| b.name).collect()
    };
    assert_eq!(names().last().unwrap(), old);
    backups.create(Some(3)).unwrap();
    assert!(!names().contains(&old.to_string()));
    assert_eq!(names().len(), 3);
}

/// People and plugins add their own tables and views, in ways the schema doesn't.
#[test]
fn everything_people_add_survives_encrypting_and_decrypting() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    let repo = DuckDbRepository::new(&db_path, None).unwrap();
    for sql in [
        // Views built on views that sort after them, also in another schema
        "CREATE SCHEMA my_reports",
        "CREATE VIEW my_reports.zz_spending AS SELECT * FROM transactions WHERE amount > 0",
        "CREATE VIEW my_reports.aa_total AS SELECT sum(amount) AS total FROM my_reports.zz_spending",
        "CREATE VIEW aa_total AS SELECT * FROM my_reports.aa_total",
        // A view left behind by a table that's gone
        "CREATE TABLE gone (a INTEGER)",
        "CREATE VIEW leftover AS SELECT * FROM gone",
        "DROP TABLE gone",
        // Linked tables, with the one pointed to sorting last
        "CREATE TABLE z_goals (id INTEGER PRIMARY KEY, name VARCHAR)",
        "CREATE TABLE m_steps (id INTEGER PRIMARY KEY, goal INTEGER REFERENCES z_goals (id))",
        "CREATE TABLE a_notes (step INTEGER REFERENCES m_steps (id), note VARCHAR)",
        "INSERT INTO z_goals VALUES (1, 'New roof')",
        "INSERT INTO m_steps VALUES (7, 1)",
        "INSERT INTO a_notes VALUES (7, ''), (7, NULL), (7, 'NULL'), (7, 'a;\nb \"c\", ü🍔')",
        "CREATE SEQUENCE my_numbers",
        "SELECT nextval('my_numbers')",
        "CREATE INDEX my_index ON z_goals (name)",
    ] {
        repo.execute_sql(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    drop(repo);

    let check = |key: Option<&str>, step: &str| {
        verify_data_intact(&db_path, key);
        let repo = DuckDbRepository::new(&db_path, key).unwrap();
        let first = |sql: &str| {
            let result = repo
                .execute_query(sql)
                .unwrap_or_else(|e| panic!("{step}, {sql}: {e}"));
            result.rows[0][0].clone()
        };
        assert_eq!(first("SELECT total::DOUBLE FROM aa_total"), 42.5, "{step}");
        assert_eq!(
            first("SELECT string_agg(coalesce(note, '<none>'), '|') FROM a_notes"),
            "|<none>|NULL|a;\nb \"c\", ü🍔",
            "{step}"
        );
        assert_eq!(
            first("SELECT count(*) FROM duckdb_views() WHERE view_name = 'leftover'"),
            1,
            "{step}"
        );
        assert_eq!(
            first("SELECT count(*) FROM duckdb_indexes() WHERE index_name = 'my_index'"),
            1,
            "{step}"
        );
    };

    encryption.encrypt("a password", &backups).unwrap();
    let key = encryption.derive_key_for_connection("a password").unwrap();
    check(Some(&key), "encrypted");
    encryption.decrypt("a password", &backups).unwrap();
    check(None, "decrypted");

    let repo = DuckDbRepository::new(&db_path, None).unwrap();
    let next = repo.execute_sql("SELECT nextval('my_numbers')").unwrap();
    assert_eq!(next.rows[0][0], 2, "the sequence carries on counting");

    let left_behind: Vec<_> = std::fs::read_dir(temp_dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(".new"))
        .collect();
    assert!(left_behind.is_empty(), "{left_behind:?}");
}

/// DuckDB can't copy a table with rows that point to other rows in it.
#[test]
fn a_database_that_cant_be_copied_is_left_alone() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    let repo = DuckDbRepository::new(&db_path, None).unwrap();
    for sql in [
        "CREATE TABLE tree (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES tree (id))",
        "INSERT INTO tree VALUES (1, NULL)",
        "INSERT INTO tree VALUES (2, 1)",
        "CHECKPOINT",
    ] {
        repo.execute_sql(sql).unwrap();
    }
    drop(repo);
    let before = std::fs::read(&db_path).unwrap();

    assert!(encryption.encrypt("a password", &backups).is_err());

    assert!(!encryption.is_encrypted().unwrap());
    assert!(
        before == std::fs::read(&db_path).unwrap(),
        "the file changed"
    );
    assert!(!db_path.with_extension("duckdb.new").exists());
    verify_data_intact(&db_path, None);
}

/// On Windows, DuckDB keeps a file open after failing to open it, so a mistyped
/// password used to leave the database unusable until Treeline restarted.
#[test]
fn failed_attempts_to_open_the_database_do_no_harm() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    encryption.encrypt("a password", &backups).unwrap();
    let key = encryption.derive_key_for_connection("a password").unwrap();
    let wrong = encryption.derive_key_for_connection("another").unwrap();

    assert!(encryption.validate_key(&wrong).is_err());
    assert!(DuckDbRepository::new(&db_path, Some(&wrong)).is_err());
    assert!(DuckDbRepository::new(&db_path, None).is_err());
    assert!(encryption.decrypt("another", &backups).is_err());

    encryption.validate_key(&key).unwrap();
    let repo = DuckDbRepository::new(&db_path, Some(&key)).unwrap();
    repo.execute_sql("UPDATE sys_accounts SET name = 'Test Checking'")
        .unwrap();
    verify_data_intact(&db_path, Some(&key));

    // Replacing the file needs it closed too.
    encryption.decrypt("a password", &backups).unwrap();
    assert!(DuckDbRepository::new(&db_path, Some(&key)).is_err());
    verify_data_intact(&db_path, None);
}

// ============================================================================
// Other parts of Treeline using the database meanwhile
// ============================================================================

/// Save transactions as fast as possible while `during` runs, the way a sync
/// or an AI app might. Returns how many were reported as saved.
fn save_transactions_during(
    db_path: &std::path::Path,
    encryption_key: Option<String>,
    during: impl FnOnce(),
) -> i64 {
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

    /// Stops the saving even if `during` panics. Otherwise the scope waits forever.
    struct StopOnDrop<'a>(&'a AtomicBool);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let (stop, saved) = (AtomicBool::new(false), AtomicI64::new(0));
    std::thread::scope(|scope| {
        let _stop = StopOnDrop(&stop);
        let saving = scope.spawn(|| {
            let repo = DuckDbRepository::new(db_path, encryption_key.as_deref()).unwrap();
            while !stop.load(Ordering::Relaxed) {
                let insert = repo.execute_sql(
                    "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, \
                     transaction_date, posted_date, created_at, updated_at) \
                     VALUES (uuid(), '00000000-0000-0000-0000-000000000001', 1, 'saved meanwhile', \
                     '2024-06-16', '2024-06-16', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
                );
                match insert {
                    Ok(_) => saved.fetch_add(1, Ordering::Relaxed),
                    // Refused, because the database changed under it. Nothing was lost.
                    Err(_) => break,
                };
            }
        });
        while saved.load(Ordering::Relaxed) < 3 {
            assert!(!saving.is_finished(), "couldn't save any transactions");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        during();
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    saved.load(Ordering::Relaxed)
}

fn count_saved_meanwhile(db_path: &std::path::Path, encryption_key: Option<&str>) -> i64 {
    let repo = DuckDbRepository::new(db_path, encryption_key).unwrap();
    let result = repo
        .execute_query(
            "SELECT count(*) FROM sys_transactions WHERE description = 'saved meanwhile'",
        )
        .unwrap();
    result.rows[0][0].as_i64().unwrap()
}

#[test]
fn nothing_saved_while_encrypting_is_lost() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");

    let saved = save_transactions_during(&db_path, None, || {
        encryption.encrypt("a password", &backups).unwrap();
    });

    let key = encryption.derive_key_for_connection("a password").unwrap();
    assert_eq!(count_saved_meanwhile(&db_path, Some(&key)), saved);
    verify_data_intact(&db_path, Some(&key));
}

#[test]
fn nothing_saved_while_decrypting_is_lost() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    encryption.encrypt("a password", &backups).unwrap();
    let key = encryption.derive_key_for_connection("a password").unwrap();

    let saved = save_transactions_during(&db_path, Some(key), || {
        encryption.decrypt("a password", &backups).unwrap();
    });

    assert_eq!(count_saved_meanwhile(&db_path, None), saved);
    verify_data_intact(&db_path, None);
}

/// Restoring a backup from before encryption can be undone: the safety copy it
/// makes has to include what's needed to unlock the encrypted database.
#[test]
fn going_back_to_an_unencrypted_backup_can_be_undone() {
    let (temp_dir, encryption, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    // Encrypting takes care of the backups that are there, so this one has to
    // come from somewhere else.
    let before_encryption = backups.create(None).unwrap().name;
    let path = temp_dir.path().join("backups").join(&before_encryption);
    let copy = std::fs::read(&path).unwrap();
    encryption.encrypt("a password", &backups).unwrap();
    std::fs::write(&path, copy).unwrap();

    backups.restore(&before_encryption).unwrap();
    assert!(!encryption.is_encrypted().unwrap());
    verify_data_intact(&db_path, None);

    let safety_copy = std::fs::read_dir(temp_dir.path().join("backups"))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .find(|name| name.contains("pre-restore"))
        .unwrap();
    backups.restore(&safety_copy).unwrap();
    let key = encryption.derive_key_for_connection("a password").unwrap();
    verify_data_intact(&db_path, Some(&key));
}

/// The app makes a backup before every sync, and can be asked for one meanwhile.
#[test]
fn a_backup_made_while_saving_is_complete() {
    let (temp_dir, _, backups) = setup_test_env();
    let db_path = temp_dir.path().join("treeline.duckdb");
    let mut names = Vec::new();
    save_transactions_during(&db_path, None, || {
        for _ in 0..40 {
            names.push(backups.create(None).unwrap().name);
        }
    });

    for name in names {
        let copy = tempfile::TempDir::new().unwrap();
        let zip = std::fs::File::open(temp_dir.path().join("backups").join(&name)).unwrap();
        zip::ZipArchive::new(zip)
            .unwrap()
            .extract(copy.path())
            .unwrap();
        verify_data_intact(&copy.path().join("treeline.duckdb"), None);
    }
}
