//! Treeline Core - Business logic for personal finance management
//!
//! This crate implements the core domain logic following hexagonal architecture:
//!
//! - **domain**: Core business entities (Account, Transaction, etc.)
//! - **ports**: Trait definitions for external dependencies (Repository, DataProvider)
//! - **services**: Business logic orchestration
//! - **adapters**: Concrete implementations (DuckDB, SimpleFIN, etc.)

pub mod adapters;
pub mod config;
pub mod domain;
pub mod files;
pub mod migrations;
pub mod ports;
pub mod services;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use config::Config;
use services::*;

// Re-export commonly used types at crate root
pub use adapters::duckdb::{DuckDbRepository, QueryResult};
pub use domain::result::Error;
pub use domain::{
    Account, BackupMetadata, BalanceSnapshot, EncryptionMetadata, EncryptionStatus, Transaction,
};

/// Main context for Treeline operations
///
/// This is the primary entry point for all business logic. It holds
/// the database connection, configuration, and all services.
pub struct TreelineContext {
    pub config: Config,
    pub repository: Arc<DuckDbRepository>,
    pub status_service: StatusService,
    pub holdings_service: HoldingsService,
    pub sync_service: SyncService,
    pub query_service: QueryService,
    pub tag_service: TagService,
    pub backup_service: BackupService,
    pub compact_service: CompactService,
    pub doctor_service: DoctorService,
    pub encryption_service: EncryptionService,
    pub import_service: ImportService,
    pub balance_service: BalanceService,
    pub plugin_service: services::PluginService,
}

/// Delete the legacy structured-logging database.
///
/// The logging feature was removed in 26.8. Nothing writes `logs.duckdb` any
/// more, but installs that upgrade from an earlier version still carry one —
/// often hundreds of megabytes, since every write leaked DuckDB blocks that
/// were never reclaimed. Best-effort by design: a missing file, or a failed
/// unlink because another process still holds it open, must never block
/// startup. Anything left behind is retried on the next run.
fn remove_legacy_logs_db(treeline_dir: &Path) {
    for name in ["logs.duckdb", "logs.duckdb.wal", "logs.duckdb.lock"] {
        let _ = std::fs::remove_file(treeline_dir.join(name));
    }
}

impl TreelineContext {
    /// Create a new Treeline context
    pub fn new(treeline_dir: &Path, password: Option<&str>) -> Result<Self> {
        remove_legacy_logs_db(treeline_dir);

        let config = Config::load(treeline_dir)?;

        // Determine which database file to use
        let db_filename = if config.demo_mode {
            "demo.duckdb"
        } else {
            "treeline.duckdb"
        };

        let db_path = treeline_dir.join(db_filename);
        let repository = Arc::new(DuckDbRepository::new(&db_path, password)?);

        // Initialize schema. The accounts in demo mode are in US dollars.
        match config.demo_mode {
            true => repository.ensure_schema()?,
            false => repository.ensure_schema_with(&config.currency)?,
        }

        // Create services
        let status_service = StatusService::new(Arc::clone(&repository));
        let holdings_service = HoldingsService::new(Arc::clone(&repository));
        let sync_service = SyncService::new(Arc::clone(&repository), treeline_dir.to_path_buf());
        let query_service = QueryService::new(Arc::clone(&repository));
        let tag_service = TagService::new(Arc::clone(&repository));
        let backup_service = BackupService::new_with_repository(
            treeline_dir.to_path_buf(),
            db_filename.to_string(),
            Arc::clone(&repository),
        );
        let compact_service = CompactService::new(Arc::clone(&repository));
        let doctor_service =
            DoctorService::new(Arc::clone(&repository), treeline_dir.to_path_buf());
        let encryption_service =
            EncryptionService::new(treeline_dir.to_path_buf(), db_path.clone());
        let import_service =
            ImportService::new(Arc::clone(&repository), treeline_dir.to_path_buf());
        let balance_service = BalanceService::new(Arc::clone(&repository));
        let plugin_service = services::PluginService::new(treeline_dir);

        Ok(Self {
            config,
            repository,
            status_service,
            holdings_service,
            sync_service,
            query_service,
            tag_service,
            backup_service,
            compact_service,
            doctor_service,
            encryption_service,
            import_service,
            balance_service,
            plugin_service,
        })
    }
}
