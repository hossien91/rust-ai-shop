use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use host::{
    DiscoveredPlugin, HostError, MANIFEST_FILE, apply_storage_backend, boot, builtin, config,
    diagnostics, discover, events_json, history, installer, ops, register_all_with_state,
    runtime::{BuiltinsServices, ServiceBridge, WasmRuntime, WasmToolService},
    secrets::{EnvSecrets, Secrets, UnavailableSecrets},
    services,
    sidecar::{SidecarRuntime, SidecarStorage},
    signing::{parse_verifying_key, verify_manifest},
    status_lines,
    trust::TrustStore,
};
use kernel::{Capability, Manifest, PluginId, Registry};
use plugin_sdk::{Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox, SidecarModule};
use semver::{Version, VersionReq};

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
  call ID           run one tool of a WASM plugin, starting the services it
                    needs first (sidecars, then service providers):
                      call ID --tool NAME [--input JSON]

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
        // The desktop host has no JVM, so it cannot answer keystore reads.
        // Fail closed with the same message shape as UnavailableSecrets
        // rather than silently returning nothing; the real source is
        // `host_android::KeystoreSecrets`, wired by the Android shell.
        config::SecretsSource::Keystore => Arc::new(KeystoreUnavailable),
    };
    builtin::InstallOptions {
        secrets,
        storage: config.storage.backend,
    }
}

/// Fail-closed secret source used when config selects `keystore` but this
/// host binary was not built for Android (no JVM to call into). The real
/// Keystore-backed source lives in `crates/host-android`.
struct KeystoreUnavailable;

impl Secrets for KeystoreUnavailable {
    fn get(&self, _name: &str) -> Result<Option<plugin_sdk::Secret>, host::secrets::SecretError> {
        Err(host::secrets::SecretError::Backend {
            label: "keystore",
            message: "android keystore is only available on android".to_owned(),
        })
    }
    fn source(&self) -> &'static str {
        "keystore"
    }
}

/// The storage the `kv` command talks to: the built-in JSONL store, or the
/// storage sidecar spawned for this one command when config selects
/// `sqlite`. Both expose the same `get`/`set`/`remove` surface.
enum KvStore {
    Jsonl(Arc<builtin::Storage>),
    Sidecar(Arc<SidecarStorage>),
}

impl KvStore {
    /// Resolve the active backend. The sidecar variant spawns the storage
    /// provider discovered in the plugins directory; the kernel keeps its
    /// proxy alive until the process exits.
    fn open(
        registry: &Registry,
        discovered: &[DiscoveredPlugin],
        builtins: &builtin::Builtins,
        data: &Path,
    ) -> Result<KvStore, Box<dyn std::error::Error>> {
        if let Some(storage) = &builtins.storage {
            return Ok(KvStore::Jsonl(storage.clone()));
        }
        let provider = discovered
            .iter()
            .find(|plugin| plugin.manifest.provides.contains_key("storage"))
            .ok_or_else(|| {
                "config selects storage backend `sqlite` but no plugin in the plugins \
                      directory provides `storage`"
                    .to_string()
            })?;
        let runtime = SidecarRuntime::new(data.join("sidecar"));
        let services: Arc<dyn RuntimeServices> = Arc::new(BuiltinsServices::new(builtins.clone()));
        // The proxy published by `spawn_registered` is what the registry
        // (and this command) hold; the returned handle can be dropped.
        let _ = runtime.spawn_registered(registry, provider, services)?;
        let storage: Arc<SidecarStorage> = registry.require(
            "storage",
            &VersionReq::parse("^1").expect("static requirement"),
        )?;
        Ok(KvStore::Sidecar(storage))
    }

    fn get(&self, key: &str) -> Option<String> {
        match self {
            KvStore::Jsonl(storage) => storage.get(key),
            KvStore::Sidecar(storage) => storage.get(key),
        }
    }

    fn set(&self, key: &str, value: &str) -> std::io::Result<()> {
        match self {
            KvStore::Jsonl(storage) => storage.set(key, value),
            KvStore::Sidecar(storage) => storage.set(key, value),
        }
    }

    fn remove(&self, key: &str) -> std::io::Result<()> {
        match self {
            KvStore::Jsonl(storage) => storage.remove(key),
            KvStore::Sidecar(storage) => storage.remove(key),
        }
    }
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
        ("serve", _) => serve_command(&plugins, &data, &rest),
        _ => {}
    }

    let registry = Registry::new();
    let builtins = builtin::install_with(&registry, &data, install_options(&config))?;
    let discovered = discover(&plugins)?;
    // The config decides which storage provider may exist: with `jsonl` a
    // discovered plugin promising `storage` is skipped (the bootstrap owns
    // it), with `sqlite` at least one such plugin must exist.
    let discovered = apply_storage_backend(discovered, config.storage.backend, &plugins)?;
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
        "kv" => {
            // The active storage: the built-in JSONL store, or — with the
            // sqlite backend — the storage sidecar spawned for this command
            // (the registry keeps its proxy alive until the host exits).
            let store = KvStore::open(&registry, &discovered, &builtins, &data)?;
            match rest
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["get", key] => match store.get(key) {
                    Some(value) => println!("{value}"),
                    None => {
                        eprintln!("no value for `{key}`");
                        std::process::exit(1);
                    }
                },
                ["set", key, value] => {
                    store.set(key, value)?;
                    builtins.log.write("info", &format!("kv set {key}"))?;
                    println!("{key} = {value}");
                }
                ["del", key] => {
                    store.remove(key)?;
                    builtins.log.write("info", &format!("kv del {key}"))?;
                    println!("deleted {key}");
                }
                _ => {
                    eprintln!("usage: kv get KEY | kv set KEY VALUE | kv del KEY");
                    std::process::exit(2);
                }
            }
        }
        "call" => {
            let (id_text, tool, input) = parse_call_args(&rest)?;
            let id = plugin_id(&id_text)?;
            let target = discovered
                .iter()
                .find(|plugin| plugin.manifest.id == id)
                .ok_or_else(|| format!("plugin `{id}` is not installed"))?;
            if !state.enabled(&id) {
                return Err(format!("plugin `{id}` is disabled; run `enable {id}` first").into());
            }

            // Services first, exactly like `status`: sidecars and WASM
            // providers must be running before boot resolves the target's
            // `requires`, and their bridge answers the target's calls.
            let runtime = SidecarRuntime::new(data.join("sidecar"));
            let builtins_services = BuiltinsServices::new(builtins.clone());
            let bridge = builtins_services.bridge();
            let services: Arc<dyn RuntimeServices> = Arc::new(builtins_services);
            let _sidecars = runtime.spawn_all(&registry, &discovered, services.clone());
            spawn_wasm_providers(&registry, &discovered, services.clone(), &bridge);
            boot(&registry)?;
            let summary = registry
                .plugin(&id)
                .ok_or_else(|| format!("plugin `{id}` is not registered"))?;
            if summary.state != kernel::PluginState::Started {
                return Err(format!(
                    "plugin `{id}` did not start (state: {}); run `events` for the reason",
                    summary.state.label()
                )
                .into());
            }

            // The target gets its own instance: the bridge's instance (if
            // the target is also a provider) keeps serving other callers.
            let mut instance = start_wasm_instance(target, &registry, services)?;
            let output = instance
                .call(&tool, input.as_bytes())
                .map_err(|error| format!("`{id}` tool `{tool}` failed: {error}"))?;
            instance
                .stop()
                .map_err(|error| format!("stopping `{id}`: {error}"))?;
            println!("{}", String::from_utf8_lossy(&output));
        }
        "status" | "events" => {
            // Sidecar plugins and WASM service providers are spawned before
            // boot so their services exist when dependents start. The
            // binding keeps the processes alive for the whole command;
            // dropping it kills them.
            let runtime = SidecarRuntime::new(data.join("sidecar"));
            let builtins_services = BuiltinsServices::new(builtins.clone());
            let bridge = builtins_services.bridge();
            let sidecar_services: Arc<dyn RuntimeServices> = Arc::new(builtins_services);
            let _sidecars = runtime.spawn_all(&registry, &discovered, sidecar_services.clone());
            spawn_wasm_providers(&registry, &discovered, sidecar_services, &bridge);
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

/// Run the HTTP bridge server for the selected plugin.
///
/// This bootstraps the plugin via `WasmBridge` and starts the minimal
/// HTTP/1.1 server on the given address, exposing the plugin's tools
/// over `/health`, `/tools`, and `/call` (with the two-step approval
/// gate for write tools). Flags: `--plugin ID --port PORT --host HOST
/// --token TOKEN --ui DIR`. The token may also come from the
/// `RUST_AI_SHOP_SERVER_TOKEN` environment variable; the editable UI is
/// served on `/ui/*` from `DIR` (default `<data>/ui`).
fn serve_command(plugins: &Path, data: &Path, rest: &[String]) -> ! {
    let mut plugin_id = "store-woo".to_string();
    let mut port: u16 = 8080;
    let mut host = "127.0.0.1".to_string();
    let mut token: Option<String> = None;
    let mut ui_dir: Option<PathBuf> = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugin" => {
                plugin_id = args
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "store-woo".to_string());
            }
            "--port" => {
                port = args.next().and_then(|p| p.parse().ok()).unwrap_or(8080);
            }
            "--host" => {
                host = args
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "127.0.0.1".to_string());
            }
            "--token" => {
                token = args.next().cloned();
            }
            "--ui" => {
                ui_dir = args.next().map(PathBuf::from);
            }
            other => {
                eprintln!("unknown argument `{other}`");
                std::process::exit(2);
            }
        }
    }
    let plugin_dir = plugins.join(&plugin_id);
    let ui_path = ui_dir.unwrap_or_else(|| data.join("ui"));
    let wasm_bridge = host::serve::WasmBridge::load_with_ui_dir(&plugin_dir, data, &ui_path)
        .unwrap_or_else(|e| {
            eprintln!(
                "failed to load plugin `{plugin_id}` from {}: {e}",
                plugin_dir.display()
            );
            std::process::exit(1);
        });
    let backend: Arc<dyn host::serve::ToolBackend> = Arc::new(wasm_bridge);
    let server_token: Option<String> =
        token.or_else(|| std::env::var("RUST_AI_SHOP_SERVER_TOKEN").ok());
    let server = host::serve::Server::new(backend, server_token, Some(data)).with_ui_dir(ui_path);
    let addr = format!("{host}:{port}");
    eprintln!("starting server: http://{addr}");
    server.run(&addr).expect("server run failed");
    unreachable!()
}

/// Parse `call`'s own arguments: `ID --tool NAME [--input JSON]`.
fn parse_call_args(
    rest: &[String],
) -> Result<(String, String, String), Box<dyn std::error::Error>> {
    let mut id: Option<String> = None;
    let mut tool: Option<String> = None;
    let mut input = String::new();
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tool" => tool = Some(args.next().ok_or("--tool needs a name")?.clone()),
            "--input" => input = args.next().ok_or("--input needs JSON")?.clone(),
            other if id.is_none() => id = Some(other.to_owned()),
            other => return Err(format!("unexpected argument `{other}`").into()),
        }
    }
    let id = id.ok_or("call needs a plugin id: call ID --tool NAME")?;
    let tool = tool.ok_or("call needs --tool NAME")?;
    Ok((id, tool, input))
}

/// Where a discovered plugin's WASM module lives: `plugin.wasm` in the
/// plugin directory (what an install ships), falling back to the cargo
/// target directory so a freshly built plugin runs without a copy step.
fn plugin_wasm_path(plugin: &DiscoveredPlugin) -> Option<PathBuf> {
    let shipped = plugin.directory.join("plugin.wasm");
    if shipped.exists() {
        return Some(shipped);
    }
    let artifact = plugin
        .directory
        .join("target/wasm32-wasip1/release")
        .join(format!(
            "{}.wasm",
            plugin.manifest.id.as_str().replace('-', "_")
        ));
    artifact.exists().then_some(artifact)
}

/// Load and start one discovered WASM plugin: read its module, grant what
/// the manifest declares (the operator installed and verified it, so the
/// manifest *is* the capability decision, same as sidecars) and run the
/// lifecycle hooks. Registry state transitions belong to the caller:
/// providers do them around the publish step in [`spawn_wasm_providers`],
/// the `call` target gets them from `boot`.
fn start_wasm_instance(
    plugin: &DiscoveredPlugin,
    registry: &Registry,
    services: Arc<dyn RuntimeServices>,
) -> Result<Box<dyn PluginInstance>, Box<dyn std::error::Error>> {
    let path = plugin_wasm_path(plugin).ok_or_else(|| {
        format!(
            "plugin `{}` ships no plugin.wasm (looked in {})",
            plugin.manifest.id,
            plugin.directory.display()
        )
    })?;
    let bytes =
        std::fs::read(&path).map_err(|error| format!("reading {}: {error}", path.display()))?;
    let mut sandbox = Sandbox::new(plugin.directory.display().to_string());
    for capability in &plugin.manifest.capabilities {
        sandbox = sandbox.with_capability(capability.clone());
    }
    let mut instance = WasmRuntime
        .instantiate(Module::Wasm(bytes), sandbox, services)
        .map_err(|error| error.to_string())?;
    for capability in &plugin.manifest.capabilities {
        registry
            .grant(&plugin.manifest.id, capability.clone())
            .map_err(|error| error.to_string())?;
    }
    instance.load().map_err(|error| error.to_string())?;
    instance.start().map_err(|error| error.to_string())?;
    Ok(instance)
}

/// Instantiate every discovered WASM plugin that provides a service and
/// publish it: `boot` refuses to start a provider whose service was never
/// published (`ServiceMissing`), and dependents can only start once it
/// exists — the same reason sidecars spawn first. Disabled plugins and
/// manifest-only providers are skipped; a failure marks the plugin failed
/// and continues, mirroring `SidecarRuntime::spawn_all`.
fn spawn_wasm_providers(
    registry: &Registry,
    discovered: &[DiscoveredPlugin],
    services: Arc<dyn RuntimeServices>,
    bridge: &ServiceBridge,
) {
    for plugin in discovered {
        let id = plugin.manifest.id.clone();
        if plugin.manifest.provides.is_empty() || plugin_wasm_path(plugin).is_none() {
            continue;
        }
        let Some(summary) = registry.plugin(&id) else {
            continue;
        };
        if !summary.enabled {
            continue;
        }
        let outcome = start_wasm_instance(plugin, registry, services.clone()).and_then(
            |instance| -> Result<(), Box<dyn std::error::Error>> {
                let service = Arc::new(WasmToolService::new(instance));
                registry.load(&id).map_err(|error| error.to_string())?;
                for (name, version) in &plugin.manifest.provides {
                    registry
                        .provide(&id, name, version.clone(), service.clone())
                        .map_err(|error| error.to_string())?;
                    bridge.provide(name, service.clone());
                }
                registry.start(&id).map_err(|error| error.to_string())?;
                Ok(())
            },
        );
        if let Err(error) = outcome {
            let _ = registry.fail(&id, error.to_string());
            eprintln!("service provider `{id}` failed: {error}");
        }
    }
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
