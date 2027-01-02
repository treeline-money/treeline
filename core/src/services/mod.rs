//! Service layer - business logic orchestration
//!
//! Services coordinate domain logic and port interactions. Each service
//! focuses on a specific use case or feature area.

mod account;
mod backup;
mod balance;
mod compact;
mod csv_file;
mod csv_layout;
mod demo;
mod doctor;
pub mod encryption;
pub mod holdings;
pub mod hub;
pub mod hub_client;
pub mod import;
mod import_file;
pub mod keychain;
mod merge;
pub mod migration;
pub mod oauth;
pub mod plugin;
pub mod plugin_parts;
pub mod plugin_permissions;
mod query;
pub mod replace_database;
mod status;
mod sync;
mod tag;
mod transaction;

pub use account::{AccountFields, AccountService};
pub use backup::BackupService;
pub use balance::{BackfillExecuteResult, BalanceService, BalanceSnapshotPreview};
pub use compact::CompactService;
pub use csv_layout::{CsvLayout, DetectedColumns};
pub use demo::DemoService;
pub use doctor::DoctorService;
pub use encryption::EncryptionService;
pub use holdings::{
    AllocationSnapshot, ClassWeight, ClassificationReport, ClassifiedValue, HeldSecurity,
    HoldingsAccount, HoldingsService, ASSET_CLASSES, REGIONAL_CLASSES, REGIONS,
};
pub use hub::{compute_file_hash, HubService, PushOutcome, SyncBundle};
pub use hub_client::HubClient;
pub use import::{ImportOptions, ImportResult, ImportService, NumberFormat, Signs};
pub use import_file::{HowToRead, Imported, IntoAccount};
pub use keychain::KeychainService;
pub use migration::{MigrationResult, MigrationService};
pub use plugin::{PluginInfo, PluginManifest, PluginResult, PluginService, UpdateInfo};
pub use plugin_parts::PluginParts;
pub use query::QueryService;
pub use status::{
    AccountSummary, DateRange, IntegrationStatus, StaleBalance, StatusService, StatusSummary,
    STALE_MANUAL_BALANCE_DAYS,
};
pub use sync::{AccountMode, HoldingsSyncSummary, SyncIssue, SyncService};
pub use tag::{AutoTagResult, RuleFailure, RuleFields, TagResult, TagResultEntry, TagService};
pub use transaction::{SplitPart, TagChange, TransactionFields, TransactionService};
