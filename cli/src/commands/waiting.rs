//! Syncing with a hub can need somebody to decide. For AIs: what there is to decide, and
//! the answer. On a hub, that's about the devices that told it they're stuck, and they get
//! the answer the next time they ask.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use treeline_core::services::hub_client::{
    ConflictResolution, Decided, Decision, PushOutcome, Waiting,
};
use treeline_core::services::HubClient;

use super::{get_context, get_treeline_dir};

/// More would only fill up the conversation.
const MAX_SHOWN: usize = 50;

/// The devices that can't sync until somebody decides, by their client id. Only in memory:
/// there are transactions in it, and the data of this hub can be encrypted. If the hub
/// restarts, they tell it again.
#[derive(Default)]
pub struct WaitingDevices(Mutex<HashMap<String, Device>>);

struct Device {
    name: String,
    since: DateTime<Utc>,
    waiting: Waiting,
    decision: Option<Decision>,
}

impl WaitingDevices {
    /// What a device says. With None, it doesn't wait anymore.
    pub fn told(&self, client_id: &str, name: Option<String>, waiting: Option<Waiting>) {
        let mut devices = self.0.lock().unwrap();
        let before = devices.remove(client_id);
        if let Some(waiting) = waiting {
            // It can say the same again. What was decided since, or didn't work, still counts.
            let device = match before {
                Some(before) if is_repeated(&before.waiting, &waiting) => before,
                before => Device {
                    name: name.unwrap_or_else(|| "a device without a name".to_string()),
                    since: before.map_or_else(Utc::now, |device| device.since),
                    waiting,
                    decision: None,
                },
            };
            devices.insert(client_id.to_string(), device);
        }
    }

    pub fn is_waiting(&self, client_id: &str) -> bool {
        self.0.lock().unwrap().contains_key(client_id)
    }

    pub fn decided(&self, client_id: &str) -> Option<Decided> {
        let devices = self.0.lock().unwrap();
        let device = devices.get(client_id)?;
        Some(Decided {
            decision: device.decision.clone()?,
            hub_hash: device.waiting.report.hub_hash.clone(),
            local_hash: device.waiting.local_hash.clone(),
        })
    }

    /// Forget those that aren't linked anymore.
    pub fn keep(&self, linked: &HashSet<String>) {
        self.0.lock().unwrap().retain(|id, _| linked.contains(id));
    }

    /// For the status, so that an AI mentions it
    pub fn names(&self) -> Vec<String> {
        let devices = self.0.lock().unwrap();
        let undecided = devices.values().filter(|d| d.decision.is_none());
        undecided.map(|d| d.name.clone()).collect()
    }

    pub fn list(&self) -> Value {
        let devices = self.0.lock().unwrap();
        let waiting: Vec<Value> = devices
            .values()
            .map(|device| {
                let mut said = describe(&device.name, &device.waiting);
                said["since"] = json!(device.since);
                said["decided"] = json!(device.decision);
                said
            })
            .collect();
        json!({ "waiting": waiting })
    }

    /// `hub_hash`: of the hub's database now
    pub fn decide(&self, args: &Value, hub_hash: Option<&str>) -> Result<Value, String> {
        let mut devices = self.0.lock().unwrap();
        let wanted = args.get("device").and_then(|v| v.as_str());
        let names: Vec<String> = devices.values().map(|d| d.name.clone()).collect();
        let mut found = devices
            .values_mut()
            .filter(|device| wanted.is_none_or(|name| name == device.name));
        let device = match (found.next(), found.next()) {
            (Some(device), None) => device,
            (None, _) if names.is_empty() => {
                return Ok(json!({"status": "nothing_to_decide"}));
            }
            _ => {
                return Err(format!(
                    "Say which device: {}. If two have the same name, decide it on the device.",
                    names.join(", ")
                ));
            }
        };
        let decision = read_decision(args, &device.waiting)?;
        if replaces_the_hub(&decision) && hub_hash != Some(&device.waiting.report.hub_hash) {
            return Err(
                "The hub's data changed since the device looked at it. Try again in a minute, \
                 and don't change anything until then."
                    .to_string(),
            );
        }
        device.decision = Some(decision);
        Ok(json!({
            "status": "waiting_for_device",
            "device": device.name,
            "note": "The device does it when it asks the hub the next time. That's within a minute \
                     if Treeline is open there, and otherwise when it's opened. Don't change \
                     anything until then, or it has to be decided again. It's done when \
                     hub_conflicts doesn't list the device anymore.",
        }))
    }
}

/// What this computer's sync is waiting for
pub fn list_here() -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let client = HubClient::new(get_treeline_dir());
    let waiting = client.waiting(&ctx, false).map_err(|e| format!("{e:#}"))?;
    let waiting: Vec<Value> = waiting
        .iter()
        .map(|w| describe("this computer", w))
        .collect();
    Ok(json!({ "waiting": waiting }))
}

pub fn decide_here(args: &Value) -> Result<Value, String> {
    let ctx = get_context().map_err(|e| e.to_string())?;
    let client = HubClient::new(get_treeline_dir());
    let waiting = client.waiting(&ctx, false).map_err(|e| format!("{e:#}"))?;
    let Some(waiting) = waiting else {
        return Ok(json!({"status": "nothing_to_decide"}));
    };
    let decision = read_decision(args, &waiting)?;
    let outcome = client.decide(&ctx, &decision);
    match outcome.map_err(|e| format!("{e:#}"))? {
        PushOutcome::CantMerge { .. } => {
            let waiting = client.waiting(&ctx, true).map_err(|e| format!("{e:#}"))?;
            Ok(json!({
                "status": "cant_merge",
                "waiting": waiting.iter().map(|w| describe("this computer", w)).collect::<Vec<_>>(),
            }))
        }
        PushOutcome::Conflict { .. } | PushOutcome::NoBaseSnapshot { .. } => {
            Err("Something changed in the meantime. Look at hub_conflicts again.".to_string())
        }
        _ => Ok(json!({"status": "done"})),
    }
}

fn is_repeated(before: &Waiting, now: &Waiting) -> bool {
    let about = |w: &Waiting| {
        let hashes = [w.report.hub_hash.clone(), w.local_hash.clone()];
        (hashes, w.is_whole_choice())
    };
    now.problem.is_none() && about(before) == about(now)
}

fn replaces_the_hub(decision: &Decision) -> bool {
    match decision {
        Decision::Merge { .. } => false,
        Decision::Replace { keep } => *keep == ConflictResolution::KeepLocal,
        Decision::Restore { .. } => true,
    }
}

fn describe(device: &str, waiting: &Waiting) -> Value {
    let report = &waiting.report;
    let mut said = json!({ "device": device });
    if let Some(choice) = &report.whole_choice {
        said["why"] = json!(match choice.synced_before {
            true => "Both the device and the hub changed since the last sync, and the changes can't be merged.",
            false => "Both the device and the hub have data, and haven't synced before.",
        });
        said["choices"] = json!([
            "keep: hub, replace: true (the device gets the hub's data)",
            "keep: device, replace: true (the hub gets the device's data)",
            "backup: <name> (the device and the hub both go back to that backup)",
        ]);
        said["device_has"] = json!(choice.local);
        said["hub_has"] = json!(choice.hub);
    } else {
        said["why"] = json!(
            "The device and the hub changed the same thing in different ways. Everything else is merged, whoever wins."
        );
        said["choices"] = json!([
            "keep: hub (the hub's version of these conflicts wins)",
            "keep: device (the device's version of these conflicts wins)",
        ]);
        let conflicts = report.tables.iter().flat_map(|table| {
            let conflicts = table.conflicts.iter();
            conflicts.map(|conflict| json!({"table": table.table, "conflict": conflict}))
        });
        said["conflicts"] = conflicts.take(MAX_SHOWN).collect();
        said["conflicts_in_all"] = json!(report.total_conflicts);
    }
    said["backups"] = json!(waiting.backups);
    if let Some(problem) = &waiting.problem {
        said["last_try_failed"] = json!(problem);
    }
    said
}

fn read_decision(args: &Value, waiting: &Waiting) -> Result<Decision, String> {
    let text = |name: &str| args.get(name).and_then(|v| v.as_str());
    let replace = args.get("replace").and_then(|v| v.as_bool()) == Some(true);
    let keep = match (text("keep"), text("backup")) {
        (Some("device"), None) => ConflictResolution::KeepLocal,
        (Some("hub"), None) => ConflictResolution::KeepHub,
        (None, Some(backup)) => {
            if !waiting.backups.iter().any(|b| b.name == backup) {
                return Err(format!(
                    "The device has no backup {backup}. hub_conflicts lists them."
                ));
            }
            let backup = backup.to_string();
            return Ok(Decision::Restore { backup });
        }
        _ => return Err("Give either keep (device or hub) or backup.".to_string()),
    };
    match (replace, waiting.is_whole_choice()) {
        (true, _) => Ok(Decision::Replace { keep }),
        (false, false) => Ok(Decision::Merge { winner: keep }),
        (false, true) => Err(
            "These can't be merged, so one side has to replace the other as a whole. If the \
             user agrees to that, call this again with replace: true."
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(hub_hash: &str, problem: Option<&str>) -> Waiting {
        serde_json::from_value(json!({
            "report": {
                "hub_hash": hub_hash, "local_only_changes": 0, "hub_only_changes": 0,
                "total_conflicts": 1, "tables": [],
            },
            "local_hash": "here", "backups": [], "problem": problem,
        }))
        .unwrap()
    }

    #[test]
    fn saying_the_same_again_changes_nothing() {
        let devices = WaitingDevices::default();
        let laptop = || Some("laptop".to_string());
        devices.told("1", laptop(), Some(waiting("a", None)));
        devices.decide(&json!({"keep": "hub"}), None).unwrap();
        devices.told("1", laptop(), Some(waiting("a", None)));
        assert!(devices.decided("1").is_some());

        // It didn't work, so it's a question again. Why stays until something changes.
        devices.told("1", laptop(), Some(waiting("a", Some("no space"))));
        assert!(devices.decided("1").is_none());
        devices.told("1", laptop(), Some(waiting("a", None)));
        assert!(devices.list().to_string().contains("no space"));
        devices.told("1", laptop(), Some(waiting("b", None)));
        assert!(!devices.list().to_string().contains("no space"));
        devices.told("1", laptop(), None);
        assert!(!devices.is_waiting("1"));
    }

    #[test]
    fn with_several_devices_it_has_to_say_which() {
        let devices = WaitingDevices::default();
        for name in ["laptop", "desktop"] {
            devices.told(name, Some(name.to_string()), Some(waiting("a", None)));
        }
        let refused = devices.decide(&json!({"keep": "device"}), None);
        assert!(refused.unwrap_err().contains("laptop"));
        let one = json!({"keep": "device", "device": "laptop"});
        devices.decide(&one, None).unwrap();
        assert!(devices.decided("laptop").is_some());
        assert!(devices.decided("desktop").is_none());
        assert_eq!(devices.names(), ["desktop"]);
        let only_laptop = HashSet::from(["laptop".to_string()]);
        devices.keep(&only_laptop);
        assert!(!devices.is_waiting("desktop"));
    }
}
