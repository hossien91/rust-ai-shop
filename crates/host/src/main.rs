use std::{path::PathBuf, process::ExitCode};

use host::{
    HostError, MANIFEST_FILE, boot, builtin, discover, events_json, register_all, services,
    signing::{parse_verifying_key, verify_manifest},
    status_lines,
    trust::TrustStore,
};
use kernel::{Manifest, Registry};
use semver::Version;

const USAGE: &str = "\
rust-ai-shop - registry-only kernel host

usage:
  rust-ai-shop [--plugins DIR] [--data DIR] [command]
  rust-ai-shop verify --plugin DIR [--trusted-keys FILE]

commands:
  status   install built-ins, discover and start plugins, print status (default)
  events   same as status, then print lifecycle events as JSON lines
  list     print only the discovered manifests
  log      print the built-in JSONL log
  kv       read/write the built-in storage: kv get KEY | kv set KEY VALUE | kv del KEY
  verify   check one plugin's manifest: host_min, and its signature against
           --trusted-keys (fail closed: an unsigned plugin is refused when the
           flag is given). Without the flag the signature is only checked for
           integrity against the key it carries, not for trust.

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
