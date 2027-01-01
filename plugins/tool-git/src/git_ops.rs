//! Pure gix operations for the tool-git plugin.
//!
//! Local repository operations run entirely in-process through `gix` (pure Rust,
//! no native `git` binary required), so they also work on hosts such as Android
//! where toybox ships no git. Network operations (`git.clone`, `git.fetch`,
//! `git.pull`, `git.push`) are delegated by `lib.rs` to the host's
//! `Context::exec("git", …)` seam and keep the `Process` capability.
//!
//! Every function takes the workspace root (which the WASI engine preopens at
//! `/workspace` with `FsPerms::ReadWrite` when the plugin declares the
//! `fs:workspace` capability) and returns an [`Outcome`] whose `stdout`/`stderr`
//! mirror what the equivalent `git` command line would have printed, wrapped as
//! `{status, stdout, stderr}` JSON by [`Outcome::to_json`].

use gix::bstr::{BStr, BString, ByteSlice};
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};
use gix::status::UntrackedFiles;
use std::path::Path;

// ---------------------------------------------------------------------------
// Outcome + error types
// ---------------------------------------------------------------------------

/// A command-style outcome: exit status plus captured stdout/stderr, which
/// `lib.rs` serialises as `{status, stdout, stderr}` for the caller.
#[derive(Debug, Clone)]
pub(crate) struct Outcome {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    /// A successful command with no output (exit 0).
    pub fn ok() -> Self {
        Self {
            status: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    /// A successful command that captured `stdout`.
    pub fn ok_stdout(stdout: String) -> Self {
        Self {
            status: 0,
            stdout,
            stderr: String::new(),
        }
    }

    /// A failing command with git's canonical `error:` prefix convention.
    pub fn fail_error(stderr: String) -> Self {
        Self {
            status: 128,
            stdout: String::new(),
            stderr: format!("error: {stderr}\n"),
        }
    }

    /// Serialize as the `{status, stdout, stderr}` JSON object the host expects.
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "status": self.status,
            "stdout": self.stdout,
            "stderr": self.stderr,
        }))
        .unwrap_or_else(|_| {
            br#"{"status":500,"stdout":"","stderr":"json encoding failed"}"#.to_vec()
        })
    }
}

/// A gix failure mapped to a message string; `lib.rs` wraps it into
/// `PluginError::Host { operation: "git", .. }` via its own `ops_err`.
#[derive(Debug, Clone)]
pub(crate) struct OpsError(pub String);

impl std::fmt::Display for OpsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for OpsError {}

impl From<String> for OpsError {
    fn from(s: String) -> Self {
        OpsError(s)
    }
}

impl From<&str> for OpsError {
    fn from(s: &str) -> Self {
        OpsError(s.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------

/// `git diff --stat` summary line, e.g. ` 2 files changed, 5 insertions(+), 3 deletions(-)`.
fn stat_summary(files: usize, adds: usize, dels: usize) -> String {
    let mut summary = format!(" {files} file{} changed", if files == 1 { "" } else { "s" });
    if adds > 0 {
        summary.push_str(&format!(
            ", {} insertion{}(+)",
            adds,
            if adds == 1 { "" } else { "s" }
        ));
    }
    if dels > 0 {
        summary.push_str(&format!(
            ", {} deletion{}(-)",
            dels,
            if dels == 1 { "" } else { "s" }
        ));
    }
    summary.push('\n');
    summary
}

/// `git diff --stat` graph, e.g. `+3 -2`, `+3`, `-2`.
fn format_graph(adds: usize, dels: usize) -> String {
    let mut graph = String::new();
    if adds > 0 {
        graph.push('+');
        graph.push_str(&adds.to_string());
    }
    if dels > 0 {
        if adds > 0 {
            graph.push(' ');
        }
        graph.push('-');
        graph.push_str(&dels.to_string());
    }
    graph
}

/// Count the number of lines in a byte buffer (used for diffstat estimates).
fn count_lines(data: &[u8]) -> usize {
    if data.is_empty() {
        0
    } else {
        data.iter().filter(|&&b| b == b'\n').count()
    }
}

// ---------------------------------------------------------------------------
// Public entry points used by lib.rs (one per local tool)
// ---------------------------------------------------------------------

/// Open the repository rooted at `workspace` (the host preopens it at
/// `/workspace` for the WASI guest).
pub(crate) fn open_repo(path: &Path) -> Result<gix::Repository, OpsError> {
    gix::open::Options::default()
        .open(path)
        .map(|ts| ts.to_thread_local())
        .map_err(|e| {
            OpsError(format!(
                "could not open repository at '{}': {e}",
                path.display()
            ))
        })
}

/// `git.init` — create a repository with a worktree in `workspace`.
///
/// `default_branch` sets the initial HEAD branch (default `main`, which is what
/// gix uses unless configured otherwise).
pub(crate) fn init(path: &Path, default_branch: Option<&str>) -> Result<Outcome, OpsError> {
    if let Some(branch) = default_branch {
        // Set init.defaultBranch before creating so HEAD points at it.
        let git_dir = path.join(".git");
        let _ = std::fs::create_dir_all(&git_dir);
        let config_path = git_dir.join("config");
        let existing = std::fs::read_to_string(&config_path).unwrap_or_default();
        let mut config = existing;
        let line = format!("\tdefaultBranch = {branch}\n");
        if !config.contains("defaultBranch") {
            if config.trim().is_empty() {
                config = format!("[core]\n{line}");
            } else {
                config.push_str(&line);
            }
            let _ = std::fs::write(&config_path, config);
        }
    }
    let repo =
        gix::init(path).map_err(|e| OpsError(format!("could not initialize repository: {e}")))?;
    let branch = default_branch
        .map(str::to_owned)
        .unwrap_or_else(|| head_branch_name(&repo).unwrap_or_else(|| "main".to_owned()));
    Ok(Outcome::ok_stdout(format!(
        "Initialized empty Git repository in {}\nOn branch {}\n",
        path.display(),
        branch
    )))
}

/// `git.status` — short branch plus working-tree status.
///
/// Output mirrors `git status --short --branch`:
/// `## <branch>` (or `## HEAD (no branch)` when detached), then one line per
/// change with a two-letter status code, e.g. ` M file`, `A  file`, `?? file`.
pub(crate) fn status(path: &Path) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let mut out = String::new();

    // Branch line.
    let head = repo.head().ok();
    match head {
        Some(head) => {
            if head.is_detached() {
                out.push_str("## HEAD (no branch)\n");
            } else {
                let name = head
                    .referent_name()
                    .map(|n| n.as_bstr().to_string())
                    .unwrap_or_else(|| "main".to_owned());
                let short = name.strip_prefix("refs/heads/").unwrap_or(&name);
                out.push_str(&format!("## {short}\n"));
            }
        }
        None => out.push_str("## No commits yet\n"),
    }

    // The status platform compares HEAD↔index (TreeIndex items) and
    // index↔worktree (IndexWorktree items), including untracked files.
    // It also handles unborn HEAD by diffing against the empty tree.
    let mut entries: std::collections::BTreeMap<String, (char, char)> =
        std::collections::BTreeMap::new();
    let platform = repo
        .status(gix::progress::Discard)
        .map_err(|e| OpsError(format!("status platform: {e}")))?;
    let iter = platform
        .untracked_files(UntrackedFiles::Files)
        .into_iter(Vec::<BString>::new())
        .map_err(|e| OpsError(format!("status iterator: {e}")))?;
    for item in iter {
        match item {
            Ok(gix::status::Item::TreeIndex(change)) => match change {
                gix::diff::index::ChangeRef::Addition { location, .. } => {
                    entries
                        .entry(location.as_bstr().to_string())
                        .or_insert((' ', ' '))
                        .0 = 'A';
                }
                gix::diff::index::ChangeRef::Deletion { location, .. } => {
                    entries
                        .entry(location.as_bstr().to_string())
                        .or_insert((' ', ' '))
                        .0 = 'D';
                }
                gix::diff::index::ChangeRef::Modification { location, .. } => {
                    entries
                        .entry(location.as_bstr().to_string())
                        .or_insert((' ', ' '))
                        .0 = 'M';
                }
                gix::diff::index::ChangeRef::Rewrite { location, .. } => {
                    entries
                        .entry(location.as_bstr().to_string())
                        .or_insert((' ', ' '))
                        .0 = 'R';
                }
            },
            Ok(gix::status::Item::IndexWorktree(iw)) => match iw {
                gix::status::index_worktree::Item::Modification {
                    rela_path, status, ..
                } => {
                    let y = match &status {
                        gix::status::plumbing::index_as_worktree::EntryStatus::Change(
                            gix::status::plumbing::index_as_worktree::Change::Removed,
                        ) => 'D',
                        gix::status::plumbing::index_as_worktree::EntryStatus::Change(
                            gix::status::plumbing::index_as_worktree::Change::Modification {
                                ..
                            },
                        ) => 'M',
                        gix::status::plumbing::index_as_worktree::EntryStatus::Change(
                            gix::status::plumbing::index_as_worktree::Change::Type { .. },
                        ) => 'T',
                        gix::status::plumbing::index_as_worktree::EntryStatus::Conflict {
                            ..
                        } => 'U',
                        _ => continue,
                    };
                    entries.entry(rela_path.to_string()).or_insert((' ', ' ')).1 = y;
                }
                gix::status::index_worktree::Item::DirectoryContents { entry, .. } => {
                    entries.insert(entry.rela_path.to_string(), ('?', '?'));
                }
                _ => {}
            },
            Err(_) => {}
        }
    }
    for (path, (x, y)) in entries {
        record_change(&mut out, x, y, path);
    }
    Ok(Outcome::ok_stdout(out))
}

/// `git.diff` — unified diff (or diffstat) of the working tree or index.
pub(crate) fn diff(
    path: &Path,
    staged: bool,
    stat: bool,
    path_filter: Option<&str>,
) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let head_tree = repo
        .head_tree_id_or_empty()
        .map_err(|e| OpsError(format!("head tree: {e}")))?;
    let head_tree = repo
        .find_tree(head_tree)
        .map_err(|e| OpsError(format!("head tree: {e}")))?;

    let changes = if staged {
        // HEAD tree vs index.
        let index_file = repo
            .index_or_empty()
            .map_err(|e| OpsError(format!("index: {e}")))?;
        let index_tree = tree_from_index(&repo, &index_file)?;
        repo.diff_tree_to_tree(Some(&head_tree), Some(&index_tree), None)
            .map_err(|e| OpsError(format!("diff: {e}")))?
    } else {
        // HEAD tree vs worktree.
        let worktree_tree = worktree_tree(&repo)?;
        repo.diff_tree_to_tree(Some(&head_tree), Some(&worktree_tree), None)
            .map_err(|e| OpsError(format!("diff: {e}")))?
    };

    let filtered: Vec<_> = changes
        .into_iter()
        .filter(|c| match path_filter {
            None => true,
            Some(f) => {
                let loc = c.location().as_bstr().to_string();
                loc == f || loc.starts_with(&format!("{f}/"))
            }
        })
        .collect();

    if stat {
        let mut adds = 0usize;
        let mut dels = 0usize;
        let mut stat_lines: Vec<(String, usize, usize)> = Vec::new();
        for change in &filtered {
            let (a, d) = match change {
                gix::diff::tree_with_rewrites::Change::Addition { id, .. } => {
                    let blob = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    (count_lines(&blob.data), 0)
                }
                gix::diff::tree_with_rewrites::Change::Deletion { id, .. } => {
                    let blob = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    (0, count_lines(&blob.data))
                }
                gix::diff::tree_with_rewrites::Change::Modification {
                    previous_id, id, ..
                } => {
                    let prev = repo
                        .find_object(*previous_id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    let cur = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    (count_lines(&cur.data), count_lines(&prev.data))
                }
                gix::diff::tree_with_rewrites::Change::Rewrite { source_id, id, .. } => {
                    let prev = repo
                        .find_object(*source_id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    let cur = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    (count_lines(&cur.data), count_lines(&prev.data))
                }
            };
            adds += a;
            dels += d;
            stat_lines.push((change.location().as_bstr().to_string(), a, d));
        }
        let mut out = String::new();
        for (p, a, d) in &stat_lines {
            let graph = format_graph(*a, *d);
            out.push_str(&format!(" {p} | {graph}\n"));
        }
        out.push_str(&stat_summary(stat_lines.len(), adds, dels));
        Ok(Outcome::ok_stdout(out))
    } else {
        let mut out = String::new();
        for change in &filtered {
            match change {
                gix::diff::tree_with_rewrites::Change::Addition { location, id, .. } => {
                    out.push_str(&format!(
                        "diff --git a/{location} b/{location}\nnew file mode 100644\n"
                    ));
                    let blob = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    append_patch(&mut out, b"", &blob.data);
                }
                gix::diff::tree_with_rewrites::Change::Deletion { location, id, .. } => {
                    out.push_str(&format!(
                        "diff --git a/{location} b/{location}\ndeleted file mode 100644\n"
                    ));
                    let blob = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    append_patch(&mut out, &blob.data, b"");
                }
                gix::diff::tree_with_rewrites::Change::Modification {
                    location,
                    previous_id,
                    id,
                    ..
                } => {
                    out.push_str(&format!("diff --git a/{location} b/{location}\n"));
                    let prev = repo
                        .find_object(*previous_id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    let cur = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    out.push_str(&format!("--- a/{location}\n+++ b/{location}\n"));
                    append_patch(&mut out, &prev.data, &cur.data);
                }
                gix::diff::tree_with_rewrites::Change::Rewrite {
                    location,
                    source_location,
                    ..
                } => {
                    out.push_str(&format!(
                        "diff --git a/{source_location} b/{location}\nsimilar index 100%\nrename from {source_location}\nrename to {location}\n"
                    ));
                }
            }
        }
        Ok(Outcome::ok_stdout(out))
    }
}

/// `git.log` — recent commits, one-line form.
pub(crate) fn log(
    path: &Path,
    limit: usize,
    path_filter: Option<&str>,
) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    // Unborn HEAD: no commits yet, so the log is empty.
    let head_id = match repo.head_commit().ok() {
        Some(c) => c.id,
        None => return Ok(Outcome::ok()),
    };
    let walk = repo
        .rev_walk([head_id])
        .all()
        .map_err(|e| OpsError(format!("rev walk: {e}")))?;
    let mut out = String::new();
    for info in walk.take(limit) {
        let info = info.map_err(|e| OpsError(format!("rev walk: {e}")))?;
        let commit = info
            .object()
            .map_err(|e| OpsError(format!("commit: {e}")))?;
        let subject = commit
            .message_raw_sloppy()
            .lines()
            .next()
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let author = commit
            .author()
            .map(|a| format!("{} {}", a.name, a.email))
            .unwrap_or_else(|_| "unknown <unknown>".to_owned());
        let id = commit.id;
        let short = short_id(&id);
        let date = commit
            .time()
            .map(|t| t.format_or_unix(gix::date::time::format::GIT_RFC2822))
            .unwrap_or_default();
        if let Some(f) = path_filter {
            let touched = commit_touched_path(&repo, &commit, f)?;
            if !touched {
                continue;
            }
        }
        out.push_str(&format!("{short} {date} ({author}) {subject}\n"));
    }
    Ok(Outcome::ok_stdout(out))
}

/// `git.show` — show one revision.
pub(crate) fn show(path: &Path, rev: &str, path_filter: Option<&str>) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let id = repo
        .rev_parse_single(BStr::new(rev.as_bytes()))
        .map_err(|e| OpsError(format!("'{rev}' is not a valid revision: {e}")))?;
    let commit = id
        .object()
        .map_err(|e| OpsError(format!("'{rev}' is not a commit: {e}")))?
        .into_commit();
    let tree = commit.tree().map_err(|e| OpsError(format!("tree: {e}")))?;
    let mut out = String::new();
    out.push_str(&format!("commit {}\n", commit.id));
    out.push_str(&format!(
        "Author: {}\n",
        commit
            .author()
            .map(|a| format!("{} {}", a.name, a.email))
            .unwrap_or_default()
    ));
    out.push_str(&format!(
        "Date:   {}\n",
        commit
            .time()
            .map(|t| t.format_or_unix(gix::date::time::format::GIT_RFC2822))
            .unwrap_or_default()
    ));
    out.push('\n');
    out.push_str(&format!(
        "    {}\n\n",
        commit
            .message_raw_sloppy()
            .lines()
            .next()
            .map(|l| String::from_utf8_lossy(l).into_owned())
            .unwrap_or_default()
            .trim()
    ));

    match path_filter {
        None => {
            out.push_str(&format!(" {}\n", tree.id));
            for entry in tree.iter() {
                let entry = entry.map_err(|e| OpsError(format!("tree entry: {e}")))?;
                out.push_str(&format!(
                    "{}\t{}\n",
                    entry.mode().value(),
                    String::from_utf8_lossy(entry.filename().as_bytes())
                ));
            }
        }
        Some(p) => {
            let entry = tree
                .lookup_entry([p].into_iter())
                .map_err(|e| OpsError(format!("path '{p}': {e}")))?
                .ok_or_else(|| OpsError(format!("path '{p}' not found in commit")))?;
            out.push_str(&format!(" {}\n", entry.id()));
            let blob = entry
                .object()
                .map_err(|e| OpsError(format!("blob: {e}")))?
                .into_blob();
            out.push_str(&String::from_utf8_lossy(&blob.data).into_owned());
        }
    }
    Ok(Outcome::ok_stdout(out))
}

/// `git.branch.list` — local branches with short ids.
pub(crate) fn branch_list(path: &Path) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let head_name = repo
        .head()
        .ok()
        .and_then(|h| h.referent_name().map(|n| n.as_bstr().to_string()));
    let mut out = String::new();
    let refs_platform = repo
        .references()
        .map_err(|e| OpsError(format!("references: {e}")))?;
    let refs = refs_platform
        .all()
        .map_err(|e| OpsError(format!("references iter: {e}")))?;
    let mut names: Vec<String> = refs
        .flatten()
        .filter_map(|r| {
            let name = r.name().as_bstr().to_string();
            name.strip_prefix("refs/heads/").map(str::to_owned)
        })
        .collect();
    names.sort();
    for name in names {
        let full = format!("refs/heads/{name}");
        let mut r = repo
            .find_reference(&full)
            .map_err(|e| OpsError(format!("reference '{full}': {e}")))?;
        let id = r
            .peel_to_id()
            .map(|id| short_id(&id.detach()))
            .unwrap_or_else(|_| "???????".to_owned());
        let head_short = head_name
            .as_deref()
            .map(|h| h.strip_prefix("refs/heads/").unwrap_or(h));
        let marker = if head_short == Some(name.as_str()) {
            "* "
        } else {
            "  "
        };
        out.push_str(&format!("{marker}{name} {id}\n"));
    }
    Ok(Outcome::ok_stdout(out))
}

/// `git.remote.list` — configured remotes with fetch/push URLs.
pub(crate) fn remote_list(path: &Path) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let mut out = String::new();
    for name in repo.remote_names() {
        let remote = repo
            .find_remote(name.as_bstr())
            .map_err(|e| OpsError(format!("remote '{name}': {e}")))?;
        let fetch = remote
            .url(gix::remote::Direction::Fetch)
            .map(|u| u.to_string())
            .unwrap_or_default();
        let push = remote
            .url(gix::remote::Direction::Push)
            .map(|u| u.to_string())
            .unwrap_or(fetch.clone());
        out.push_str(&format!(
            "{}\t{fetch} (fetch)\n{}\t{push} (push)\n",
            name.as_bstr(),
            name.as_bstr()
        ));
    }
    if out.is_empty() {
        out.push_str("(no remotes configured)\n");
    }
    Ok(Outcome::ok_stdout(out))
}

/// `git.add` — stage workspace-relative paths (deletions included).
pub(crate) fn add(path: &Path, paths: &[String]) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let index_file = repo
        .index_or_empty()
        .map_err(|e| OpsError(format!("index: {e}")))?;
    let mut state: gix::index::State = (**index_file).clone().into();
    for p in paths {
        let fs_path = path.join(p);
        if fs_path.exists() {
            let meta =
                std::fs::metadata(&fs_path).map_err(|e| OpsError(format!("stat '{p}': {e}")))?;
            let blob_id = write_blob(&repo, &fs_path)?;
            let mode = if is_executable(&meta) {
                gix::index::entry::Mode::FILE_EXECUTABLE
            } else {
                gix::index::entry::Mode::FILE
            };
            let stat = stat_of(&meta);
            state.dangerously_push_entry(
                stat,
                blob_id,
                gix::index::entry::Flags::empty(),
                mode,
                BStr::new(p.as_bytes()),
            );
        } else {
            // Deletion: remove matching entries.
            state.remove_entries(|_, path_bstr, _| path_bstr.as_bstr() == BStr::new(p.as_bytes()));
        }
    }
    state.sort_entries();
    let mut file = gix::index::File::from_state(state, repo.index_path());
    file.write(gix::index::write::Options::default())
        .map_err(|e| OpsError(format!("write index: {e}")))?;
    Ok(Outcome::ok())
}

/// `git.commit` — create a commit from staged changes.
///
/// `all` mirrors `git commit --all`: tracked modifications are staged first.
pub(crate) fn commit(path: &Path, message: &str, all: bool) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    // Handle unborn HEAD: no commits yet (no parent for the first commit).
    let head_id = repo.head_commit().ok().map(|c| c.id);

    if all {
        // Stage modifications of tracked files: index == HEAD tree for changed entries.
        if let Some(head_id) = head_id {
            let head_tree = repo
                .find_tree(head_id)
                .map_err(|e| OpsError(format!("tree: {e}")))?;
            let index_file = repo
                .index_or_empty()
                .map_err(|e| OpsError(format!("index: {e}")))?;
            let mut state: gix::index::State = (**index_file).clone().into();
            let worktree_tree = worktree_tree(&repo)?;
            let changes = repo
                .diff_tree_to_tree(Some(&head_tree), Some(&worktree_tree), None)
                .map_err(|e| OpsError(format!("diff: {e}")))?;
            for change in &changes {
                if let gix::diff::tree_with_rewrites::Change::Modification { id, .. } = change {
                    let blob = repo
                        .find_object(*id)
                        .map_err(|e| OpsError(format!("blob: {e}")))?;
                    state.dangerously_push_entry(
                        gix::index::entry::Stat::default(),
                        blob.id,
                        gix::index::entry::Flags::empty(),
                        gix::index::entry::Mode::FILE,
                        BStr::new(change.location().as_bstr().as_bytes()),
                    );
                }
            }
            state.sort_entries();
            let mut file = gix::index::File::from_state(state, repo.index_path());
            file.write(gix::index::write::Options::default())
                .map_err(|e| OpsError(format!("write index: {e}")))?;
        }
    }

    let index_file = repo
        .index_or_empty()
        .map_err(|e| OpsError(format!("index: {e}")))?;
    let tree_id = tree_from_index(&repo, &index_file)?;
    // tree_id is Id<'_>; get the ObjectId for commit_as
    let tree_oid = tree_id.id;

    let signature = actor_signature(&repo);
    let parents: Vec<gix::hash::ObjectId> = head_id.into_iter().collect();
    let branch = head_name_for_commit(&repo)?.unwrap_or_else(|| "HEAD".to_owned());
    let short_branch = branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&branch)
        .to_owned();
    let commit_id = repo
        .commit_as(
            signature,
            signature,
            branch.clone(),
            message,
            tree_oid,
            parents,
        )
        .map_err(|e| OpsError(format!("commit: {e}")))?;
    let subject = message.lines().next().unwrap_or("").trim().to_owned();
    Ok(Outcome::ok_stdout(format!(
        "[{} {short_branch}] {subject}\n",
        short_id(&commit_id.detach()),
    )))
}

/// `git.branch.create` — create a branch at HEAD or `start_point`.
pub(crate) fn branch_create(
    path: &Path,
    name: &str,
    start_point: Option<&str>,
) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let start = match start_point {
        Some(sp) => repo
            .rev_parse_single(BStr::new(sp.as_bytes()))
            .map(|id| id.detach())
            .map_err(|e| OpsError(format!("'{sp}' is not a valid start point: {e}")))?,
        None => {
            repo.head_commit()
                .map_err(|e| OpsError(format!("head commit: {e}")))?
                .id
        }
    };
    let full = format!("refs/heads/{name}");
    let full_name = FullName::try_from(full.as_str())
        .map_err(|e| OpsError(format!("invalid branch name: {e}")))?;
    repo.edit_references_as(
        [RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: BString::new(vec![]),
                },
                expected: PreviousValue::Any,
                new: Target::Object(start),
            },
            name: full_name,
            deref: false,
        }],
        Some(actor_signature(&repo)),
    )
    .map_err(|e| OpsError(format!("create branch '{name}': {e}")))?;
    Ok(Outcome::ok_stdout(format!(
        "branch '{name}' set up to track nothing\n"
    )))
}

/// `git.branch.delete` — delete a local branch (`force` skips merge check).
pub(crate) fn branch_delete(path: &Path, name: &str, force: bool) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let full = format!("refs/heads/{name}");
    let full_name = FullName::try_from(full.as_str())
        .map_err(|e| OpsError(format!("invalid branch name: {e}")))?;
    let mut r = repo
        .find_reference(&full)
        .map_err(|e| OpsError(format!("branch '{name}' not found: {e}")))?;
    let target_id = r
        .peel_to_id()
        .map(|id| id.detach())
        .map_err(|e| OpsError(format!("branch '{name}': {e}")))?;

    // HEAD must not point at this branch.
    if let Ok(head) = repo.head() {
        if let Some(head_ref) = head.referent_name() {
            if head_ref.as_bstr().as_bytes() == full.as_bytes() {
                return Ok(Outcome::fail_error(format!(
                    "cannot delete branch '{name}' checked out at HEAD"
                )));
            }
        }
    }

    if !force {
        // Require the branch to be merged into HEAD.
        if let Ok(head_commit) = repo.head_commit() {
            let base = repo
                .merge_base(head_commit.id, target_id)
                .map_err(|e| OpsError(format!("merge base: {e}")))?;
            if base.detach() != target_id {
                return Ok(Outcome::fail_error(format!(
                    "The branch '{name}' is not fully merged.\nIf you are sure you want to delete it, run 'git branch -D {name}'."
                )));
            }
        }
    }

    repo.edit_references_as(
        [RefEdit {
            change: Change::Delete {
                expected: PreviousValue::Any,
                log: RefLog::AndReference,
            },
            name: full_name,
            deref: false,
        }],
        Some(actor_signature(&repo)),
    )
    .map_err(|e| OpsError(format!("delete branch '{name}': {e}")))?;
    Ok(Outcome::ok_stdout(format!(
        "Deleted branch {name} (was {}).\n",
        short_id(&target_id)
    )))
}

/// `git.branch.switch` — check out an existing local branch.
pub(crate) fn branch_switch(path: &Path, name: &str) -> Result<Outcome, OpsError> {
    let repo = open_repo(path)?;
    let full = format!("refs/heads/{name}");
    let mut r = repo
        .find_reference(&full)
        .map_err(|e| OpsError(format!("branch '{name}' not found: {e}")))?;
    let target_id = r
        .peel_to_id()
        .map(|id| id.detach())
        .map_err(|e| OpsError(format!("branch '{name}': {e}")))?;

    // Update HEAD symbolic ref to the new branch.
    let head_full =
        FullName::try_from("HEAD").map_err(|e| OpsError(format!("invalid HEAD: {e}")))?;
    repo.edit_references_as(
        [RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: BString::new(vec![]),
                },
                expected: PreviousValue::Any,
                new: Target::Symbolic(
                    FullName::try_from(full.as_str())
                        .map_err(|e| OpsError(format!("invalid name: {e}")))?,
                ),
            },
            name: head_full,
            deref: false,
        }],
        Some(actor_signature(&repo)),
    )
    .map_err(|e| OpsError(format!("switch to '{name}': {e}")))?;

    // Update the worktree files to match the target tree.
    let target_commit = repo
        .find_commit(target_id)
        .map_err(|e| OpsError(format!("tree '{name}': {e}")))?;
    let target_tree = target_commit
        .tree()
        .map_err(|e| OpsError(format!("tree '{name}': {e}")))?;
    checkout_tree(path, &target_tree)?;
    Ok(Outcome::ok_stdout(format!("Switched to branch '{name}'\n")))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

/// Record a `git status --short` style line (X = index, Y = worktree).
fn record_change(out: &mut String, x: char, y: char, path: String) {
    out.push_str(&format!("{x}{y} {path}\n"));
}

/// `git` short-hash (7 hex chars, like `git rev-parse --short`).
fn short_id(id: &gix::hash::ObjectId) -> String {
    id.to_hex().to_string().chars().take(7).collect()
}

/// Whether a file should be staged with the executable bit.
fn is_executable(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// Build a `gix::index::entry::Stat` from filesystem metadata.
fn stat_of(meta: &std::fs::Metadata) -> gix::index::entry::Stat {
    let modified = meta.modified().ok();
    let secs = modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let nsecs = modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    gix::index::entry::Stat {
        mtime: gix::index::entry::stat::Time { secs, nsecs },
        ctime: gix::index::entry::stat::Time { secs, nsecs: 0 },
        dev: 0,
        ino: 0,
        uid: 0,
        gid: 0,
        size: meta.len() as u32,
    }
}

/// Write a file's content as a blob and return its object id.
fn write_blob(repo: &gix::Repository, fs_path: &Path) -> Result<gix::hash::ObjectId, OpsError> {
    let data = std::fs::read(fs_path)
        .map_err(|e| OpsError(format!("read '{}': {e}", fs_path.display())))?;
    let id = repo
        .write_blob(&data)
        .map_err(|e| OpsError(format!("write blob: {e}")))?;
    Ok(id.detach())
}

/// Resolve the committer identity from config with sane fallbacks.
fn identity(repo: &gix::Repository) -> (String, String) {
    let cfg = repo.config_snapshot();
    let name = cfg
        .string("user.name")
        .map(|b| b.to_string())
        .unwrap_or_else(|| "AIShop".to_owned());
    let email = cfg
        .string("user.email")
        .map(|b| b.to_string())
        .unwrap_or_else(|| "aishop@localhost".to_owned());
    (name, email)
}

/// Build a signature for this operation from git config or the plugin defaults.
///
/// The strings are leaked so the returned [`gix::actor::SignatureRef`] can be
/// passed to APIs that require a `'static` timestamp representation.
fn actor_signature(repo: &gix::Repository) -> gix::actor::SignatureRef<'static> {
    let (name, email) = identity(repo);
    let time = gix::date::Time::now_utc();
    let time_str: &'static str = Box::leak(
        time.format_or_unix(gix::date::time::format::RAW)
            .into_boxed_str(),
    );
    let name: &'static str = Box::leak(name.into_boxed_str());
    let email: &'static str = Box::leak(email.into_boxed_str());
    gix::actor::SignatureRef {
        name: BStr::new(name.as_bytes()),
        email: BStr::new(email.as_bytes()),
        time: time_str,
    }
}

/// The branch name HEAD currently points at (for the commit output line).
fn head_name_for_commit(repo: &gix::Repository) -> Result<Option<String>, OpsError> {
    Ok(repo
        .head()
        .ok()
        .and_then(|h| h.referent_name().map(|n| n.as_bstr().to_string())))
}

/// The current branch name (for `git init` output).
fn head_branch_name(repo: &gix::Repository) -> Option<String> {
    head_name_for_commit(repo).ok().flatten()
}

/// Whether a commit touched `path` (used by `git.log` with a path filter).
fn commit_touched_path(
    _repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    path: &str,
) -> Result<bool, OpsError> {
    let tree = commit.tree().map_err(|e| OpsError(format!("tree: {e}")))?;
    Ok(tree
        .lookup_entry([path].into_iter())
        .map_err(|e| OpsError(format!("lookup: {e}")))?
        .is_some())
}

/// Build a tree from an index snapshot using the tree editor.
fn tree_from_index<'repo>(
    repo: &'repo gix::Repository,
    index: &gix::worktree::Index,
) -> Result<gix::Tree<'repo>, OpsError> {
    // Deref Rc<FileSnapshot<File>> to the index File (which derefs to State).
    let empty_tree_id = gix::hash::ObjectId::empty_tree(repo.object_hash());
    let mut editor = repo
        .edit_tree(empty_tree_id)
        .map_err(|e| OpsError(format!("edit tree: {e}")))?;
    // Deref the snapshot to the index state.
    let state: &gix::index::State = index;
    for entry in state.entries() {
        let path_bstr = entry.path(state).as_bstr().to_string();
        let mode = entry.mode;
        let kind = if mode.is_sparse() {
            gix::objs::tree::EntryKind::Tree
        } else if mode.is_submodule() {
            gix::objs::tree::EntryKind::Commit
        } else if mode == gix::index::entry::Mode::SYMLINK {
            gix::objs::tree::EntryKind::Link
        } else if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
            gix::objs::tree::EntryKind::BlobExecutable
        } else {
            gix::objs::tree::EntryKind::Blob
        };
        editor
            .upsert(path_bstr, kind, entry.id)
            .map_err(|e| OpsError(format!("upsert: {e}")))?;
    }
    let id = editor
        .write()
        .map_err(|e| OpsError(format!("write tree: {e}")))?;
    repo.find_tree(id)
        .map_err(|e| OpsError(format!("find tree: {e}")))
}

/// Build a tree representing the current worktree state by walking the workdir.
fn worktree_tree<'repo>(repo: &'repo gix::Repository) -> Result<gix::Tree<'repo>, OpsError> {
    let empty_tree_id = gix::hash::ObjectId::empty_tree(repo.object_hash());
    let mut editor = repo
        .edit_tree(empty_tree_id)
        .map_err(|e| OpsError(format!("edit tree: {e}")))?;
    let workdir = repo
        .workdir()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    collect_tree_from_dir(&mut editor, &workdir, repo)?;
    let id = editor
        .write()
        .map_err(|e| OpsError(format!("write tree: {e}")))?;
    repo.find_tree(id)
        .map_err(|e| OpsError(format!("find tree: {e}")))
}

/// Recursively collect files from a directory into the tree editor.
fn collect_tree_from_dir(
    editor: &mut gix::object::tree::Editor<'_>,
    dir: &Path,
    repo: &gix::Repository,
) -> Result<(), OpsError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| OpsError(format!("read dir '{}': {e}", dir.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        if path.is_dir() {
            collect_tree_from_dir(editor, &path, repo)?;
        } else if path.is_file() {
            let blob_id = write_blob(repo, &path)?;
            let meta = std::fs::metadata(&path).map_err(|e| OpsError(format!("stat: {e}")))?;
            let kind = if is_executable(&meta) {
                gix::objs::tree::EntryKind::BlobExecutable
            } else {
                gix::objs::tree::EntryKind::Blob
            };
            editor
                .upsert(name, kind, blob_id)
                .map_err(|e| OpsError(format!("upsert: {e}")))?;
        }
    }
    Ok(())
}

/// Append a simple unified-style patch comparing `before` and `after` bytes.
fn append_patch(out: &mut String, before: &[u8], after: &[u8]) {
    let before_lines: Vec<&[u8]> = split_lines(before);
    let after_lines: Vec<&[u8]> = split_lines(after);
    // Common prefix.
    let mut i = 0;
    while i < before_lines.len() && i < after_lines.len() && before_lines[i] == after_lines[i] {
        i += 1;
    }
    // Common suffix.
    let mut jb = before_lines.len();
    let mut ja = after_lines.len();
    while jb > i && ja > i && before_lines[jb - 1] == after_lines[ja - 1] {
        jb -= 1;
        ja -= 1;
    }
    for &line in &before_lines[..i] {
        out.push_str(&format!(" {}\n", String::from_utf8_lossy(line).trim_end()));
    }
    for &line in &before_lines[i..jb] {
        out.push_str(&format!("-{}\n", String::from_utf8_lossy(line).trim_end()));
    }
    for &line in &after_lines[i..ja] {
        out.push_str(&format!("+{}\n", String::from_utf8_lossy(line).trim_end()));
    }
    for &line in &before_lines[jb..] {
        out.push_str(&format!(" {}\n", String::from_utf8_lossy(line).trim_end()));
    }
}

/// Split bytes into lines including their terminators.
fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (idx, &b) in data.iter().enumerate() {
        if b == b'\n' {
            lines.push(&data[start..=idx]);
            start = idx + 1;
        }
    }
    if start < data.len() {
        lines.push(&data[start..]);
    }
    lines
}

/// Materialise `tree` into the worktree (for `git.branch.switch`).
fn checkout_tree(workdir: &Path, tree: &gix::Tree<'_>) -> Result<(), OpsError> {
    for entry in tree.iter() {
        let entry = entry.map_err(|e| OpsError(format!("tree entry: {e}")))?;
        match entry.mode().kind() {
            gix::objs::tree::EntryKind::Blob | gix::objs::tree::EntryKind::BlobExecutable => {
                let blob = entry
                    .object()
                    .map_err(|e| OpsError(format!("blob: {e}")))?
                    .into_blob();
                let dest = workdir.join(entry.filename().as_bstr().to_string());
                if let Some(parent) = dest.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&dest, &blob.data)
                    .map_err(|e| OpsError(format!("write '{}': {e}", dest.display())))?;
            }
            gix::objs::tree::EntryKind::Tree => {
                let dir = workdir.join(entry.filename().as_bstr().to_string());
                let _ = std::fs::create_dir_all(&dir);
                let sub = entry
                    .object()
                    .map_err(|e| OpsError(format!("tree: {e}")))?
                    .into_tree();
                checkout_tree(&dir, &sub)?;
            }
            gix::objs::tree::EntryKind::Link => {
                let blob = entry
                    .object()
                    .map_err(|e| OpsError(format!("blob: {e}")))?
                    .into_blob();
                let dest = workdir.join(entry.filename().as_bstr().to_string());
                let target = String::from_utf8_lossy(&blob.data).into_owned();
                let _ = std::fs::remove_file(&dest);
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &dest)
                    .map_err(|e| OpsError(format!("symlink: {e}")))?;
                #[cfg(not(unix))]
                std::fs::write(&dest, target.as_bytes())
                    .map_err(|e| OpsError(format!("write symlink: {e}")))?;
            }
            gix::objs::tree::EntryKind::Commit => {
                // Submodules are skipped in this minimal implementation.
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn init_creates_main_branch() {
        let tmp = TempDir::new().unwrap();
        let repo = gix::init(tmp.path()).expect("init repo");
        let head = repo.head().unwrap();
        assert!(!head.is_detached());
        assert_eq!(head.referent_name().unwrap().as_bstr(), "refs/heads/main");
    }

    #[test]
    fn status_unborn_lists_untracked() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("hello.txt"), "hello\n").unwrap();
        let out = status(tmp.path()).unwrap();
        assert_eq!(out.status, 0);
        assert!(out.stdout.contains("?? hello.txt"), "got: {}", out.stdout);
    }

    #[test]
    fn add_then_status_staged() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("a.txt"), "a\n").unwrap();
        add(tmp.path(), &["a.txt".to_owned()]).unwrap();
        let out = status(tmp.path()).unwrap();
        // Starting from an unborn HEAD, a staged file is an index addition.
        assert!(out.stdout.contains("A  a.txt"), "got: {}", out.stdout);
        assert!(!out.stdout.contains("?? a.txt"), "got: {}", out.stdout);
    }

    #[test]
    fn commit_produces_log_and_show() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("f.txt"), "content\n").unwrap();
        add(tmp.path(), &["f.txt".to_owned()]).unwrap();
        let out = commit(tmp.path(), "first commit", false).unwrap();
        assert_eq!(out.status, 0);
        assert!(out.stdout.contains("first commit"), "got: {}", out.stdout);

        let log = log(tmp.path(), 20, None).unwrap();
        assert!(log.stdout.contains("first commit"), "got: {}", log.stdout);

        let show = show(tmp.path(), "HEAD", None).unwrap();
        assert!(show.stdout.contains("commit "), "got: {}", show.stdout);
        assert!(show.stdout.contains("first commit"), "got: {}", show.stdout);
    }

    #[test]
    fn branch_create_delete_switch() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("f.txt"), "x\n").unwrap();
        add(tmp.path(), &["f.txt".to_owned()]).unwrap();
        commit(tmp.path(), "init", false).unwrap();

        branch_create(tmp.path(), "feature", None).unwrap();
        let list = branch_list(tmp.path()).unwrap();
        assert!(list.stdout.contains("feature"), "got: {}", list.stdout);

        branch_switch(tmp.path(), "feature").unwrap();
        let repo = open_repo(tmp.path()).unwrap();
        let head = repo.head().unwrap();
        assert_eq!(
            head.referent_name().unwrap().as_bstr(),
            "refs/heads/feature"
        );

        // Deleting the checked-out branch is refused, so switch back first.
        branch_switch(tmp.path(), "main").unwrap();
        branch_delete(tmp.path(), "feature", false).unwrap();
        let list = branch_list(tmp.path()).unwrap();
        assert!(!list.stdout.contains("feature"), "got: {}", list.stdout);
    }

    #[test]
    fn diff_stat_and_patch() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("d.txt"), "one\n").unwrap();
        add(tmp.path(), &["d.txt".to_owned()]).unwrap();
        commit(tmp.path(), "add d", false).unwrap();

        // Modify the file.
        std::fs::write(tmp.path().join("d.txt"), "one\ntwo\n").unwrap();
        let stat = diff(tmp.path(), false, true, None).unwrap();
        assert!(stat.stdout.contains("file changed"), "got: {}", stat.stdout);
        assert!(stat.stdout.contains("insertion"), "got: {}", stat.stdout);

        let patch = diff(tmp.path(), false, false, None).unwrap();
        assert!(patch.stdout.contains("diff --git"), "got: {}", patch.stdout);
        assert!(patch.stdout.contains("+two"), "got: {}", patch.stdout);
    }

    #[test]
    fn remote_list_empty() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        let out = remote_list(tmp.path()).unwrap();
        assert!(out.stdout.contains("no remotes"), "got: {}", out.stdout);
    }

    #[test]
    fn stat_summary_format() {
        let s = stat_summary(2, 5, 3);
        assert!(s.contains("2 files changed"), "got: {s}");
        assert!(s.contains("insertion"), "got: {s}");
        assert!(s.contains("deletion"), "got: {s}");
    }

    #[test]
    fn format_graph_variants() {
        assert_eq!(format_graph(3, 2), "+3 -2");
        assert_eq!(format_graph(3, 0), "+3");
        assert_eq!(format_graph(0, 2), "-2");
        assert_eq!(format_graph(0, 0), "");
    }

    #[test]
    fn outcome_json_roundtrip() {
        let out = Outcome::ok_stdout("hi".to_owned());
        let v: serde_json::Value = serde_json::from_slice(&out.to_json()).unwrap();
        assert_eq!(v["status"], 0);
        assert_eq!(v["stdout"], "hi");
        assert_eq!(v["stderr"], "");
    }
}
