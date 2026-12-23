use std::{path::PathBuf, process::ExitCode};

use host::{
    HostError, boot, builtin, diagnostics, discover, events_json, history, register_all, services,
    status_lines,
};
use kernel::Registry;

const USAGE: &str = "\
rust-ai-shop - registry-only kernel host

usage:
  rust-ai-shop [--plugins DIR] [--data DIR] [command]

commands:
  status   install built-ins, discover and start plugins, print status (default)
  events   same as status, then print lifecycle events as JSON lines
  list     print only the discovered manifests
  log      print the built-in JSONL log
  kv       read/write the built-in storage: kv get KEY | kv set KEY VALUE | kv del KEY
  history  print the operation history, newest first: history [--limit N]
  rollback undo the last plugin operations: rollback [--steps N]
  doctor   check the installed plugins and exit non-zero on errors

defaults: --plugins ./plugins  --data ./data
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut plugins = PathBuf::from("plugins");
    let mut data = PathBuf::from("data");
    let mut command = String::new();
    let mut rest: Vec<String> = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => plugins = args.next().ok_or("--plugins needs a directory")?.into(),
            "--data" => data = args.next().ok_or("--data needs a directory")?.into(),
            "-h" | "--help" | "help" => {
                print!("{USAGE}");
                return Ok(());
            }
            other if command.is_empty() => command = other.to_owned(),
            other => rest.push(other.to_owned()),
        }
    }
    let command = if command.is_empty() {
        "status".to_owned()
    } else {
        command
    };

    // These commands inspect or repair the plugins directory itself, so they
    // must run even when a manifest in it does not parse.
    match command.as_str() {
        "history" => return print_history(&plugins, &rest),
        "rollback" => return run_rollback(&plugins, &rest),
        "doctor" => return run_doctor(&plugins),
        _ => {}
    }

    let registry = Registry::new();
    let builtins = builtin::install(&registry, &data)?;
    let discovered = discover(&plugins)?;
    register_all(&registry, &discovered)?;

    match command.as_str() {
        "list" => {
            for plugin in &discovered {
                println!(
                    "{:<20} v{}  {}",
                    plugin.manifest.id,
                    plugin.manifest.version,
                    plugin.directory.display()
                );
            }
        }
        "log" => match std::fs::read_to_string(builtins.log.path()) {
            Ok(text) => print!("{text}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        },
        "kv" => match rest
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["get", key] => match builtins.storage.get(key) {
                Some(value) => println!("{value}"),
                None => {
                    eprintln!("no value for `{key}`");
                    std::process::exit(1);
                }
            },
            ["set", key, value] => {
                builtins.storage.set(key, value)?;
                builtins.log.write("info", &format!("kv set {key}"))?;
                println!("{key} = {value}");
            }
            ["del", key] => {
                builtins.storage.remove(key)?;
                builtins.log.write("info", &format!("kv del {key}"))?;
                println!("deleted {key}");
            }
            _ => {
                eprintln!("usage: kv get KEY | kv set KEY VALUE | kv del KEY");
                std::process::exit(2);
            }
        },
        "status" | "events" => {
            let started = boot(&registry)?;
            for line in status_lines(&registry) {
                println!("{line}");
            }
            for service in services(&registry) {
                println!(
                    "service {:<16} v{}  <- {}",
                    service.name, service.version, service.provider
                );
            }
            eprintln!(
                "started {} plugin(s); data in {}",
                started.len(),
                data.display()
            );
            if command == "events" {
                for event in events_json(&registry.drain_events()) {
                    println!("{event}");
                }
            }
        }
        other => {
            eprintln!("unknown command `{other}`\n\n{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}

/// Parse `--flag N` and `--flag=N` options (default when absent).
fn parse_limit(args: &[String], flag: &str, default: usize) -> Result<usize, String> {
    let mut limit = default;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(value) = arg
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
        {
            limit = value
                .parse()
                .map_err(|_| format!("{flag} needs a number, got `{value}`"))?;
        } else if arg == flag {
            index += 1;
            let value = args
                .get(index)
                .ok_or_else(|| format!("{flag} needs a number"))?;
            limit = value
                .parse()
                .map_err(|_| format!("{flag} needs a number, got `{value}`"))?;
        } else {
            return Err(format!("unexpected argument `{arg}`"));
        }
        index += 1;
    }
    Ok(limit)
}

fn describe(entry: &history::Entry) -> String {
    let from = entry
        .from_version
        .as_ref()
        .map_or_else(|| "-".to_owned(), ToString::to_string);
    let to = entry
        .to_version
        .as_ref()
        .map_or_else(|| "-".to_owned(), ToString::to_string);
    let backup = entry
        .backup
        .as_ref()
        .map_or_else(|| "-".to_owned(), |path| path.display().to_string());
    format!(
        "{}  {:<9} {:<20} {} -> {}  backup={}  actor={}",
        entry.at, entry.op, entry.plugin, from, to, backup, entry.actor
    )
}

fn print_history(
    plugins: &std::path::Path,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let limit = parse_limit(args, "--limit", 0)?;
    let history = history::History::open(plugins)?;
    for entry in history.entries(limit) {
        println!("{}", describe(&entry));
    }
    Ok(())
}

fn run_rollback(
    plugins: &std::path::Path,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let steps = parse_limit(args, "--steps", 1)?;
    match history::rollback(plugins, steps) {
        Ok(done) => {
            for entry in &done {
                println!("{}", describe(entry));
            }
            eprintln!("rolled back {} entr(y/ies)", done.len());
            Ok(())
        }
        Err(error) => {
            if let HostError::Rollback { done, .. } = &error {
                for entry in done {
                    println!("{}", describe(entry));
                }
                eprintln!("rolled back {} entr(y/ies) before stopping", done.len());
            }
            Err(error.into())
        }
    }
}

fn run_doctor(plugins: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let report = diagnostics::diagnose(plugins);
    for issue in &report.issues {
        let plugin = issue
            .plugin
            .as_ref()
            .map_or_else(|| "-".to_owned(), ToString::to_string);
        println!(
            "{:<8} {:<6} {:<20} {}",
            issue.severity.as_str(),
            issue.code,
            plugin,
            issue.message
        );
    }
    if report.ok() {
        eprintln!("doctor: ok ({} warning(s))", report.warnings());
        Ok(())
    } else {
        eprintln!(
            "doctor: {} error(s), {} warning(s)",
            report.errors(),
            report.warnings()
        );
        std::process::exit(1);
    }
}
