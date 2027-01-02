//! `tl <plugin> <command>`, for what the installed plugins bring

use anyhow::Result;
use clap::{Arg, ArgAction, Command};
use serde_json::{Map, Value};

use super::{get_context, get_treeline_dir, query};
use treeline_core::services::plugin_parts::{Ability, Kind, PluginParts};
use treeline_core::services::PluginService;

fn installed(id: &str) -> Vec<PluginParts> {
    let service = PluginService::new(&get_treeline_dir());
    for (id, error) in service.complete(Some(id)) {
        eprintln!("A part of the plugin {id} couldn't be downloaded: {error:#}");
    }
    let (parts, broken) = service.parts();
    for (id, error) in broken.iter().filter(|b| b.0 == id) {
        eprintln!("The plugin {id} can't be used here: {error:#}");
    }
    parts
}

/// For `tl --help`. None if no plugin has any.
pub fn list() -> Option<String> {
    let (parts, _) = PluginService::new(&get_treeline_dir()).parts();
    let usable = parts.iter().filter(|p| !p.abilities.is_empty());
    let lines: Vec<String> = usable
        .map(|p| format!("  {:<11} {}", p.id, p.description))
        .collect();
    (!lines.is_empty()).then(|| format!("From your plugins:\n{}\n", lines.join("\n")))
}

/// False if there's no such plugin.
pub fn run(args: &[String]) -> Result<bool> {
    let Some(plugin) = installed(&args[0]).into_iter().find(|p| p.id == args[0]) else {
        return Ok(false);
    };
    let mut command = Command::new(plugin.id.clone())
        .bin_name(format!("tl {}", plugin.id))
        .about(plugin.description.clone())
        .subcommand_required(true)
        .arg_required_else_help(true);
    if let Some(instructions) = &plugin.instructions {
        command = command.after_long_help(instructions.clone());
    }
    for (name, ability) in &plugin.abilities {
        command = command.subcommand(as_command(name, ability));
    }

    let matches = command.get_matches_from(args);
    let (name, given) = matches.subcommand().expect("one is required");
    let ability = &plugin.abilities[name];
    let values: Map<String, Value> = ability
        .params
        .iter()
        .filter_map(|(name, about)| {
            let texts = given.get_many::<String>(name)?;
            let mut texts = texts.map(|text| Value::String(text.clone()));
            let value = match about.kind {
                Kind::List if about.fields.is_empty() => Value::Array(texts.collect()),
                _ => texts.next()?,
            };
            Some((name.clone(), value))
        })
        .collect();

    let context = get_context()?;
    let currency = &context.config.currency;
    let result = plugin.run(&context.repository, ability, &values, currency)?;
    let json = given.get_flag("json");
    if json {
        query::print_result(&result, "json")?;
    } else if result.columns == ["changed"] {
        println!("Done.");
    } else {
        query::print_rows(&result);
    }
    Ok(true)
}

fn as_command(name: &str, ability: &Ability) -> Command {
    let mut command = Command::new(name.to_string()).about(ability.description.clone());
    for (param, about) in &ability.params {
        let long = param.replace('_', "-");
        let mut help = about.description.clone();
        let kind = match about.kind {
            Kind::Text | Kind::Boolean => "",
            Kind::List if about.fields.is_empty() => "can be given several times",
            Kind::List => "JSON",
            other => other.in_words(),
        };
        if !kind.is_empty() {
            help = if help.is_empty() {
                kind.to_string()
            } else {
                format!("{help} ({kind})")
            };
        }
        if !about.choices.is_empty() {
            help = format!("{help} (one of {})", about.choices.join(", "));
        }
        let mut arg = Arg::new(param.clone())
            .long(long)
            .value_name(param.to_uppercase())
            .allow_negative_numbers(true)
            .display_order(usize::from(about.optional))
            .required(!about.optional);
        for (field, about) in &about.fields {
            let more = match about.kind {
                Kind::Text | Kind::Json => String::new(),
                kind => format!(" ({})", kind.in_words()),
            };
            help += &format!("\n  {field}{more}  {}", about.description);
        }
        arg = arg.help(help);
        if matches!(about.kind, Kind::List) && about.fields.is_empty() {
            arg = arg.action(ArgAction::Append);
        }
        if matches!(about.kind, Kind::Boolean) {
            arg = arg.value_name("true|false").num_args(0..=1);
            arg = arg.default_missing_value("true");
        }
        command = command.arg(arg);
    }
    let json = Arg::new("json").long("json").action(ArgAction::SetTrue);
    command.arg(json.help("Output as JSON"))
}
