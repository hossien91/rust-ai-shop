use std::{path::PathBuf, process::ExitCode};

use host::{
    boot, builtin, discover, events_json, ops, register_all_with_state, services, status_lines,
};
use kernel::{PluginId, Registry};

const USAGE: &str = "\
rust-ai-shop - registry-only kernel host

usage:
  rust-ai-shop [--plugins DIR] [--data DIR] [command]

commands:
  status            install built-ins, discover and start plugins, print status (default)
  events            same as status, then print lifecycle events as JSON lines
  list              print only the discovered manifests
  installed         print the installed plugins as a table (id, version, enabled)
  enable ID         re-enable a disabled plugin (next boot starts it)
  disable ID        disable a plugin without uninstalling it
  update --from DIR install or update a plugin from a directory, keeping its enabled flag
  log               print the built-in JSONL log
  kv                read/write the built-in storage: kv get KEY | kv set KEY VALUE | kv del KEY

defaults: --plugins ./plugins  --data ./data
";

fn plugin_id(text: &str) -> Result<PluginId, Box<dyn std::error::Error>> {
    Ok(PluginId::new(text)?)
}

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

    // Commands that only touch the plugin directory on disk do not boot the
    // engine, exactly like `log` and `kv` below.
    match (command.as_str(), rest.as_slice()) {
        ("enable", [id]) | ("disable", [id]) => {
            let id = plugin_id(id)?;
            let enabled = command == "enable";
            let changed = ops::set_enabled(&plugins, &id, enabled)?;
            let action = if enabled { "enabled" } else { "disabled" };
            if changed {
                println!("{id}: {action}");
            } else {
                println!("{id}: already {action}");
            }
            return Ok(());
        }
        ("enable" | "disable", _) => {
            eprintln!("usage: {command} ID");
            std::process::exit(2);
        }
        ("update", rest) => {
            let mut source: Option<PathBuf> = None;
            let mut index = 0;
            while index < rest.len() {
                match rest[index].as_str() {
                    "--from" => {
                        source = Some(
                            rest.get(index + 1)
                                .ok_or("--from needs a directory")?
                                .clone()
                                .into(),
                        );
                        index += 2;
                    }
                    other => return Err(format!("unexpected argument `{other}`").into()),
                }
            }
            let source = source.ok_or("update needs --from DIR")?;
            let installed = ops::update_from_dir(&source, &plugins)?;
            println!(
                "{}: v{} ({})  {}",
                installed.id,
                installed.version,
                if installed.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                installed.path.display()
            );
            return Ok(());
        }
        ("installed", []) => {
            let installed = ops::list_installed(&plugins)?;
            println!("{:<20} {:<10} {:<8} PATH", "ID", "VERSION", "STATUS");
            for plugin in installed {
                println!(
                    "{:<20} {:<10} {:<8} {}",
                    plugin.id.as_str(),
                    plugin.version,
                    if plugin.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    plugin.path.display()
                );
            }
            return Ok(());
        }
        ("installed", _) => {
            eprintln!("usage: installed");
            std::process::exit(2);
        }
        _ => {}
    }

    let registry = Registry::new();
    let builtins = builtin::install(&registry, &data)?;
    let discovered = discover(&plugins)?;
    let state = ops::PluginStateFile::load(&plugins)?;
    register_all_with_state(&registry, &discovered, &state)?;

    match command.as_str() {
        "list" => {
            for plugin in &discovered {
                let enabled = state.enabled(&plugin.manifest.id);
                println!(
                    "{:<20} v{}  {}{}",
                    plugin.manifest.id.as_str(),
                    plugin.manifest.version,
                    plugin.directory.display(),
                    if enabled { "" } else { "  (disabled)" }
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
