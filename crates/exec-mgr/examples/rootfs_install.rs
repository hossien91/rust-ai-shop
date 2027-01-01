//! Install or verify a rootfs without building an [`ExecutionManager`].
//!
//! ```text
//! cargo run -p exec-mgr --example rootfs_install -- \
//!     install BASE ARCHIVE ID VERSION [SHA256]
//! cargo run -p exec-mgr --example rootfs_install -- verify BASE
//! ```
//!
//! `install` activates the rootfs (`mark_current`) and prints the resulting
//! manifest and health report; `verify` health-checks the active rootfs.

use std::path::PathBuf;
use std::process::ExitCode;

use exec_mgr::{RootfsManager, RootfsSpec};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [command, base, archive, id, version] if command == "install" => install(
            PathBuf::from(base),
            PathBuf::from(archive),
            id.clone(),
            version.clone(),
            None,
        ),
        [command, base, archive, id, version, sha256] if command == "install" => install(
            PathBuf::from(base),
            PathBuf::from(archive),
            id.clone(),
            version.clone(),
            Some(sha256.clone()),
        ),
        [command, base] if command == "verify" => verify(PathBuf::from(base)),
        _ => {
            eprintln!(
                "usage:\n  rootfs_install install BASE ARCHIVE ID VERSION [SHA256]\n  rootfs_install verify BASE"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn install(
    base: PathBuf,
    archive: PathBuf,
    id: String,
    version: String,
    sha256: Option<String>,
) -> Result<(), exec_mgr::RootfsError> {
    let manager = RootfsManager::new(&base);
    let spec = RootfsSpec {
        id: id.clone(),
        version: Some(version),
        sha256,
        url: None,
        mark_current: true,
    };
    let manifest = manager.install_from_archive(&spec, &archive)?;
    println!(
        "installed id={} layout={} sha256={} archive_bytes={} unpacked_bytes={} entries={} tools=[{}]",
        manifest.id,
        manifest.layout,
        manifest.sha256,
        manifest.archive_bytes,
        manifest.unpacked_bytes,
        manifest.entries,
        manifest.tools.join(",")
    );
    let health = manager.verify(&id)?;
    println!(
        "health ok={} dir={} tools=[{}] checks=[{}]",
        health.ok,
        health.dir.display(),
        health.tools.join(","),
        health
            .checks
            .iter()
            .map(|check| format!("{}:{}", check.name, if check.ok { "ok" } else { "fail" }))
            .collect::<Vec<_>>()
            .join(",")
    );
    println!("current={:?}", manager.current_id()?);
    Ok(())
}

fn verify(base: PathBuf) -> Result<(), exec_mgr::RootfsError> {
    let manager = RootfsManager::new(&base);
    let Some(id) = manager.current_id()? else {
        return Err(exec_mgr::RootfsError::NotInstalled(
            base.display().to_string(),
        ));
    };
    let health = manager.verify(&id)?;
    println!(
        "rootfs={} ok={} dir={} tools=[{}]",
        id,
        health.ok,
        health.dir.display(),
        health.tools.join(",")
    );
    if health.ok {
        Ok(())
    } else {
        Err(exec_mgr::RootfsError::Unhealthy(
            id,
            health.failure_summary(),
        ))
    }
}
