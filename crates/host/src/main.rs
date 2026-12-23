use std::{path::PathBuf, process::ExitCode};

use host::{boot, builtin, discover, events_json, register_all, services, status_lines};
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
        "kv" => match rest.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["get", key] => match builtins.storage.get(key) {
                Some(value) => println!("{value}"),
                None => {
                    eprintln!("no value for `{key}`");
                    std::process::exit(1);
                }
            },
            ["set", key, value] => {
                builtins.storage.set(key, value)?;
                builtins
                    .log
                    .write("info", &format!("kv set {key}"))?;
                println!("{key} = {value}");
            }
            ["del", key] => {
                builtins.storage.remove(key)?;
                builtins
                    .log
                    .write("info", &format!("kv del {key}"))?;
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
