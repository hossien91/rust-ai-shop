//! Integration tests for the plugin installer.
//!
//! Every archive here is built in the test itself and every URL is served by
//! a `TcpListener` on `127.0.0.1:0`: no external network, no mocks of the
//! filesystem. The security tests craft the malicious archives byte by byte
//! where the safe writer would refuse to.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    thread,
};

use host::{
    HostError,
    installer::{
        self, InstallOptions, Installed, Sha256, hash_bytes, hash_dir, install_from_archive,
        install_from_archive_bytes, install_from_dir, install_from_dir_with, install_from_url,
        uninstall,
    },
};
use kernel::PluginId;
use semver::Version;
use tempfile::tempdir;

const MANIFEST: &str = r#"
id = "hello"
name = "Hello plugin"
version = "1.2.3"
capabilities = ["log"]

[provides]
greeting = "1.0.0"
"#;

const MANIFEST_V2: &str = r#"
id = "hello"
name = "Hello plugin"
version = "2.0.0"
capabilities = ["log"]
"#;

fn id(text: &str) -> PluginId {
    PluginId::new(text).expect("valid plugin id")
}

fn write(path: &Path, contents: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

/// A source plugin directory with a manifest and a nested asset.
fn source_plugin(root: &Path) -> PathBuf {
    let directory = root.join("src-hello");
    write(&directory.join("plugin.toml"), MANIFEST);
    write(&directory.join("hello.wasm"), b"\0asm fake module");
    write(&directory.join("assets/data.json"), br#"{"ok":true}"#);
    directory
}

/// Entries of `plugins_dir`, sorted, to assert that a failed install left
/// nothing behind.
fn entries(directory: &Path) -> Vec<String> {
    let mut entries: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    entries
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, contents) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(contents).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn tar_gz_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (name, contents) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        builder.append_data(&mut header, name, *contents).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn gzip(raw: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}

fn zip_of_plugin() -> Vec<u8> {
    zip_bytes(&[
        ("plugin.toml", MANIFEST.as_bytes()),
        ("hello.wasm", b"\0asm fake module"),
        ("assets/data.json", br#"{"ok":true}"#),
    ])
}

// 1. A plain directory install copies the whole tree to plugins/<id>.
#[test]
fn install_from_dir_copies_the_tree() {
    let workspace = tempdir().unwrap();
    let source = source_plugin(workspace.path());
    let plugins = workspace.path().join("plugins");

    let Installed {
        id: installed_id,
        path,
        version,
        ..
    } = install_from_dir(&source, &plugins).unwrap();

    assert_eq!(installed_id, id("hello"));
    assert_eq!(version, Version::new(1, 2, 3));
    assert_eq!(path, plugins.join("hello"));
    assert_eq!(
        fs::read_to_string(path.join("plugin.toml")).unwrap(),
        MANIFEST
    );
    assert_eq!(
        fs::read(path.join("hello.wasm")).unwrap(),
        b"\0asm fake module"
    );
    assert_eq!(
        fs::read(path.join("assets/data.json")).unwrap(),
        br#"{"ok":true}"#
    );
    // The source is untouched and no staging directory is left behind.
    assert!(source.join("plugin.toml").is_file());
    assert_eq!(entries(&plugins), vec!["hello"]);
}

// 2. Installing the same id twice is refused with a clear error, the
//    existing plugin is untouched, and --overwrite replaces it.
#[test]
fn install_from_dir_refuses_existing_unless_overwritten() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let first = source_plugin(workspace.path());
    install_from_dir(&first, &plugins).unwrap();

    let second = workspace.path().join("src-hello-v2");
    write(&second.join("plugin.toml"), MANIFEST_V2);
    write(&second.join("new.txt"), b"v2");

    let error = install_from_dir(&second, &plugins).unwrap_err();
    match &error {
        HostError::AlreadyInstalled { id: refused, .. } => assert_eq!(refused, "hello"),
        other => panic!("expected AlreadyInstalled, got {other:?}"),
    }
    assert!(error.to_string().contains("already installed"));
    // Untouched: still v1 with its original files.
    let manifest = fs::read_to_string(plugins.join("hello/plugin.toml")).unwrap();
    assert!(manifest.contains("1.2.3"));
    assert!(!plugins.join("hello/new.txt").exists());

    let installed =
        install_from_dir_with(&second, &plugins, &InstallOptions::new().overwrite(true)).unwrap();
    assert_eq!(installed.version, Version::new(2, 0, 0));
    assert_eq!(fs::read(plugins.join("hello/new.txt")).unwrap(), b"v2");
    assert!(!plugins.join("hello/hello.wasm").exists());
    assert_eq!(entries(&plugins), vec!["hello"]);
}

// 3. A zip with plugin.toml at the root installs.
#[test]
fn install_from_zip_at_root() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let archive = workspace.path().join("hello.zip");
    fs::write(&archive, zip_of_plugin()).unwrap();

    let installed = install_from_archive(&archive, &plugins, &InstallOptions::new()).unwrap();
    assert_eq!(installed.id, id("hello"));
    assert_eq!(installed.path, plugins.join("hello"));
    assert_eq!(installed.version, Version::new(1, 2, 3));
    assert_eq!(
        fs::read(installed.path.join("assets/data.json")).unwrap(),
        br#"{"ok":true}"#
    );
}

// 4. A zip whose files live under one top-level directory is normalized so
//    that directory becomes plugins/<id>.
#[test]
fn install_from_zip_under_one_top_level_directory() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let bytes = zip_bytes(&[
        ("hello-1.2.3/plugin.toml", MANIFEST.as_bytes()),
        ("hello-1.2.3/hello.wasm", b"wasm"),
    ]);

    let installed = install_from_archive_bytes(&bytes, &plugins, &InstallOptions::new()).unwrap();
    assert_eq!(installed.id, id("hello"));
    assert_eq!(installed.path, plugins.join("hello"));
    assert!(installed.path.join("hello.wasm").is_file());
    assert!(!installed.path.join("hello-1.2.3").exists());
    assert_eq!(entries(&plugins), vec!["hello"]);
}

// 5. tar.gz works the same way, both at the root and under a directory.
#[test]
fn install_from_tar_gz() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");

    let at_root = tar_gz_bytes(&[
        ("plugin.toml", MANIFEST.as_bytes()),
        ("hello.wasm", b"wasm"),
    ]);
    let installed = install_from_archive_bytes(&at_root, &plugins, &InstallOptions::new()).unwrap();
    assert_eq!(installed.id, id("hello"));

    let nested = tar_gz_bytes(&[
        ("pkg/plugin.toml", MANIFEST_V2.as_bytes()),
        ("pkg/readme.txt", b"hi"),
    ]);
    let options = InstallOptions::new().overwrite(true);
    let installed = install_from_archive_bytes(&nested, &plugins, &options).unwrap();
    assert_eq!(installed.version, Version::new(2, 0, 0));
    assert_eq!(fs::read(installed.path.join("readme.txt")).unwrap(), b"hi");
}

// 6. Crafted archives with `..`, absolute paths or symlinks are rejected and
//    nothing is written outside (or inside) the plugin directory.
#[test]
fn crafted_archives_cannot_escape() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    fs::create_dir_all(&plugins).unwrap();
    let victim = workspace.path().join("victim.txt");
    fs::write(&victim, b"original").unwrap();

    // A zip with a `..` entry written by the test itself: the zip writer
    // accepts the name, the installer must not.
    let traversal = zip_bytes(&[
        ("plugin.toml", MANIFEST.as_bytes()),
        ("../../victim.txt", b"pwned"),
    ]);
    let error =
        install_from_archive_bytes(&traversal, &plugins, &InstallOptions::new()).unwrap_err();
    match &error {
        HostError::UnsafeEntry { entry, .. } => assert_eq!(entry, "../../victim.txt"),
        other => panic!("expected UnsafeEntry, got {other:?}"),
    }
    assert_eq!(fs::read(&victim).unwrap(), b"original");
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // An absolute path in a zip.
    let absolute = zip_bytes(&[
        ("plugin.toml", MANIFEST.as_bytes()),
        ("/tmp/absolute-escape.txt", b"pwned"),
    ]);
    let error =
        install_from_archive_bytes(&absolute, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(matches!(error, HostError::UnsafeEntry { .. }), "{error:?}");
    assert!(!Path::new("/tmp/absolute-escape.txt").exists());
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // A zip symlink entry.
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("plugin.toml", options).unwrap();
    writer.write_all(MANIFEST.as_bytes()).unwrap();
    writer
        .add_symlink("link", "../../../etc/passwd", options)
        .unwrap();
    let symlink = writer.finish().unwrap().into_inner();
    let error = install_from_archive_bytes(&symlink, &plugins, &InstallOptions::new()).unwrap_err();
    match &error {
        HostError::UnsafeEntry { entry, reason } => {
            assert_eq!(entry, "link");
            assert_eq!(*reason, "symbolic link");
        }
        other => panic!("expected UnsafeEntry, got {other:?}"),
    }
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // A tar.gz with a `..` path, crafted through the raw tar header because
    // the safe builder refuses it.
    let raw = {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        builder
            .append_data(&mut header, "escape.txt", &b"pwned"[..])
            .unwrap();
        builder.into_inner().unwrap()
    };
    // Patch the entry name in the raw header and fix its checksum. The bytes
    // are manipulated directly because the safe header API refuses `..`.
    let mut raw = raw;
    {
        let name = b"../escape.txt";
        raw[..100].fill(0);
        raw[..name.len()].copy_from_slice(name);
        raw[148..156].fill(b' ');
        let checksum: u32 = raw[..512].iter().map(|byte| u32::from(*byte)).sum();
        let field = format!("{checksum:06o}\0 ");
        raw[148..156].copy_from_slice(field.as_bytes());
    }
    let error =
        install_from_archive_bytes(&gzip(&raw), &plugins, &InstallOptions::new()).unwrap_err();
    match &error {
        HostError::UnsafeEntry { entry, .. } => assert_eq!(entry, "../escape.txt"),
        other => panic!("expected UnsafeEntry, got {other:?}"),
    }
    assert!(!workspace.path().join("escape.txt").exists());
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // A tar.gz symlink.
    let raw = {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "link", "/etc/passwd")
            .unwrap();
        builder.into_inner().unwrap()
    };
    let error =
        install_from_archive_bytes(&gzip(&raw), &plugins, &InstallOptions::new()).unwrap_err();
    assert!(matches!(error, HostError::UnsafeEntry { .. }), "{error:?}");
    assert_eq!(entries(&plugins), Vec::<String>::new());
}

// 7. A corrupt archive fails cleanly and leaves the plugin directory empty.
#[test]
fn corrupt_archive_leaves_nothing_behind() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");

    // A valid zip prefix with the payload truncated.
    let mut truncated = zip_of_plugin();
    truncated.truncate(truncated.len() / 2);
    let error =
        install_from_archive_bytes(&truncated, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(matches!(error, HostError::Archive(_)), "{error:?}");
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // Random bytes with a gzip magic prefix: the decompressor fails.
    let garbage = [&[0x1f, 0x8b][..], b"not really gzip"].concat();
    let error = install_from_archive_bytes(&garbage, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(matches!(error, HostError::Archive(_)), "{error:?}");
    assert_eq!(entries(&plugins), Vec::<String>::new());

    // Neither zip nor gzip magic.
    let error = install_from_archive_bytes(b"hello", &plugins, &InstallOptions::new()).unwrap_err();
    assert!(matches!(error, HostError::Archive(_)), "{error:?}");
    assert_eq!(entries(&plugins), Vec::<String>::new());
}

// 8. A failed overwrite keeps the installed version exactly as it was.
#[test]
fn failed_overwrite_keeps_the_existing_plugin() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let first = install_from_dir(&source_plugin(workspace.path()), &plugins).unwrap();
    let before = fs::read_to_string(first.path.join("plugin.toml")).unwrap();

    // Right id and version but a bad checksum: refused before anything swaps.
    let archive = zip_of_plugin();
    let wrong = Sha256::from_bytes([0u8; 32]);
    let options = InstallOptions::new().overwrite(true).verify(wrong);
    let error = install_from_archive_bytes(&archive, &plugins, &options).unwrap_err();
    assert!(
        matches!(error, HostError::ChecksumMismatch { .. }),
        "{error:?}"
    );

    // A traversal archive that would overwrite: also refused.
    let traversal = zip_bytes(&[
        ("plugin.toml", MANIFEST_V2.as_bytes()),
        ("../escape.txt", b"pwned"),
    ]);
    let error =
        install_from_archive_bytes(&traversal, &plugins, &InstallOptions::new().overwrite(true))
            .unwrap_err();
    assert!(matches!(error, HostError::UnsafeEntry { .. }), "{error:?}");

    assert_eq!(
        fs::read_to_string(plugins.join("hello/plugin.toml")).unwrap(),
        before
    );
    assert!(plugins.join("hello/hello.wasm").is_file());
    assert!(!workspace.path().join("escape.txt").exists());
    assert_eq!(entries(&plugins), vec!["hello"]);
}

// 9. sha256 verification: the digest of the archive bytes is accepted, a
//    different one is refused with both digests in the message.
#[test]
fn archive_sha256_is_verified() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let archive = zip_of_plugin();
    let digest = hash_bytes(&archive);
    // The Sha256 type round-trips through its hex form, like --sha256 does.
    let parsed: Sha256 = digest.to_hex().parse().unwrap();
    assert_eq!(parsed, digest);
    assert_eq!(digest.to_hex().len(), 64);

    let installed =
        install_from_archive_bytes(&archive, &plugins, &InstallOptions::new().verify(parsed))
            .unwrap();
    assert_eq!(installed.id, id("hello"));

    let other = tempdir().unwrap();
    let wrong = Sha256::parse_hex(&"ab".repeat(32)).unwrap();
    let error =
        install_from_archive_bytes(&archive, other.path(), &InstallOptions::new().verify(wrong))
            .unwrap_err();
    match &error {
        HostError::ChecksumMismatch { expected, found } => {
            assert_eq!(expected, &"ab".repeat(32));
            assert_eq!(found, &digest.to_hex());
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }
    assert_eq!(entries(other.path()), Vec::<String>::new());

    // Malformed hex is a distinct, clear error.
    assert!(matches!(
        Sha256::parse_hex("xyz"),
        Err(HostError::InvalidChecksum(_))
    ));
    assert!(matches!(
        Sha256::parse_hex(&"g".repeat(64)),
        Err(HostError::InvalidChecksum(_))
    ));
}

// 10. Directory sha256: stable across copies, changes with the content, and
//     a mismatch aborts before the plugin is swapped in.
#[test]
fn directory_sha256_is_verified() {
    let workspace = tempdir().unwrap();
    let source = source_plugin(workspace.path());
    let digest = hash_dir(&source).unwrap();

    // A second copy of the same tree hashes the same (no absolute paths).
    let copy = workspace.path().join("copy");
    fs::create_dir_all(copy.join("assets")).unwrap();
    for entry in ["plugin.toml", "hello.wasm", "assets/data.json"] {
        fs::copy(source.join(entry), copy.join(entry)).unwrap();
    }
    assert_eq!(hash_dir(&copy).unwrap(), digest);

    // Editing one file changes the digest, restoring it restores the digest.
    write(&copy.join("assets/data.json"), b"{}");
    assert_ne!(hash_dir(&copy).unwrap(), digest);
    write(&copy.join("assets/data.json"), br#"{"ok":true}"#);
    assert_eq!(hash_dir(&copy).unwrap(), digest);

    let plugins = workspace.path().join("plugins");
    let installed =
        install_from_dir_with(&source, &plugins, &InstallOptions::new().verify(digest)).unwrap();
    assert_eq!(installed.id, id("hello"));

    let other = tempdir().unwrap();
    let error = install_from_dir_with(
        &source,
        other.path(),
        &InstallOptions::new().verify(Sha256::from_bytes([1u8; 32])),
    )
    .unwrap_err();
    assert!(
        matches!(error, HostError::ChecksumMismatch { .. }),
        "{error:?}"
    );
    assert_eq!(entries(other.path()), Vec::<String>::new());
}

// 11. URL install against a local HTTP server on 127.0.0.1:0.
#[test]
fn install_from_url_with_a_local_http_server() {
    let archive = zip_of_plugin();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let handle = thread::spawn(move || {
        // Serve exactly one request: enough for one install.
        let (mut stream, _) = server.accept().unwrap();
        let mut request = [0u8; 1024];
        let read = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..read]).into_owned();
        assert!(request.starts_with("GET /hello.zip HTTP/1.1"), "{request}");
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/zip\r\nConnection: close\r\n\r\n",
            archive.len()
        )
        .unwrap();
        stream.write_all(&archive).unwrap();
    });

    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let url = format!("http://{address}/hello.zip");
    let installed = install_from_url(&url, &plugins, &InstallOptions::new()).unwrap();
    handle.join().unwrap();

    assert_eq!(installed.id, id("hello"));
    assert_eq!(installed.path, plugins.join("hello"));
    assert_eq!(installed.version, Version::new(1, 2, 3));
    assert!(installed.path.join("plugin.toml").is_file());
}

// 11b. A 404 from the server is a Download error, and nothing is installed.
#[test]
fn install_from_url_reports_http_errors() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let mut request = [0u8; 1024];
        let _ = stream.read(&mut request).unwrap();
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });

    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let error = install_from_url(
        &format!("http://{address}/missing.zip"),
        &plugins,
        &InstallOptions::new(),
    )
    .unwrap_err();
    handle.join().unwrap();
    assert!(matches!(error, HostError::Download { .. }), "{error:?}");
    // Nothing was even staged: the download failed before any directory.
    assert!(!plugins.exists());
}

// 12. uninstall removes the plugin directory and refuses a missing one.
#[test]
fn uninstall_removes_and_refuses_missing() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let installed = install_from_dir(&source_plugin(workspace.path()), &plugins).unwrap();

    let removed = uninstall(&plugins, &installed.id).unwrap();
    assert_eq!(removed, installed.path);
    assert!(!installed.path.exists());
    assert_eq!(entries(&plugins), Vec::<String>::new());

    let error = uninstall(&plugins, &installed.id).unwrap_err();
    match &error {
        HostError::NotInstalled(id) => assert_eq!(id, "hello"),
        other => panic!("expected NotInstalled, got {other:?}"),
    }
    assert!(error.to_string().contains("not installed"));
}

// 13. Archives without plugin.toml anywhere, or with the manifest too deep,
//     are refused with MissingManifest.
#[test]
fn archive_without_manifest_is_refused() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");

    let empty = zip_bytes(&[("readme.txt", b"nothing here")]);
    let error = install_from_archive_bytes(&empty, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(
        matches!(error, HostError::MissingManifest { .. }),
        "{error:?}"
    );

    // Two top-level directories: ambiguous, not normalized.
    let ambiguous = zip_bytes(&[
        ("a/plugin.toml", MANIFEST.as_bytes()),
        ("b/other.txt", b"x"),
    ]);
    let error =
        install_from_archive_bytes(&ambiguous, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(
        matches!(error, HostError::MissingManifest { .. }),
        "{error:?}"
    );

    // Manifest two levels deep is not a plugin layout.
    let deep = zip_bytes(&[("a/b/plugin.toml", MANIFEST.as_bytes())]);
    let error = install_from_archive_bytes(&deep, &plugins, &InstallOptions::new()).unwrap_err();
    assert!(
        matches!(error, HostError::MissingManifest { .. }),
        "{error:?}"
    );

    assert_eq!(entries(&plugins), Vec::<String>::new());
}

// 14. A directory source without plugin.toml or with an invalid manifest
//     fails before anything is installed.
#[test]
fn directory_source_must_have_a_valid_manifest() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");

    let plain = workspace.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    let error = install_from_dir(&plain, &plugins).unwrap_err();
    assert!(matches!(error, HostError::Io { .. }), "{error:?}");

    let invalid = workspace.path().join("invalid");
    write(&invalid.join("plugin.toml"), "id = \"Not A Valid Id\"");
    let error = install_from_dir(&invalid, &plugins).unwrap_err();
    assert!(matches!(error, HostError::Manifest { .. }), "{error:?}");
    // A refused install does not even create the plugin directory.
    assert!(!plugins.exists());
}

// 15. A zip entry with a Windows separator is refused: `..\\` must not slip
//     past the `..` check on a platform where `\` is a separator.
#[test]
fn zip_backslash_entries_are_refused() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let bytes = zip_bytes(&[
        ("plugin.toml", MANIFEST.as_bytes()),
        ("..\\escape.txt", b"pwned"),
    ]);
    let error = install_from_archive_bytes(&bytes, &plugins, &InstallOptions::new()).unwrap_err();
    match &error {
        HostError::UnsafeEntry { reason, .. } => assert_eq!(*reason, "backslash in path"),
        other => panic!("expected UnsafeEntry, got {other:?}"),
    }
    assert_eq!(entries(&plugins), Vec::<String>::new());
}

// 16. The public helpers agree with each other and with the files on disk.
#[test]
fn helpers_are_consistent() {
    let workspace = tempdir().unwrap();
    let source = source_plugin(workspace.path());

    // hash_bytes is plain SHA-256: known vector for the empty input.
    assert_eq!(
        hash_bytes(b"").to_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    // hash_dir changes when a file is added.
    let before = hash_dir(&source).unwrap();
    write(&source.join("extra.txt"), b"more");
    assert_ne!(hash_dir(&source).unwrap(), before);

    // install_from_archive on a file path matches the bytes variant.
    let archive = zip_bytes(&[("plugin.toml", MANIFEST.as_bytes())]);
    let archive_path = workspace.path().join("hello.zip");
    fs::write(&archive_path, &archive).unwrap();
    let installed = install_from_archive(
        &archive_path,
        &workspace.path().join("plugins"),
        &InstallOptions::new(),
    )
    .unwrap();
    assert_eq!(installed.id, id("hello"));

    // The Options builders are chainable and store what they are given.
    let digest = hash_bytes(&archive);
    let options = InstallOptions::new().overwrite(true).verify(digest);
    assert!(options.overwrite);
    assert_eq!(options.verify, Some(digest));
    // And the module itself is reachable from the crate root.
    assert_eq!(installer::hash_bytes(b"x"), hash_bytes(b"x"));
}

// Phase 18: the server/router install path refuses sidecar bundles; the
// explicit desktop installer (which backs `sidecar run`) still accepts them.
#[test]
fn wasm_only_install_rejects_sidecar_manifests() {
    let workspace = tempdir().unwrap();
    let plugins = workspace.path().join("plugins");
    let source = workspace.path().join("src-sidecar");
    write(
        &source.join("plugin.toml"),
        r#"id = "echo-sidecar"
name = "Echo sidecar"
version = "0.1.0"

[sidecar]
command = "echo"
args = []
"#,
    );

    let error = install_from_dir_with(&source, &plugins, &InstallOptions::new().wasm_only(true))
        .unwrap_err();
    assert!(
        matches!(error, HostError::SidecarNotAllowed { ref plugin } if plugin == "echo-sidecar"),
        "expected SidecarNotAllowed, got {error:?}"
    );
    assert!(!plugins.join("echo-sidecar").exists());

    let installed = install_from_dir_with(&source, &plugins, &InstallOptions::new()).unwrap();
    assert_eq!(installed.id, id("echo-sidecar"));
}
