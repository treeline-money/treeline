//! When both sides changed, a sync can need somebody to decide. That can happen on this
//! device, or through the hub: a device that's stuck tells its hub, and asks it for an
//! answer. That's how somebody who only talks to the hub can help it.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::*;
use crate::domain::BackupMetadata;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Decision {
    /// Merge, and this side wins what both changed.
    Merge { winner: ConflictResolution },
    /// One side replaces the other as a whole.
    Replace { keep: ConflictResolution },
    /// Both go back to a backup of this device.
    Restore { backup: String },
}

/// What a device that's stuck tells its hub
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Waiting {
    pub report: ConflictReport,
    /// Of this device's database
    pub local_hash: String,
    /// What it could go back to
    pub backups: Vec<BackupMetadata>,
    /// Why the last decision didn't work
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl Waiting {
    /// Whether one side has to replace the other. Otherwise, it's enough to say who wins.
    pub fn is_whole_choice(&self) -> bool {
        self.report.whole_choice.is_some()
    }
}

/// The hub's answer, and what it's about
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decided {
    pub decision: Decision,
    pub hub_hash: String,
    pub local_hash: String,
}

/// What the hub says when it's asked whether something's new
#[derive(Debug, Default, Deserialize)]
pub(super) struct HubSays {
    pub hash: Option<String>,
    /// Whether it knows that this device is stuck. None if it's too old to be told.
    #[serde(default)]
    pub waiting: Option<bool>,
    #[serde(default)]
    pub decided: Option<Decided>,
}

impl HubClient {
    pub fn decide(&self, ctx: &TreelineContext, decision: &Decision) -> Result<PushOutcome> {
        self.decide_if_still(ctx, decision, None)
    }

    /// The same, but the hub's data is only replaced if it still has this hash.
    fn decide_if_still(
        &self,
        ctx: &TreelineContext,
        decision: &Decision,
        hub_hash: Option<&str>,
    ) -> Result<PushOutcome> {
        let outcome = match decision {
            Decision::Merge { winner } => self.resolve_conflicts(ctx, *winner),
            Decision::Replace {
                keep: ConflictResolution::KeepHub,
            } => self.take_hub_data(),
            Decision::Replace {
                keep: ConflictResolution::KeepLocal,
            } => {
                self.check_hub_can_open_it(ctx)?;
                self.replace_hub_data(ctx, hub_hash)
            }
            Decision::Restore { backup } => self.restore_on_both(ctx, backup, hub_hash),
        }?;
        if !matches!(outcome, PushOutcome::CantMerge { .. }) {
            // If the hub doesn't hear it, it'll find out when this device asks again.
            let _ = self.tell_hub(None);
        }
        Ok(outcome)
    }

    fn restore_on_both(
        &self,
        ctx: &TreelineContext,
        backup: &str,
        hub_hash: Option<&str>,
    ) -> Result<PushOutcome> {
        self.check_hub_can_open_it(ctx)?;
        let backups = BackupService::new(self.treeline_dir.clone(), "treeline.duckdb".to_string());
        anyhow::ensure!(
            backups.opens_with(backup, ctx.repository.encryption_key())?,
            "This backup has a different password than your data now, so it can't be used \
             for this. Nothing was changed."
        );
        backups.restore(backup)?;
        // It can be from an older version.
        ctx.repository.ensure_schema()?;
        self.replace_hub_data(ctx, hub_hash)
    }

    fn replace_hub_data(
        &self,
        ctx: &TreelineContext,
        hub_hash: Option<&str>,
    ) -> Result<PushOutcome> {
        let mut hub = self.linked()?;
        ctx.compact_service.compact()?;
        ctx.repository.checkpoint()?;
        match self.upload(&mut hub, hub_hash)? {
            Upload::Accepted(outcome) => Ok(outcome),
            Upload::HubMoved { .. } => anyhow::bail!("The hub changed in the meantime"),
        }
    }

    /// Without the password of this device's data, the hub couldn't do anything with it.
    fn check_hub_can_open_it(&self, ctx: &TreelineContext) -> Result<()> {
        let key = ctx.repository.encryption_key();
        let hub_snap = self.download_hub_snapshot(&mut self.linked()?)?;
        anyhow::ensure!(
            hub_snap.is_none_or(|h| Contents::read(&h.db_path, key).is_some()),
            "The hub's data is encrypted with a password this device doesn't have, so the \
             hub couldn't open this device's data. Use 'tl hub push --force' to replace it \
             anyway."
        );
        Ok(())
    }

    /// What somebody needs to know to decide. None if there's nothing to decide.
    pub fn waiting(&self, ctx: &TreelineContext, one_side: bool) -> Result<Option<Waiting>> {
        let report = self.conflict_report(ctx, one_side)?;
        if report.total_conflicts == 0 && report.whole_choice.is_none() {
            return Ok(None);
        }
        let backups = BackupService::new(self.treeline_dir.clone(), "treeline.duckdb".to_string());
        Ok(Some(Waiting {
            report,
            local_hash: local_db_hash(&self.treeline_dir)?,
            backups: backups.list()?,
            problem: None,
        }))
    }

    /// Tell the hub that this device waits for a decision, or that it doesn't anymore.
    pub(super) fn tell_hub(&self, waiting: Option<&Waiting>) -> Result<()> {
        let hub = self.linked()?;
        self.http
            .post(format!("{}/api/waiting", hub.url))
            .header("Authorization", format!("Bearer {}", hub.access_token))
            .json(&waiting)
            .timeout(Duration::from_secs(30))
            .send()?
            .error_for_status()?;
        Ok(())
    }

    /// Do what somebody decided at the hub, for the watch loop. Not if it would replace
    /// something nobody has seen: then it's a new question.
    pub(super) fn do_decided(
        &self,
        ctx: &TreelineContext,
        decided: &Decided,
        hub_hash: Option<&str>,
        observer: &mut dyn WatchObserver,
    ) -> Went {
        let hub_is_the_same = hub_hash == Some(&decided.hub_hash);
        let same_here =
            || local_db_hash(&self.treeline_dir).is_ok_and(|hash| hash == decided.local_hash);
        let known = match &decided.decision {
            Decision::Merge { .. } => true,
            Decision::Replace {
                keep: ConflictResolution::KeepLocal,
            } => hub_is_the_same,
            Decision::Replace {
                keep: ConflictResolution::KeepHub,
            } => same_here(),
            Decision::Restore { .. } => hub_is_the_same && same_here(),
        };
        observer.on_event(WatchEvent::Pushing);
        let outcome = match known {
            true => self.decide_if_still(ctx, &decided.decision, Some(&decided.hub_hash)),
            false => Err(anyhow::anyhow!("The data changed in the meantime")),
        };
        // A restored backup is new data here as well.
        let outcome = match (outcome, &decided.decision) {
            (Ok(PushOutcome::Pushed { bytes, hash }), Decision::Restore { .. }) => {
                Ok(PushOutcome::TookHubData { bytes, hash })
            }
            (outcome, _) => outcome,
        };
        let problem = outcome.as_ref().err().map(|e| format!("{e:#}"));
        let one_side = matches!(outcome, Ok(PushOutcome::CantMerge { .. }));
        let went = self.report_outcome(outcome, observer);
        if problem.is_some() || one_side {
            let waiting = self.waiting(ctx, one_side).unwrap_or_default();
            let waiting = waiting.map(|waiting| Waiting { problem, ..waiting });
            let _ = self.tell_hub(waiting.as_ref());
        }
        went
    }

    pub(super) fn linked(&self) -> Result<HubConfig> {
        HubConfig::load(&self.treeline_dir)?
            .context("Not linked to a hub. Run 'tl hub link' first.")
    }
}
