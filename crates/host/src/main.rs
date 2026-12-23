use std::{path::PathBuf, process::ExitCode};

use host::{
    HostError, MANIFEST_FILE, boot, builtin, diagnostics, discover, events_json, history, ops,
    register_all_with_state, services,
    signing::{parse_verifying_key, verify_manifest},
    status_lines,
    trust::TrustStore,
};
use kernel::{Manifest, PluginId, Registry};
use semver::Version;

const USAGE: &str = "\
rust-ai-shop - registry-only kernel host

usage:
  rust-ai-shop [--plugins DIR] [--data DIR] [command]
  rust-ai-shop verify --plugin DIR [--trusted-keys FILE]

commands:
  status            install built-ins, discover and start plugins, print status (default)
  events            same as status, then print lifecycle events as JSON lines
  list              print only the discovered manifests
  installed         print the installed plugins as a table (id, version, enabled)
  enable ID         re-enable a disabled plugin (next boot starts it)
  disable ID        disable a plugin without uninstalling it
  update --from DIR install or update a plugin from a directory, keeping its enabled flag
  log               print the built-in JSONL log
  kv                read/write the built-in storage: kv get KEY | kv set KEY VALUE | kv del KEY  verify            check one plugin's manifest: host_min, and its signature against
                    --trusted-keys (fail closed when the flag is given)
  history           print the operation history, newest first: history [--limit N]
  rollback          undo the last plugin operations: rollback [--steps N]
  doctor            check the installed plugins and exit non-zero on errors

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
    let mut plugin: Option<PathBuf> = None;
    let mut trusted_keys: Option<PathBuf> = None;
    let mut command = String::new();
    let mut rest: Vec<String> = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => plugins = args.next().ok_or("--plugins needs a directory")?.into(),
            "--data" => data = args.next().ok_or("--data needs a directory")?.into(),
            "--plugin" => plugin = Some(args.next().ok_or("--plugin needs a directory")?.into()),
            "--trusted-keys" => {
                trusted_keys = Some(args.next().ok_or("--trusted-keys needs a file")?.into())
            }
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

    // `verify` only reads one manifest; it needs no registry, data dir or boot.
    if command == "verify" {
        let directory = plugin.ok_or("verify needs --plugin DIR")?;
        return verify_plugin(&directory, trusted_keys.as_deref());
    }

    // These commands inspect or repair the plugins directory itself, so they
    // must run even when a manifest in it does not parse.
    match command.as_str() {
        "history" => return print_history(&plugins, &rest),
        "rollback" => return run_rollback(&plugins, &rest),
        "doctor" => return run_doctor(&plugins),
        _ => {}
    }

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

/// Check one plugin directory: parse the manifest, compare `host_min` with the
/// running host and check the signature.
///
/// With a trust store the check is fail-closed (unsigned or untrusted plugins
/// are refused). Without one the signature is verified against the key it
/// carries, which proves the manifest was not modified but not who signed it.
fn verify_plugin(
    directory: &std::path::Path,
    trusted_keys: Option<&std::path::Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = directory.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).map_err(|source| HostError::Io {
        path: path.clone(),
        source,
    })?;
    let manifest: Manifest = toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: path.clone(),
        source,
    })?;

    let host_version = Version::parse(env!("CARGO_PKG_VERSION"))?;
    manifest.check_host(&host_version)?;

    match trusted_keys {
        Some(file) => {
            let store = TrustStore::load(file)?;
            verify_manifest(&manifest, store.keys())?;
            println!(
                "{} v{}: signature ok ({} trusted key(s))",
                manifest.id,
                manifest.version,
                store.keys().len()
            );
        }
        None => {
            if let Some(signature) = &manifest.signature {
                let key = parse_verifying_key(&signature.public_key)?;
                verify_manifest(&manifest, std::slice::from_ref(&key))?;
                println!(
                    "{} v{}: signature ok for the embedded key (not trusted; pass --trusted-keys to check trust)",
                    manifest.id, manifest.version
                );
            } else {
                println!(
                    "{} v{}: unsigned (pass --trusted-keys to require a signature)",
                    manifest.id, manifest.version
                );
            }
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
