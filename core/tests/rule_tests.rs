//! Auto-tag rules, and what's synced from a bank connection.

use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use treeline_core::services::{
    AccountFields, AccountMode, AccountService, QueryService, RuleFields, SyncService, TagService,
    TransactionFields, TransactionService,
};
use treeline_core::DuckDbRepository;

fn database() -> (TempDir, Arc<DuckDbRepository>) {
    let dir = TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("data.duckdb"), None).unwrap();
    repo.ensure_schema().unwrap();
    (dir, Arc::new(repo))
}

fn rule(id: &str, condition: &str, tags: &[&str]) -> RuleFields {
    RuleFields {
        id: id.to_string(),
        name: format!("rule {id}"),
        sql_condition: condition.to_string(),
        display_conditions: None,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        enabled: true,
    }
}

#[test]
fn rules_are_saved_changed_and_deleted() {
    let (_dir, repo) = database();
    let service = TagService::new(repo.clone());
    for id in ["a", "it's", "c"] {
        service
            .save_rule(&rule(id, "amount < 0", &["x, y"]))
            .unwrap();
    }
    let changed = RuleFields {
        display_conditions: Some(json!({"logic": "all", "conditions": []})),
        ..rule("it's", "description = 'O''Neill'", &["kid's"])
    };
    service.save_rule(&changed).unwrap();
    service.delete_rule("a").unwrap();
    service
        .save_rule(&RuleFields {
            enabled: false,
            ..rule("d", "true", &[])
        })
        .unwrap();

    let sql = "SELECT rule_id, sort_order, enabled, display_conditions IS NULL
               FROM sys_transactions_rules ORDER BY sort_order";
    let rows = QueryService::new(repo.clone())
        .execute_sql(sql)
        .unwrap()
        .rows;
    let expected = [
        json!(["it's", 1, true, false]),
        json!(["c", 2, true, true]),
        json!(["d", 3, false, true]),
    ];
    assert_eq!(json!(rows), json!(expected));

    let enabled = repo.get_enabled_auto_tag_rules().unwrap();
    assert_eq!(enabled.len(), 2);
    assert_eq!(enabled[0].tags, ["kid's"]);
    assert_eq!(enabled[0].sql_condition, "description = 'O''Neill'");
    assert_eq!(enabled[1].tags, ["x, y"]);
}

#[test]
fn a_condition_can_tag_everything_there_is() {
    let (_dir, repo) = database();
    let account = AccountService::new(repo.clone())
        .create(AccountFields::new("Checking", None), "USD", None)
        .unwrap();
    let transactions = TransactionService::new(repo.clone());
    let ids = ["SHOP", "CAFE", "PAY"].map(|description| {
        let fields = TransactionFields {
            description: Some(description.to_string()),
            notes: None,
            amount: "-1".parse().unwrap(),
            transaction_date: "2026-04-01".parse().unwrap(),
            tags: vec![],
        };
        let tx = transactions.add(&account, fields).unwrap();
        tx.id.to_string()
    });
    transactions.delete(&ids[1..2]).unwrap();

    let service = TagService::new(repo.clone());
    let tags = ["a, b".to_string()];
    let condition = "description = 'SHOP' OR description = 'CAFE'";
    assert_eq!(service.tag_matching(condition, &tags).unwrap(), 1);
    assert_eq!(service.tag_matching(condition, &tags).unwrap(), 0, "again");
    assert_eq!(service.tag_matching("true", &tags).unwrap(), 1);
    assert_eq!(service.tag_matching("true", &[]).unwrap(), 0);
    assert!(service.tag_matching("no_such_column = 1", &tags).is_err());
    let deleted = repo.get_transaction_by_id(&ids[1]).unwrap().unwrap();
    assert!(deleted.tags.is_empty());
}

#[test]
fn changing_what_to_sync_leaves_other_settings_alone() {
    let (dir, repo) = database();
    let start = json!({"accessUrl": "x", "accountSettings": {"b": {"holdings": true}}});
    repo.upsert_integration("simplefin", &start).unwrap();
    let service = SyncService::new(repo.clone(), dir.path().to_path_buf());
    for (account, mode) in [
        ("a", AccountMode::Disabled),
        ("b", AccountMode::BalancesOnly),
        ("c", AccountMode::Disabled),
        ("c", AccountMode::Full),
    ] {
        service
            .set_account_mode("simplefin", account, mode)
            .unwrap();
    }
    service.set_paused("simplefin", true).unwrap();
    let settings = &repo.get_integrations().unwrap()[0].settings;
    let expected = json!({
        "accessUrl": "x",
        "paused": true,
        "accountSettings": {
            "a": {"balancesOnly": false, "disabled": true},
            "b": {"balancesOnly": true, "disabled": false, "holdings": true},
            "c": {"balancesOnly": false, "disabled": false},
        }
    });
    assert_eq!(settings, &expected);

    let missing = service.set_paused("lunchflow", true).unwrap_err();
    assert!(missing.to_string().contains("isn't connected"), "{missing}");
}
