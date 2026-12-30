//! Capability matching shared by every [`Context`](crate::Context)
//! implementation.

use kernel::Capability;

/// Whether holding `granted` is enough to satisfy `requested`.
///
/// Exact variants match themselves. A granted `http` capability matches a
/// request for a subset of its hosts, and a granted `fs` capability matches a
/// path under one of its roots. The host still performs the authoritative
/// check (canonical paths, redirects, DNS); this is the guest-side guard that
/// fails early and with a clear error.
pub fn allows(granted: &Capability, requested: &Capability) -> bool {
    match (granted, requested) {
        (Capability::Http(_), Capability::Http(hosts)) => {
            hosts.iter().all(|host| allows_http(granted, host))
        }
        (Capability::Fs(_), Capability::Fs(paths)) => {
            paths.iter().all(|path| allows_fs(granted, path))
        }
        (Capability::Service(_), Capability::Service(name)) => allows_service(granted, name),
        (Capability::Log, Capability::Log)
        | (Capability::Kv, Capability::Kv)
        | (Capability::Kv, Capability::Storage)
        | (Capability::Storage, Capability::Kv)
        | (Capability::Storage, Capability::Storage)
        | (Capability::Secrets, Capability::Secrets)
        | (Capability::Process, Capability::Process)
        | (Capability::Ui, Capability::Ui) => true,
        _ => false,
    }
}

/// Whether `path` is inside `root` (the project directory).
pub fn is_under(path: &str, root: &str) -> bool {
    under(path, root)
}

/// Whether `granted` is an `http` capability that lists `host`.
///
/// Hosts are compared verbatim (lowercase, no scheme, no port), because the
/// manifest is written by the host operator and the runtime resolves the URL
/// before it compares. Subdomains are *not* implied: `api.example.com` does
/// not grant `example.com`.
///
/// The single entry `*` grants every host. That is the escape hatch a plugin
/// needs when the operator picks the endpoint at run time — a model plugin
/// whose Base URL is typed into the UI cannot know its host in advance — and
/// it is exactly the glob `extism` applies to `allowed_hosts`, so the
/// guest-side guard and the runtime's manifest stay in agreement instead of
/// the guest rejecting what the runtime already permits.
pub fn allows_http(granted: &Capability, host: &str) -> bool {
    matches!(
        granted,
        Capability::Http(hosts) if hosts.iter().any(|allowed| allowed == "*" || allowed == host)
    )
}

/// Whether `granted` is an `fs` capability whose roots contain `path`.
///
/// This is a plain string check: the host resolves `.`, `..`, symlinks and
/// platform separators before it trusts a path, and the SDK repeats the check
/// only to fail fast.
pub fn allows_fs(granted: &Capability, path: &str) -> bool {
    matches!(granted, Capability::Fs(roots) if roots.iter().any(|root| under(path, root)))
}

/// Whether `granted` is a `service` capability that names `service`.
///
/// An exact name matches one role: `service:model` does not grant
/// `service:embedding`. The one wildcard is `service:*`, which grants
/// every role the bridge publishes — the manifest choice an orchestrator
/// (`agent`) makes when it must reach any installed plugin.
pub fn allows_service(granted: &Capability, service: &str) -> bool {
    matches!(granted, Capability::Service(name) if name == service || name == "*")
}

/// Whether `path` is `root` itself or below it, lexically.
///
/// Public inside the crate so the read guard can share the same rule.
///
/// A path with a `..` component is never accepted: it could climb out of the
/// root, and only the host can resolve it safely (after canonicalization).
pub(crate) fn under(path: &str, root: &str) -> bool {
    if path.split('/').any(|component| component == "..") {
        return false;
    }
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use kernel::Capability;

    use super::{allows, allows_fs, allows_http, allows_service};

    #[test]
    fn exact_variants_match_themselves_only() {
        assert!(allows(&Capability::Log, &Capability::Log));
        assert!(allows(&Capability::Kv, &Capability::Kv));
        assert!(allows(&Capability::Secrets, &Capability::Secrets));
        assert!(allows(&Capability::Process, &Capability::Process));
        assert!(allows(&Capability::Ui, &Capability::Ui));
        assert!(!allows(&Capability::Log, &Capability::Kv));
        assert!(!allows(&Capability::Kv, &Capability::Log));
        assert!(!allows(&Capability::Ui, &Capability::Log));
        assert!(!allows(&Capability::Log, &Capability::Ui));
    }

    #[test]
    fn http_grants_a_subset_of_hosts() {
        let granted = Capability::Http(vec!["api.example.com".into(), "cdn.example.com".into()]);
        assert!(allows_http(&granted, "api.example.com"));
        assert!(allows_http(&granted, "cdn.example.com"));
        assert!(!allows_http(&granted, "other.example.com"));
        assert!(!allows_http(&granted, "example.com"));
        assert!(!allows_http(&Capability::Log, "api.example.com"));

        assert!(allows(
            &granted,
            &Capability::Http(vec!["api.example.com".into()])
        ));
        assert!(!allows(
            &granted,
            &Capability::Http(vec!["evil.example.com".into()])
        ));
    }

    #[test]
    fn a_wildcard_grants_every_host_but_nothing_grants_it_back() {
        let wildcard = Capability::Http(vec!["*".into()]);
        assert!(allows_http(&wildcard, "api.openai.com"));
        assert!(allows_http(&wildcard, "127.0.0.1"));
        assert!(allows_http(&wildcard, "zen.example"));
        assert!(allows(
            &wildcard,
            &Capability::Http(vec!["anything.example".into()])
        ));

        // A literal host list is not a wildcard: `*` must be written as `*`.
        let literal = Capability::Http(vec!["api.example.com".into()]);
        assert!(!allows_http(&literal, "*"));
        assert!(!allows_http(&Capability::Log, "*"));
    }

    #[test]
    fn fs_grants_paths_under_a_root() {
        let granted = Capability::Fs(vec!["/data/workspace".into()]);
        assert!(allows_fs(&granted, "/data/workspace"));
        assert!(allows_fs(&granted, "/data/workspace/notes/today.md"));
        assert!(!allows_fs(&granted, "/data/workspace-other/file"));
        assert!(!allows_fs(&granted, "/data"));
        assert!(!allows_fs(&granted, "/data/workspace/../secret"));
        assert!(!allows_fs(&granted, "/data/workspace/notes/../../secret"));
        assert!(allows_fs(&granted, "/data/workspace/notes/./today.md"));
        assert!(!allows_fs(&Capability::Kv, "/data/workspace"));
    }

    #[test]
    fn services_match_exactly_and_nothing_else_grants_them() {
        let granted = Capability::Service("model".into());
        assert!(allows_service(&granted, "model"));
        assert!(!allows_service(&granted, "embedding"));
        assert!(!allows_service(&Capability::Log, "model"));
        assert!(!allows_service(
            &Capability::Http(vec!["model".into()]),
            "model"
        ));

        assert!(allows(&granted, &Capability::Service("model".into())));
        assert!(!allows(&granted, &Capability::Service("other".into())));
        assert!(!allows(&granted, &Capability::Log));
    }

    #[test]
    fn the_service_wildcard_grants_every_role() {
        let granted = Capability::Service("*".into());
        assert!(allows_service(&granted, "model"));
        assert!(allows_service(&granted, "store"));
        assert!(allows_service(&granted, "logs"));
        assert!(allows(&granted, &Capability::Service("shell".into())));
        // The wildcard is a Service grant and nothing else.
        assert!(!allows(&granted, &Capability::Log));
        assert!(!allows_service(&Capability::Kv, "model"));
    }

    #[test]
    fn a_requested_set_must_be_covered_entirely() {
        let granted = Capability::Http(vec!["a.example.com".into()]);
        assert!(allows(
            &granted,
            &Capability::Http(vec!["a.example.com".into()])
        ));
        assert!(!allows(
            &granted,
            &Capability::Http(vec!["a.example.com".into(), "b.example.com".into()])
        ));
    }
}
