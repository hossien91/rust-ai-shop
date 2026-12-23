use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use host::{boot, builtin, discover, events_json, installer, register_all, services, status_lines};
use kernel::{PluginId, Registry};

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
  install  put a plugin into the plugin directory:
             install --from DIR | --archive FILE | --url URL
                     [--overwrite] [--sha256 HEX]
  uninstall ID
           remove the plugin directory of ID

options:
  --plugins DIR   plugin directory (default ./plugins)
  --data DIR      data directory for the built-ins (default ./data)
  --from DIR      install from a directory containing plugin.toml
  --archive FILE  install from a .zip or .tar.gz
  --url URL       install from a URL serving a .zip or .tar.gz
  --overwrite     replace an already installed plugin with the same id
  --sha256 HEX    refuse unless the content hashes to HEX (archive bytes, or
                  the directory digest for --from)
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

#[derive(Debug, Default)]
struct InstallArgs {
    from: Option<PathBuf>,
    archive: Option<PathBuf>,
    url: Option<String>,
    overwrite: bool,
    sha256: Option<String>,
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut plugins = PathBuf::from("plugins");
    let mut data = PathBuf::from("data");
    let mut command = String::new();
    let mut rest: Vec<String> = Vec::new();
    let mut install = InstallArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => plugins = args.next().ok_or("--plugins needs a directory")?.into(),
            "--data" => data = args.next().ok_or("--data needs a directory")?.into(),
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

    // `install` and `uninstall` only move files; they need neither the
    // built-ins nor a booted registry.
    match command.as_str() {
        "install" => return install_command(&plugins, &install),
        "uninstall" => return uninstall_command(&plugins, &rest),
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
    let removed = installer::uninstall(plugins, &id)?;
    println!("removed {}  <- {}", id, removed.display());
    Ok(())
}
