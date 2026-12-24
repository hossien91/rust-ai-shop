use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use host::{
    HostError, MANIFEST_FILE, boot, builtin, config, diagnostics, discover, events_json, history,
    installer, ops, register_all_with_state,
    runtime::BuiltinsServices,
    secrets::{EnvSecrets, Secrets, UnavailableSecrets},
    services,
    sidecar::SidecarRuntime,
    signing::{parse_verifying_key, verify_manifest},
    status_lines,
    trust::TrustStore,
};
use kernel::{Capability, Manifest, PluginId, Registry};
use plugin_sdk::{Module, PluginInstance, RuntimeServices, Sandbox, SidecarModule};
use semver::Version;

const USAGE: &str = "\
rust-ai-shop - registry-only kernel host

usage:
  rust-ai-shop [--plugins DIR] [--data DIR] [--config FILE] [command]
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
  kv                read/write the built-in storage: kv get KEY | kv set KEY VALUE | kv del KEY
  verify            check one plugin's manifest: host_min, and its signature against
                    --trusted-keys (fail closed when the flag is given)
  history           print the operation history, newest first: history [--limit N]
  rollback          undo the last plugin operations: rollback [--steps N]
  doctor            check the installed plugins and exit non-zero on errors
  install           put a plugin into the plugin directory:
                      install --from DIR | --archive FILE | --url URL
                              [--overwrite] [--sha256 HEX]
  uninstall ID      remove the plugin directory of ID
  sidecar run ID    run a sidecar plugin end to end: verify its signed
                    manifest, spawn the process, health-check it, optionally
                    call one tool, then stop it:
                      sidecar run ID [--tool NAME] [--input JSON]
                              [--grant CAP]... [--timeout SECONDS]

options:
  --plugins DIR   plugin directory (default ./plugins)
  --data DIR      data directory for the built-ins (default ./data)
  --config FILE   configuration file (default ./config.toml; a missing
                  default file means built-in defaults, a missing named
                  file is an error)
  --from DIR      install from a directory containing plugin.toml
  --archive FILE  install from a .zip or .tar.gz
  --url URL       install from a URL serving a .zip or .tar.gz
  --overwrite     replace an already installed plugin with the same id
  --sha256 HEX    refuse unless the content hashes to HEX (archive bytes, or
                  the directory digest for --from)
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

#[derive(Debug, Default)]
struct InstallArgs {
    from: Option<PathBuf>,
    archive: Option<PathBuf>,
    url: Option<String>,
    overwrite: bool,
    sha256: Option<String>,
}

/// Map the typed [`config::Config`] onto the built-in install options:
/// the `[secrets] source` decides which secret source the builtins hand to
/// plugins. The `[storage] backend` selection lands with the storage
/// sidecar (agent-5); until then the built-in JSONL store serves every
/// backend request.
fn install_options(config: &config::Config) -> builtin::InstallOptions {
    let secrets: Arc<dyn Secrets> = match config.secrets.source {
        config::SecretsSource::Env => Arc::new(EnvSecrets::with_default_prefix()),
        config::SecretsSource::Unavailable => Arc::new(UnavailableSecrets),
    };
    builtin::InstallOptions { secrets }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut plugins = PathBuf::from("plugins");
    let mut data = PathBuf::from("data");
    let mut config_file: Option<PathBuf> = None;
    let mut plugin: Option<PathBuf> = None;
    let mut trusted_keys: Option<PathBuf> = None;
    let mut command = String::new();
    let mut rest: Vec<String> = Vec::new();
    let mut install = InstallArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => plugins = args.next().ok_or("--plugins needs a directory")?.into(),
            "--data" => data = args.next().ok_or("--data needs a directory")?.into(),
            "--config" => {
                config_file = Some(args.next().ok_or("--config needs a file")?.into());
            }
            "--plugin" => plugin = Some(args.next().ok_or("--plugin needs a directory")?.into()),
            "--trusted-keys" => {
                trusted_keys = Some(args.next().ok_or("--trusted-keys needs a file")?.into())
            }
            "--from" => install.from = Some(args.next().ok_or("--from needs a directory")?.into()),
            "--archive" => {
                install.archive = Some(args.next().ok_or("--archive needs a file")?.into());
            }
            "--url" => install.url = Some(args.next().ok_or("--url needs a URL")?),
            "--overwrite" => install.overwrite = true,
            "--sha256" => install.sha256 = Some(args.next().ok_or("--sha256 needs a digest")?),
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

    // Configuration: an explicitly named file must exist and parse; the
    // default file may be absent (built-in defaults). Malformed content
    // always fails, so a typo never falls back to defaults silently.
    let config = match &config_file {
        Some(path) => config::load(path)?,
        None => config::load_or_default(Path::new(config::DEFAULT_CONFIG_FILE))?,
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
                let version = ops::current_version(&plugins, &id)?;
                let history = history::History::open(&plugins)?;
                let mut entry = history::Entry::new(
                    history::unix_now(),
                    if enabled {
                        history::Op::Enable
                    } else {
                        history::Op::Disable
                    },
                    id.clone(),
                );
                entry.from_version = version.clone();
                entry.to_version = version;
                history.record(entry)?;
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
            let id = manifest_id(&source)?;
            let previous = ops::current_version(&plugins, &id)?;
            let history = history::History::open(&plugins)?;
            let backup = match &previous {
                Some(version) if history.plugin_dir_is_installed(&id) => {
                    Some(history.backup(&id, version)?)
                }
                _ => None,
            };
            let installed = ops::update_from_dir(&source, &plugins)?;
            let mut entry = history::Entry::new(history::unix_now(), history::Op::Update, id);
            entry.from_version = previous;
            entry.to_version = Some(installed.version.clone());
            entry.backup = backup;
            history.record(entry)?;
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
        // `install` and `uninstall` only move files; they need neither the
        // built-ins nor a booted registry.
        ("install", _) => return install_command(&plugins, &install),
        ("uninstall", _) => return uninstall_command(&plugins, &rest),
        // `sidecar run` boots no registry: it verifies one manifest, runs
        // one process and stops it, like the other file-level commands.
        ("sidecar", _) => {
            return sidecar_command(&plugins, &data, &config, &rest, trusted_keys.as_deref());
        }
        _ => {}
    }

    let registry = Registry::new();
    let builtins = builtin::install_with(&registry, &data, install_options(&config))?;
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
                "started {} plugin(s); data in {}; config: {}",
                started.len(),
                data.display(),
                config.summary()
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

/// Read the manifest id of a plugin directory without registering it.
fn manifest_id(directory: &Path) -> Result<PluginId, Box<dyn std::error::Error>> {
    let path = directory.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).map_err(|source| HostError::Io {
        path: path.clone(),
        source,
    })?;
    let manifest: Manifest = toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: path.clone(),
        source,
    })?;
    Ok(manifest.id)
}

fn install_command(plugins: &Path, args: &InstallArgs) -> Result<(), Box<dyn std::error::Error>> {
    let sources = [
        args.from.is_some(),
        args.archive.is_some(),
        args.url.is_some(),
    ]
    .iter()
    .filter(|chosen| **chosen)
    .count();
    if sources != 1 {
        return Err("install needs exactly one of --from DIR, --archive FILE or --url URL".into());
    }
    let mut options = installer::InstallOptions::new().overwrite(args.overwrite);
    if let Some(hex) = &args.sha256 {
        options = options.verify(host::installer::Sha256::parse_hex(hex)?);
    }
    let installed = if let Some(from) = &args.from {
        installer::install_from_dir_with(from, plugins, &options)?
    } else if let Some(archive) = &args.archive {
        installer::install_from_archive(archive, plugins, &options)?
    } else if let Some(url) = &args.url {
        installer::install_from_url(url, plugins, &options)?
    } else {
        unreachable!("exactly one source was checked above");
    };
    let history = history::History::open(plugins)?;
    let mut entry = history::Entry::new(
        history::unix_now(),
        history::Op::Install,
        installed.id.clone(),
    );
    entry.to_version = Some(installed.version.clone());
    history.record(entry)?;
    println!(
        "installed {} v{}  -> {}",
        installed.id,
        installed.version,
        installed.path.display()
    );
    Ok(())
}

fn uninstall_command(plugins: &Path, rest: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [id] = rest else {
        return Err("usage: uninstall ID".into());
    };
    let id = PluginId::new(id.clone())?;
    let history = history::History::open(plugins)?;
    // The version may only exist in the manifest (an install through the
    // installer does not write plugins.lock), so fall back to it.
    let version = match ops::current_version(plugins, &id)? {
        Some(version) => Some(version),
        None => {
            let directory = plugins.join(id.as_str());
            if directory.join(MANIFEST_FILE).is_file() {
                let text = std::fs::read_to_string(directory.join(MANIFEST_FILE))?;
                Some(toml::from_str::<Manifest>(&text)?.version)
            } else {
                None
            }
        }
    };
    // Moving the directory into the backup is the uninstall itself when the
    // version is known; otherwise there is nothing to keep and it is removed.
    let backup = match &version {
        Some(version) => Some(history.backup(&id, version)?),
        None => None,
    };
    let removed = match &backup {
        Some(backup) => history.resolve(backup),
        None => installer::uninstall(plugins, &id)?,
    };
    if let Ok(mut state) = ops::PluginStateFile::load(plugins) {
        state.forget(&id);
        let _ = state.save(plugins);
    }
    let mut entry = history::Entry::new(history::unix_now(), history::Op::Uninstall, id.clone());
    entry.from_version = version;
    entry.backup = backup;
    history.record(entry)?;
    println!("removed {}  <- {}", id, removed.display());
    Ok(())
}

/// Run one sidecar plugin end to end: verify its (signed) manifest, spawn
/// the process, health-check it, optionally call one tool, then stop it.
///
/// Grants are fail-closed: only capabilities the user passes with
/// `--grant`, and only ones the manifest declares, reach the process. With
/// `--trusted-keys` the signature must verify against the store, exactly
/// like `verify`; the `[sidecar]` table is part of the signed bytes, so a
/// edited command or argument list is refused.
fn sidecar_command(
    plugins: &Path,
    data: &Path,
    config: &config::Config,
    rest: &[String],
    trusted_keys: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let usage =
        "usage: sidecar run ID [--tool NAME] [--input JSON] [--grant CAP]... [--timeout SECONDS]";
    let mut args = rest.iter();
    let Some(subcommand) = args.next() else {
        return Err(usage.into());
    };
    if subcommand != "run" {
        return Err(format!("unknown sidecar subcommand `{subcommand}`; {usage}").into());
    }
    let Some(id_text) = args.next() else {
        return Err(usage.into());
    };
    let mut tool: Option<String> = None;
    let mut input = "{}".to_owned();
    let mut grants: Vec<String> = Vec::new();
    let mut timeout: Option<u64> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tool" => tool = Some(args.next().ok_or("--tool needs a name")?.clone()),
            "--input" => input = args.next().ok_or("--input needs JSON")?.clone(),
            "--grant" => grants.push(args.next().ok_or("--grant needs a capability")?.clone()),
            "--timeout" => {
                let value = args.next().ok_or("--timeout needs seconds")?;
                timeout = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--timeout needs a number, got `{value}`"))?,
                );
            }
            other => return Err(format!("unexpected argument `{other}`; {usage}").into()),
        }
    }

    let id = PluginId::new(id_text)?;
    let directory = plugins.join(id.as_str());
    let manifest_path = directory.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&manifest_path).map_err(|source| HostError::Io {
        path: manifest_path.clone(),
        source,
    })?;
    let manifest: Manifest = toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: manifest_path.clone(),
        source,
    })?;
    let spec = manifest.sidecar.clone().ok_or_else(|| {
        format!(
            "plugin `{id}` is not a sidecar: no [sidecar] table in {}",
            manifest_path.display()
        )
    })?;

    // Signature: fail closed with a trust store, exactly like `verify`.
    let host_version = Version::parse(env!("CARGO_PKG_VERSION"))?;
    manifest.check_host(&host_version)?;
    match trusted_keys {
        Some(file) => {
            let store = TrustStore::load(file)?;
            verify_manifest(&manifest, store.keys())?;
            println!("{id}: signature ok ({} trusted key(s))", store.keys().len());
        }
        None => {
            if let Some(signature) = &manifest.signature {
                let key = parse_verifying_key(&signature.public_key)?;
                verify_manifest(&manifest, std::slice::from_ref(&key))?;
                println!(
                    "{id}: signature ok for the embedded key (not trusted; pass --trusted-keys to check trust)"
                );
            } else {
                println!("{id}: unsigned (pass --trusted-keys to require a signature)");
            }
        }
    }

    // Grants: fail closed, only what the user passes and the manifest asks.
    let mut sandbox = Sandbox::new(directory.display().to_string());
    if let Some(seconds) = timeout {
        sandbox = sandbox.with_timeout(Duration::from_secs(seconds));
    }
    for text in &grants {
        let capability: Capability = serde_json::from_str(&format!("\"{text}\""))
            .map_err(|error| format!("invalid capability `{text}`: {error}"))?;
        if !manifest.capabilities.contains(&capability) {
            return Err(format!(
                "capability `{capability}` is not declared in the manifest of `{id}`"
            )
            .into());
        }
        sandbox = sandbox.with_capability(capability);
    }
    let granted: Vec<String> = sandbox
        .capabilities
        .iter()
        .map(|capability| capability.to_string())
        .collect();

    let registry = Registry::new();
    let builtins = builtin::install_with(&registry, data, install_options(config))?;
    let services: Arc<dyn RuntimeServices> = Arc::new(BuiltinsServices::new(builtins));

    let runtime = SidecarRuntime::new(data.join("sidecar"));
    let module = Module::Sidecar(Box::new(SidecarModule {
        manifest: manifest.clone(),
        command: spec.command.clone(),
        args: spec.args.clone(),
        directory: directory.display().to_string(),
    }));
    let mut instance = runtime.spawn(module, sandbox, services)?;
    println!(
        "{id}: ready (pid {}, caps=[{}], log: {})",
        instance.pid(),
        granted.join(","),
        instance.log_path().display()
    );

    instance.load()?;
    instance.start()?;
    instance.health()?;
    println!("{id}: health ok");

    if let Some(tool) = &tool {
        let output = instance.call(tool, input.as_bytes())?;
        println!("{id}: {tool} -> {}", String::from_utf8_lossy(&output));
    }

    instance.stop()?;
    println!("{id}: stopped");
    if let Ok(text) = std::fs::read_to_string(instance.log_path()) {
        if !text.trim().is_empty() {
            println!("--- {id} log ---");
            print!("{text}");
        }
    }
    Ok(())
}
