//! What a plugin brings besides its page: tables, queries and commands.
//!
//! They're SQL files in the plugin's folder, and the manifest describes them:
//!
//! - `migrations/001_name.sql`: the plugin's tables. Each runs once, in order.
//! - `queries/<name>.sql`: only reads
//! - `commands/<name>.sql`: changes the plugin's own tables. With several statements, either
//!   all of them happen or none. `error('…')` in the SQL stops it, and people read the text.
//! - `INSTRUCTIONS.md`: for AIs and for `tl <plugin> --help`
//!
//! The app, `tl` and AIs all get them from here. All of it is optional.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use sqlparser::dialect::DuckDbDialect;
use sqlparser::tokenizer::{Token, Tokenizer};

use super::plugin::PluginManifest;
use super::plugin_permissions::{stays_in_database, validate_query_permissions, PluginContext};
use crate::adapters::duckdb::{DuckDbRepository, QueryResult};

/// The folders that belong to a plugin, next to its manifest and its page
pub const FOLDERS: [&str; 3] = ["migrations", "queries", "commands"];
pub const INSTRUCTIONS: &str = "INSTRUCTIONS.md";

/// Treeline fills these in for every query and command that uses them: today where it runs, and
/// the currency from Settings. If a plugin has a parameter with the same name, it gets that one, so
/// that there can be more of these later.
const ALWAYS_THERE: [&str; 2] = ["today", "currency"];

#[derive(Debug, Clone)]
pub struct PluginParts {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: Option<String>,
    schema: String,
    reads: Vec<String>,
    migrations: Vec<Migration>,
    pub abilities: BTreeMap<String, Ability>,
}

#[derive(Debug, Clone)]
struct Migration {
    version: i64,
    name: String,
    sql: String,
}

/// A query or a command
#[derive(Debug, Clone)]
pub struct Ability {
    pub description: String,
    pub params: BTreeMap<String, Param>,
    pub changes: bool,
    /// For a command: the query that answers it, so that nobody has to ask for the result.
    then: Option<String>,
    sql: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// For text: nothing else is allowed.
    #[serde(default)]
    pub choices: Vec<String>,
    /// For a list: what each entry can have. Without it, they're texts.
    #[serde(default)]
    pub fields: BTreeMap<String, Param>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Number,
    Date,
    Boolean,
    /// Several texts, and a `VARCHAR[]` in the SQL. With `fields`, it's JSON with a list of objects.
    List,
    Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Described {
    description: String,
    #[serde(default)]
    params: BTreeMap<String, Param>,
    #[serde(default)]
    then: Option<String>,
}

impl PluginParts {
    /// `None` if the plugin only has a page.
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        if !FOLDERS.iter().any(|folder| dir.join(folder).is_dir()) {
            return Ok(None);
        }
        let text = fs::read_to_string(dir.join("manifest.json"))?;
        let manifest: PluginManifest = serde_json::from_str(&text)?;
        let described: Value = serde_json::from_str(&text)?;
        let schema = manifest.schema_name();
        ensure!(is_name(&schema, '_'), "\"{schema}\" can't be a schema");

        let mut abilities = BTreeMap::new();
        for (folder, changes) in [("queries", false), ("commands", true)] {
            let mut described: BTreeMap<String, Described> = match described.get(folder) {
                Some(entries) => serde_json::from_value(entries.clone())
                    .with_context(|| format!("\"{folder}\" in manifest.json"))?,
                None => BTreeMap::new(),
            };
            let files = sql_files(&dir.join(folder))?;
            let without_file = described.keys().find(|name| !files.contains_key(*name));
            if let Some(name) = without_file {
                bail!("manifest.json describes {folder}/{name}.sql, but there's no such file");
            }
            for (name, sql) in files {
                let file = format!("{folder}/{name}.sql");
                ensure!(is_name(&name, '-'), "{file}: only a-z, 0-9 and - in names");
                let Some(about) = described.remove(&name) else {
                    bail!("{file} isn't described in manifest.json, under \"{folder}\"");
                };
                if let Some(then) = &about.then {
                    // The queries are there already, and they need nothing that isn't given.
                    let query: Option<&Ability> = abilities.get(then).filter(|_| changes);
                    let fits = query.is_some_and(|q| q.params.values().all(|p| p.optional));
                    ensure!(
                        fits,
                        "{file}: \"then\" has to be a query that needs nothing"
                    );
                }
                let ability = Ability {
                    description: about.description,
                    params: about.params,
                    changes,
                    then: about.then,
                    sql,
                };
                ability.check_params().with_context(|| file.clone())?;
                let taken = abilities.insert(name, ability).is_some();
                ensure!(!taken, "{file}: there's a query with the same name");
            }
        }

        let reads = manifest.permissions.get("read").and_then(|r| r.as_array());
        let reads = reads.into_iter().flatten();
        let parts = Self {
            id: manifest.id,
            name: manifest.name,
            description: manifest.description,
            instructions: fs::read_to_string(dir.join(INSTRUCTIONS)).ok(),
            schema,
            reads: reads.filter_map(|r| r.as_str().map(String::from)).collect(),
            migrations: migrations(&dir.join("migrations"))?,
            abilities,
        };
        for (name, ability) in &parts.abilities {
            parts.check_access(ability).with_context(|| name.clone())?;
        }
        for migration in &parts.migrations {
            let tables = validate_query_permissions(&migration.sql, &parts.may_use());
            let tables = tables.map_err(anyhow::Error::msg);
            tables.with_context(|| format!("The migration {}", migration.name))?;
        }
        Ok(Some(parts))
    }

    /// Everything in its own schema, and what it reads besides that
    fn may_use(&self) -> PluginContext {
        PluginContext {
            plugin_id: self.id.clone(),
            plugin_schema: self.schema.clone(),
            allowed_reads: self.reads.clone(),
            allowed_writes: vec![],
        }
    }

    /// Queries only read. Commands only change the plugin's own tables.
    fn check_access(&self, ability: &Ability) -> Result<()> {
        let sql = ability.statements(|_, _| "NULL".to_string())?.join(";\n");
        validate_query_permissions(&sql, &self.may_use()).map_err(anyhow::Error::msg)?;
        let inside = stays_in_database(&sql, false).map_err(anyhow::Error::msg)?;
        ensure!(inside, "it can only read and change data");
        let reads_only = crate::adapters::duckdb::is_read_only(&sql)?;
        ensure!(
            ability.changes || reads_only,
            "it's in queries/, but it changes something"
        );
        Ok(())
    }

    /// Create the plugin's tables, or whatever is new in them. The app remembers in the
    /// same table what has run, so it doesn't matter which of them comes first.
    pub fn set_up(&self, repository: &DuckDbRepository) -> Result<()> {
        let schema = &self.schema;
        let done = match repository.table_exists(&format!("{schema}.schema_migrations"))? {
            true => {
                let sql =
                    format!("SELECT coalesce(max(version), 0) FROM {schema}.schema_migrations");
                let rows = repository.execute_query(&sql)?.rows;
                rows[0][0].as_i64().unwrap_or(0)
            }
            false => 0,
        };
        let open: Vec<&Migration> = self
            .migrations
            .iter()
            .filter(|m| m.version > done)
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let mut script = format!(
            "BEGIN TRANSACTION;\nCREATE SCHEMA IF NOT EXISTS {schema};\n\
             CREATE TABLE IF NOT EXISTS {schema}.schema_migrations \
             (version INTEGER PRIMARY KEY, name VARCHAR NOT NULL, executed_at TIMESTAMP);\n"
        );
        for migration in open {
            let sql = migration.sql.trim().trim_end_matches(';');
            script += &format!(
                "{sql}\n;\nINSERT INTO {schema}.schema_migrations VALUES ({}, '{}', '{}');\n",
                migration.version,
                migration.name,
                chrono::Utc::now().format("%Y-%m-%d %H:%M:%S")
            );
        }
        script += "COMMIT;";
        let result = repository.execute_script(&script);
        result.with_context(|| format!("The tables of {} couldn't be created", self.name))
    }

    /// Run a query or a command. `given` has the parameters by name, and `currency` is the one
    /// from Settings.
    pub fn run(
        &self,
        repository: &DuckDbRepository,
        ability: &Ability,
        given: &Map<String, Value>,
        currency: &str,
    ) -> Result<QueryResult> {
        self.set_up(repository)?;
        let today = chrono::Local::now().date_naive();
        let statements = ability.bind(given, today, currency)?;
        if !ability.changes {
            let [(sql, values)] = statements.as_slice() else {
                bail!("A query is one statement");
            };
            let mut result = repository.execute_sql_with_params(sql, values)?;
            result.rows.iter_mut().flatten().for_each(unpack_json);
            return Ok(result);
        }
        let changed = repository.execute_all_with_params(&statements);
        let changed = changed.map_err(|e| match said_by_plugin(&format!("{e:#}")) {
            Some(text) => anyhow::anyhow!(text),
            None => e,
        })?;
        ensure!(changed > 0, "Nothing was changed, because nothing fits");
        if let Some(query) = ability.then.as_ref().and_then(|t| self.abilities.get(t)) {
            return self.run(repository, query, &Map::new(), currency);
        }
        Ok(QueryResult {
            columns: vec!["changed".to_string()],
            rows: vec![vec![changed.into()]],
            row_count: 1,
        })
    }
}

impl Ability {
    /// The statements, with something else in place of each `$param`
    fn statements(&self, mut replace: impl FnMut(usize, &str) -> String) -> Result<Vec<String>> {
        let dialect = DuckDbDialect {};
        let tokens = Tokenizer::new(&dialect, &self.sql)
            .with_unescape(false)
            .tokenize()?;
        let mut statements = vec![(String::new(), false)];
        for token in tokens {
            let at = statements.len() - 1;
            let (text, has_any) = &mut statements[at];
            match &token {
                Token::SemiColon => statements.push((String::new(), false)),
                Token::Placeholder(name) => *text += &replace(at, name.trim_start_matches('$')),
                other => {
                    *has_any |= !matches!(other, Token::Whitespace(_));
                    *text += &other.to_string();
                }
            }
        }
        let statements = statements.into_iter().filter(|(_, has_any)| *has_any);
        Ok(statements.map(|(text, _)| text).collect())
    }

    /// What the SQL uses has to be what the manifest says.
    fn check_params(&self) -> Result<()> {
        let mut used = BTreeSet::new();
        let statements = self.statements(|_, name| {
            used.insert(name.to_string());
            String::new()
        })?;
        ensure!(!statements.is_empty(), "there's nothing in it");
        ensure!(
            self.changes || statements.len() == 1,
            "a query is one statement"
        );
        for name in &used {
            let known = ALWAYS_THERE.contains(&name.as_str()) || self.params.contains_key(name);
            ensure!(known, "it uses ${name}, which manifest.json doesn't have");
        }
        for name in self.params.keys() {
            ensure!(is_name(name, '_'), "\"{name}\": only a-z, 0-9 and _");
            ensure!(
                used.contains(name),
                "manifest.json has \"{name}\", but the SQL doesn't use ${name}"
            );
        }
        Ok(())
    }

    fn bind(
        &self,
        given: &Map<String, Value>,
        today: chrono::NaiveDate,
        currency: &str,
    ) -> Result<Vec<(String, Vec<Value>)>> {
        if let Some(name) = given.keys().find(|name| !self.params.contains_key(*name)) {
            bail!("There's no \"{name}\" here");
        }
        let today = Value::String(today.to_string());
        let mut checked = BTreeMap::from([
            ("today", ("CAST(? AS DATE)", today)),
            ("currency", ("CAST(? AS VARCHAR)", currency.into())),
        ]);
        for (name, param) in &self.params {
            let value = param.check(name, given.get(name).unwrap_or(&Value::Null))?;
            checked.insert(name.as_str(), (param.sql(), value));
        }
        let mut values: BTreeMap<usize, Vec<Value>> = BTreeMap::new();
        let statements = self.statements(|at, name| {
            let (sql, value) = &checked[name];
            values.entry(at).or_default().push(value.clone());
            sql.to_string()
        })?;
        let with_values = statements.into_iter().enumerate();
        Ok(with_values
            .map(|(at, sql)| (sql, values.remove(&at).unwrap_or_default()))
            .collect())
    }
}

impl Param {
    /// What stands in the SQL for the value
    fn sql(&self) -> &'static str {
        match self.kind {
            Kind::Text => "CAST(? AS VARCHAR)",
            Kind::Number => "CAST(? AS DOUBLE)",
            Kind::Date => "CAST(? AS DATE)",
            Kind::Boolean => "CAST(? AS BOOLEAN)",
            Kind::List if self.fields.is_empty() => "CAST(CAST(? AS JSON) AS VARCHAR[])",
            Kind::List | Kind::Json => "CAST(? AS JSON)",
        }
    }

    /// One entry of a list with `fields`. What isn't there stays out.
    fn check_entry(&self, entry: &Value) -> Result<Value> {
        let given = entry
            .as_object()
            .context("it has to be a list of objects")?;
        if let Some(name) = given.keys().find(|name| !self.fields.contains_key(*name)) {
            let known: Vec<&str> = self.fields.keys().map(String::as_str).collect();
            bail!("there's no \"{name}\", only {}", known.join(", "));
        }
        let mut checked = Map::new();
        for (name, field) in &self.fields {
            let value = given.get(name).unwrap_or(&Value::Null);
            let value = match field.check(name, value)? {
                // In JSON, a list is a list.
                Value::String(text) if matches!(field.kind, Kind::List | Kind::Json) => {
                    serde_json::from_str(&text)?
                }
                value => value,
            };
            if !value.is_null() {
                checked.insert(name.clone(), value);
            }
        }
        Ok(checked.into())
    }

    fn check(&self, name: &str, value: &Value) -> Result<Value> {
        if value.is_null() {
            ensure!(self.optional, "\"{name}\" is missing");
            return Ok(Value::Null);
        }
        let text = value.as_str();
        let wrong = || format!("\"{name}\" has to be {}", self.kind.in_words());
        Ok(match self.kind {
            Kind::Text => {
                // An AI sends an age as a number, and that's fine.
                let number = value.as_number().map(|n| n.to_string());
                let text = text.or(number.as_deref()).with_context(wrong)?;
                let fits = self.choices.is_empty() || self.choices.iter().any(|c| c == text);
                ensure!(
                    fits,
                    "\"{name}\" has to be one of {}",
                    self.choices.join(", ")
                );
                Value::String(text.to_string())
            }
            Kind::Number => {
                let number = value.as_f64().or_else(|| text?.trim().parse().ok());
                let number = number.filter(|n| n.is_finite()).with_context(wrong)?;
                if let Some(min) = self.min {
                    ensure!(number >= min, "\"{name}\" has to be at least {min}");
                }
                if let Some(max) = self.max {
                    ensure!(number <= max, "\"{name}\" can't be more than {max}");
                }
                serde_json::json!(number)
            }
            Kind::Date => {
                let day = text.with_context(wrong)?;
                let day = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
                    .ok()
                    .with_context(wrong)?;
                Value::String(day.to_string())
            }
            Kind::Boolean => match (value, text) {
                (Value::Bool(_), _) => value.clone(),
                (_, Some("true")) => Value::Bool(true),
                (_, Some("false")) => Value::Bool(false),
                _ => bail!(wrong()),
            },
            Kind::List if self.fields.is_empty() => {
                let texts = value.as_array().with_context(wrong)?;
                ensure!(texts.iter().all(Value::is_string), wrong());
                Value::String(value.to_string())
            }
            Kind::List => {
                let parsed = text.and_then(|t| serde_json::from_str::<Value>(t).ok());
                let entries = parsed.as_ref().unwrap_or(value).as_array();
                let entries = entries.with_context(wrong)?.iter();
                let checked: Result<Vec<Value>> = entries.map(|e| self.check_entry(e)).collect();
                Value::String(Value::Array(checked.context(name.to_string())?).to_string())
            }
            // From `tl` it's text, and from an AI it can be the value itself.
            Kind::Json => match text {
                Some(text) => {
                    serde_json::from_str::<Value>(text).with_context(wrong)?;
                    Value::String(text.to_string())
                }
                None => Value::String(value.to_string()),
            },
        })
    }
}

impl Kind {
    pub fn in_words(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Number => "a number",
            Kind::Date => "a date like 2027-09-01",
            Kind::Boolean => "true or false",
            Kind::List => "a list of texts",
            Kind::Json => "JSON",
        }
    }
}

/// What a plugin's SQL says with `error('…')`, without what DuckDB puts around it
fn said_by_plugin(error: &str) -> Option<String> {
    let text = error.split_once("Invalid Input Error: ")?.1;
    let text = text.split(": Error code").next().unwrap_or(text).trim();
    Some(text.to_string()).filter(|t| !t.is_empty())
}

/// DuckDB gives JSON as text. Objects and lists of objects become what they are.
fn unpack_json(value: &mut Value) {
    let text = value.as_str().unwrap_or_default();
    if text.starts_with("{\"") || text.starts_with("[{\"") {
        if let Ok(json) = serde_json::from_str(text) {
            *value = json;
        }
    }
}

fn is_name(name: &str, also: char) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == also;
    name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(ok)
}

/// The SQL files in a folder, by name without .sql
fn sql_files(folder: &Path) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    if !folder.is_dir() {
        return Ok(files);
    }
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "sql") {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            files.insert(name.into_owned(), fs::read_to_string(&path)?);
        }
    }
    Ok(files)
}

/// `001_create_goals.sql` is version 1, and its name is "create_goals".
fn migrations(folder: &Path) -> Result<Vec<Migration>> {
    let mut found: Vec<Migration> = Vec::new();
    for (file, sql) in sql_files(folder)? {
        let parts = file.split_once('_');
        let parts = parts.and_then(|(number, name)| Some((number.parse::<i64>().ok()?, name)));
        let Some((version, name)) = parts.filter(|p| p.0 > 0 && is_name(p.1, '_')) else {
            bail!("migrations/{file}.sql has to be called like 001_create_goals.sql");
        };
        // The app runs each statement on its own, and reads it first.
        for statement in sql.split(';').filter(|s| !s.trim().is_empty()) {
            let inside = stays_in_database(statement, true).map_err(anyhow::Error::msg);
            let inside =
                inside.with_context(|| format!("migrations/{file}.sql doesn't work in the app"))?;
            ensure!(
                inside,
                "migrations/{file}.sql can only create and change tables and the like"
            );
        }
        let twice = found.iter().any(|m| m.version == version);
        ensure!(!twice, "There are two migrations with the number {version}");
        let name = name.to_string();
        found.push(Migration { version, name, sql });
    }
    found.sort_by_key(|m| m.version);
    Ok(found)
}
