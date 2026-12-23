use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex, MutexGuard},
};

use semver::{Version, VersionReq};

use crate::{Capability, KernelError, LifecycleEvent, Manifest, PluginId, Service};

/// Where a plugin is in its lifecycle.
///
/// ```text
/// registered -> loaded -> started -> stopped -> started
///       \           \         \
///        `-----------+---------+--> failed
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    Registered,
    Loaded,
    Started,
    Stopped,
    Failed(String),
}

impl PluginState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Loaded => "loaded",
            Self::Started => "started",
            Self::Stopped => "stopped",
            Self::Failed(_) => "failed",
        }
    }
}

/// Read-only view of a registered plugin.
///
/// `enabled` is an operator switch that is independent of `state`: disabling a
/// plugin stops it (when possible) but keeps its manifest, its record and its
/// published service entries registered, so enabling it again restores
/// everything without a reinstall. A disabled plugin is never startable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSummary {
    pub id: PluginId,
    pub name: String,
    pub version: Version,
    pub state: PluginState,
    pub enabled: bool,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub capabilities: Vec<Capability>,
    pub granted: Vec<Capability>,
}

/// Read-only view of a provided service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub name: String,
    pub version: Version,
    pub provider: PluginId,
}

#[derive(Debug)]
struct PluginRecord {
    manifest: Manifest,
    state: PluginState,
    /// Operator switch, independent of `state`. A disabled plugin keeps its
    /// record and its published service entries, but cannot load, start or
    /// provide, and its services disappear from `require`/`service` lookups.
    ///
    /// We deliberately model this as a flag instead of a `PluginState::Disabled`
    /// variant: the lifecycle state machine stays exactly as it was (a disabled
    /// plugin is `Stopped` or earlier), while enable/disable is a separate axis
    /// that never loses the lifecycle history or a `Failed(reason)`.
    enabled: bool,
    granted: BTreeSet<Capability>,
}

struct ServiceEntry {
    version: Version,
    provider: PluginId,
    value: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for ServiceEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceEntry")
            .field("version", &self.version)
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct Inner {
    plugins: BTreeMap<PluginId, PluginRecord>,
    services: BTreeMap<String, ServiceEntry>,
    events: Vec<LifecycleEvent>,
}

impl Inner {
    fn plugin(&self, id: &PluginId) -> Result<&PluginRecord, KernelError> {
        self.plugins
            .get(id)
            .ok_or_else(|| KernelError::PluginNotRegistered(id.to_string()))
    }

    fn plugin_mut(&mut self, id: &PluginId) -> Result<&mut PluginRecord, KernelError> {
        self.plugins
            .get_mut(id)
            .ok_or_else(|| KernelError::PluginNotRegistered(id.to_string()))
    }

    /// The registered plugin that claims `service` at a version matching
    /// `required`. When several plugins claim it, the highest version wins and
    /// ties are broken by plugin id, so resolution is deterministic. Disabled
    /// plugins are skipped: their services are withdrawn from lookup while the
    /// record itself stays registered.
    fn provider_for(&self, service: &str, required: &VersionReq) -> Option<(&PluginId, &Version)> {
        self.provider_matching(service, required, true)
    }

    /// Same as [`Self::provider_for`] but over every registered plugin, even
    /// disabled ones. `startup_order` needs the static dependency graph so a
    /// disabled provider does not make the whole order fail: boot skips
    /// disabled plugins and lets their dependents fail one by one with a clear
    /// error instead.
    fn provider_for_any(
        &self,
        service: &str,
        required: &VersionReq,
    ) -> Option<(&PluginId, &Version)> {
        self.provider_matching(service, required, false)
    }

    fn provider_matching(
        &self,
        service: &str,
        required: &VersionReq,
        enabled_only: bool,
    ) -> Option<(&PluginId, &Version)> {
        let mut candidates: Vec<(&PluginId, &Version)> = self
            .plugins
            .values()
            .filter(|plugin| !enabled_only || plugin.enabled)
            .filter_map(|plugin| {
                let version = plugin.manifest.provides.get(service)?;
                required
                    .matches(version)
                    .then_some((&plugin.manifest.id, version))
            })
            .collect();
        candidates.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
        candidates.pop()
    }

    fn transition(record: &mut PluginRecord, to: PluginState) -> Result<(), KernelError> {
        let allowed = matches!(
            (&record.state, &to),
            (PluginState::Registered, PluginState::Loaded)
                | (PluginState::Loaded, PluginState::Started)
                | (PluginState::Stopped, PluginState::Started)
                | (PluginState::Started, PluginState::Stopped)
                | (
                    PluginState::Registered
                        | PluginState::Loaded
                        | PluginState::Started
                        | PluginState::Stopped,
                    PluginState::Failed(_)
                )
        );
        if !allowed {
            return Err(KernelError::InvalidTransition {
                plugin: record.manifest.id.to_string(),
                from: record.state.label().to_string(),
                to: to.label().to_string(),
            });
        }
        record.state = to;
        Ok(())
    }

    /// Another registered plugin whose requirements are satisfied by what
    /// `plugin` claims to provide.
    fn dependent_of(&self, plugin: &PluginId, only_started: bool) -> Option<PluginId> {
        let target = self.plugins.get(plugin)?;
        self.plugins
            .values()
            .filter(|other| other.manifest.id != *plugin)
            .filter(|other| !only_started || matches!(other.state, PluginState::Started))
            .find(|other| {
                other.manifest.requires.iter().any(|(service, required)| {
                    target
                        .manifest
                        .provides
                        .get(service)
                        .is_some_and(|version| required.matches(version))
                })
            })
            .map(|other| other.manifest.id.clone())
    }

    fn dependencies(&self, plugin: &PluginId) -> Result<Vec<PluginId>, KernelError> {
        let record = self.plugin(plugin)?;
        let mut dependencies = Vec::new();
        for (service, required) in &record.manifest.requires {
            match self.provider_for_any(service, required) {
                Some((provider, _)) => dependencies.push(provider.clone()),
                None => {
                    return Err(KernelError::UnresolvedDependency {
                        plugin: plugin.to_string(),
                        service: service.clone(),
                        required: required.to_string(),
                    });
                }
            }
        }
        Ok(dependencies)
    }

    fn summary(record: &PluginRecord) -> PluginSummary {
        PluginSummary {
            id: record.manifest.id.clone(),
            name: record.manifest.name.clone(),
            version: record.manifest.version.clone(),
            state: record.state.clone(),
            enabled: record.enabled,
            provides: record.manifest.provides.keys().cloned().collect(),
            requires: record.manifest.requires.keys().cloned().collect(),
            capabilities: record.manifest.capabilities.iter().cloned().collect(),
            granted: record.granted.iter().cloned().collect(),
        }
    }

    /// Refuse an operation on a plugin the operator disabled.
    fn ensure_enabled(&self, id: &PluginId) -> Result<(), KernelError> {
        if self.plugin(id)?.enabled {
            Ok(())
        } else {
            Err(KernelError::PluginDisabled {
                plugin: id.to_string(),
            })
        }
    }
}

/// The kernel registry: every plugin, service, grant and lifecycle event lives
/// here. It performs no I/O and knows nothing about agents, models, tools or
/// storage; those arrive as plugins through the host.
#[derive(Debug, Default)]
pub struct Registry {
    inner: Mutex<Inner>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Register a plugin from its manifest. Its services are not available
    /// until the plugin loads and provides them.
    pub fn register(&self, manifest: Manifest) -> Result<PluginId, KernelError> {
        let mut inner = self.lock();
        let id = manifest.id.clone();
        if inner.plugins.contains_key(&id) {
            return Err(KernelError::PluginAlreadyRegistered(id.to_string()));
        }
        for service in manifest.provides.keys() {
            if inner.services.contains_key(service) {
                return Err(KernelError::ServiceAlreadyProvided {
                    name: service.clone(),
                });
            }
        }
        inner.plugins.insert(
            id.clone(),
            PluginRecord {
                manifest,
                state: PluginState::Registered,
                enabled: true,
                granted: BTreeSet::new(),
            },
        );
        inner
            .events
            .push(LifecycleEvent::Registered { plugin: id.clone() });
        Ok(id)
    }

    /// Remove a plugin. It must be stopped and no other registered plugin may
    /// depend on it. Its services disappear with it.
    pub fn unregister(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        let state = inner.plugin(plugin)?.state.clone();
        if state == PluginState::Started {
            return Err(KernelError::InvalidTransition {
                plugin: plugin.to_string(),
                from: state.label().to_string(),
                to: "unregistered".to_string(),
            });
        }
        if let Some(by) = inner.dependent_of(plugin, false) {
            return Err(KernelError::PluginInUse {
                plugin: plugin.to_string(),
                by: by.to_string(),
            });
        }
        inner.services.retain(|_, entry| entry.provider != *plugin);
        inner.plugins.remove(plugin);
        Ok(())
    }

    /// Grant one capability the manifest asked for. The runtime enforces it.
    pub fn grant(&self, plugin: &PluginId, capability: Capability) -> Result<(), KernelError> {
        let mut inner = self.lock();
        {
            let record = inner.plugin_mut(plugin)?;
            if !record.manifest.capabilities.contains(&capability) {
                return Err(KernelError::CapabilityNotRequested {
                    plugin: plugin.to_string(),
                    capability: capability.to_string(),
                });
            }
            record.granted.insert(capability.clone());
        }
        inner.events.push(LifecycleEvent::Granted {
            plugin: plugin.clone(),
            capability,
        });
        Ok(())
    }

    /// Verify that every dependency has a registered provider, then move the
    /// plugin to `loaded`.
    pub fn load(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        inner.ensure_enabled(plugin)?;
        {
            let record = inner.plugin(plugin)?;
            for (service, required) in &record.manifest.requires {
                if inner.provider_for(service, required).is_none() {
                    return Err(KernelError::UnresolvedDependency {
                        plugin: plugin.to_string(),
                        service: service.clone(),
                        required: required.to_string(),
                    });
                }
            }
        }
        {
            let record = inner.plugin_mut(plugin)?;
            Inner::transition(record, PluginState::Loaded)?;
        }
        inner.events.push(LifecycleEvent::Loaded {
            plugin: plugin.clone(),
        });
        Ok(())
    }

    /// Start a loaded plugin. Every dependency must be started and every
    /// service the manifest promises must already be provided.
    pub fn start(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        inner.ensure_enabled(plugin)?;
        {
            let record = inner.plugin(plugin)?;
            for (service, required) in &record.manifest.requires {
                let Some((provider, _)) = inner.provider_for(service, required) else {
                    return Err(KernelError::UnresolvedDependency {
                        plugin: plugin.to_string(),
                        service: service.clone(),
                        required: required.to_string(),
                    });
                };
                let started = inner
                    .plugins
                    .get(provider)
                    .is_some_and(|record| matches!(record.state, PluginState::Started));
                if !started {
                    return Err(KernelError::DependencyNotStarted {
                        plugin: plugin.to_string(),
                        service: service.clone(),
                    });
                }
            }
            for (service, version) in &record.manifest.provides {
                match inner.services.get(service) {
                    None => {
                        return Err(KernelError::ServiceMissing {
                            name: service.clone(),
                        });
                    }
                    Some(entry) if entry.provider != *plugin => {
                        return Err(KernelError::ServiceAlreadyProvided {
                            name: service.clone(),
                        });
                    }
                    Some(entry) if entry.version != *version => {
                        return Err(KernelError::ServiceVersionMismatch {
                            name: service.clone(),
                            found: entry.version.to_string(),
                            required: version.to_string(),
                        });
                    }
                    Some(_) => {}
                }
            }
        }
        {
            let record = inner.plugin_mut(plugin)?;
            Inner::transition(record, PluginState::Started)?;
        }
        inner.events.push(LifecycleEvent::Started {
            plugin: plugin.clone(),
        });
        Ok(())
    }

    /// Stop a started plugin. No started plugin may depend on it.
    pub fn stop(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        if let Some(by) = inner.dependent_of(plugin, true) {
            return Err(KernelError::PluginInUse {
                plugin: plugin.to_string(),
                by: by.to_string(),
            });
        }
        {
            let record = inner.plugin_mut(plugin)?;
            Inner::transition(record, PluginState::Stopped)?;
        }
        inner.events.push(LifecycleEvent::Stopped {
            plugin: plugin.clone(),
        });
        Ok(())
    }

    /// Record that a plugin failed. The reason is kept for diagnostics.
    pub fn fail(&self, plugin: &PluginId, reason: impl Into<String>) -> Result<(), KernelError> {
        let reason = reason.into();
        let mut inner = self.lock();
        {
            let record = inner.plugin_mut(plugin)?;
            Inner::transition(record, PluginState::Failed(reason.clone()))?;
        }
        inner.events.push(LifecycleEvent::Failed {
            plugin: plugin.clone(),
            reason,
        });
        Ok(())
    }

    /// Disable a plugin without uninstalling it.
    ///
    /// The record, the manifest and any published service entry stay
    /// registered, but from now on the plugin cannot load, start or provide,
    /// its services are withdrawn from `require`/`service` lookups and
    /// dependents can no longer start.
    ///
    /// A started plugin is stopped first. If a *started* dependent would block
    /// that stop, the whole operation is refused with `PluginInUse` and nothing
    /// changes (same rule as [`Registry::stop`]). Disabling an already disabled
    /// plugin is a no-op.
    pub fn disable(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        let record = inner.plugin(plugin)?;
        if !record.enabled {
            return Ok(());
        }
        if let Some(by) = inner.dependent_of(plugin, true) {
            return Err(KernelError::PluginInUse {
                plugin: plugin.to_string(),
                by: by.to_string(),
            });
        }
        if record.state == PluginState::Started {
            let record = inner.plugin_mut(plugin)?;
            Inner::transition(record, PluginState::Stopped)?;
            inner.events.push(LifecycleEvent::Stopped {
                plugin: plugin.clone(),
            });
        }
        inner.plugin_mut(plugin)?.enabled = false;
        Ok(())
    }

    /// Re-enable a plugin disabled with [`Registry::disable`]. This only flips
    /// the switch: the caller still has to `load`/`start` it again, in the usual
    /// dependency order. Enabling an already enabled plugin is a no-op.
    pub fn enable(&self, plugin: &PluginId) -> Result<(), KernelError> {
        let mut inner = self.lock();
        inner.plugin_mut(plugin)?.enabled = true;
        Ok(())
    }

    /// Replace a plugin's manifest in place, for an update that does not need
    /// the host to be rebuilt.
    ///
    /// The exact rules, checked before anything changes:
    /// - the plugin must be registered (the id in `manifest` selects it);
    /// - it must not be running (`Started`); stop it first;
    /// - every service it provided before must still be provided by the new
    ///   manifest, at a version satisfying every registered dependent's
    ///   requirement (a dependent's `requires` range is checked against both
    ///   the old and the new manifest, so an update can never break one);
    /// - a newly provided service name must be free (no service entry and no
    ///   other plugin claiming it).
    ///
    /// On success the plugin's published service entries are withdrawn, since
    /// the values they hold belong to the old manifest, and its lifecycle state
    /// is reset to `Registered`: the caller then runs the normal
    /// `load`/`provide`/`start` sequence with the new manifest, exactly like a
    /// fresh install. (Keeping `Stopped` would dead-end it: `start` needs its
    /// services already provided and `provide` needs `Loaded`/`Started`.) A
    /// non-started plugin has no started dependents, so nobody is using the
    /// withdrawn values.
    ///
    /// The `Failed` state is never left (its reason stays for diagnostics): a
    /// failed plugin must be unregistered and registered again.
    ///
    /// Capabilities: the new manifest may add or remove them. Nothing is
    /// granted automatically - a newly requested capability stays ungranted
    /// until the operator grants it - and grants for capabilities the new
    /// manifest no longer requests are dropped.
    ///
    /// Any violation returns `UpdateRejected { plugin, reason }` and leaves the
    /// registry untouched. The enabled flag is preserved.
    pub fn replace_manifest(&self, manifest: Manifest) -> Result<(), KernelError> {
        let mut inner = self.lock();
        let plugin = manifest.id.clone();
        let old = inner.plugin(&plugin)?.manifest.clone();
        let state = inner.plugin(&plugin)?.state.clone();
        let reject = |reason: String| KernelError::UpdateRejected {
            plugin: plugin.to_string(),
            reason,
        };

        if state == PluginState::Started {
            return Err(reject("plugin is started; stop it first".into()));
        }
        if matches!(state, PluginState::Failed(_)) {
            return Err(reject(
                "plugin is failed; unregister and register it again".into(),
            ));
        }

        for service in old.provides.keys() {
            if !manifest.provides.contains_key(service) {
                return Err(reject(format!(
                    "service `{service}` was provided before and cannot disappear"
                )));
            }
        }

        for other in inner
            .plugins
            .values()
            .filter(|other| other.manifest.id != plugin)
        {
            for (service, required) in &other.manifest.requires {
                let old_ok = old
                    .provides
                    .get(service)
                    .is_some_and(|version| required.matches(version));
                let new_ok = manifest
                    .provides
                    .get(service)
                    .is_some_and(|version| required.matches(version));
                if (old_ok || new_ok) && !new_ok {
                    let offered = manifest
                        .provides
                        .get(service)
                        .map_or("nothing".to_string(), |version| version.to_string());
                    return Err(reject(format!(
                        "dependent `{}` requires `{service}` {required} but the new manifest provides {offered}",
                        other.manifest.id
                    )));
                }
            }
        }

        for service in manifest.provides.keys() {
            if old.provides.contains_key(service) {
                continue;
            }
            if inner.services.contains_key(service) {
                return Err(reject(format!("service `{service}` is already provided")));
            }
            if let Some(other) = inner.plugins.values().find(|other| {
                other.manifest.id != plugin && other.manifest.provides.contains_key(service)
            }) {
                return Err(reject(format!(
                    "service `{service}` is already claimed by `{}`",
                    other.manifest.id
                )));
            }
        }

        inner.services.retain(|_, entry| entry.provider != plugin);
        let record = inner.plugin_mut(&plugin)?;
        record.manifest = manifest;
        record.state = PluginState::Registered;
        let capabilities = record.manifest.capabilities.clone();
        record
            .granted
            .retain(|granted| capabilities.contains(granted));
        Ok(())
    }

    /// Publish a service. `T` must be a concrete `Sized` type shared between
    /// plugins (a trait object cannot be looked up again without `unsafe`).
    /// The plugin must be loaded, and the manifest must declare the service at
    /// exactly this version.
    pub fn provide<T: Service>(
        &self,
        plugin: &PluginId,
        name: &str,
        version: Version,
        service: Arc<T>,
    ) -> Result<(), KernelError> {
        let mut inner = self.lock();
        inner.ensure_enabled(plugin)?;
        {
            let record = inner.plugin(plugin)?;
            if !matches!(record.state, PluginState::Loaded | PluginState::Started) {
                return Err(KernelError::InvalidTransition {
                    plugin: plugin.to_string(),
                    from: record.state.label().to_string(),
                    to: "provides".to_string(),
                });
            }
            match record.manifest.provides.get(name) {
                Some(declared) if *declared == version => {}
                _ => {
                    return Err(KernelError::ServiceNotDeclared {
                        plugin: plugin.to_string(),
                        service: name.to_string(),
                        version: version.to_string(),
                    });
                }
            }
            if inner.services.contains_key(name) {
                return Err(KernelError::ServiceAlreadyProvided {
                    name: name.to_string(),
                });
            }
        }
        inner.services.insert(
            name.to_string(),
            ServiceEntry {
                version: version.clone(),
                provider: plugin.clone(),
                value: service,
            },
        );
        inner.events.push(LifecycleEvent::ServiceProvided {
            plugin: plugin.clone(),
            service: name.to_string(),
            version,
        });
        Ok(())
    }

    /// Look a service up by name and check the version range and the type.
    /// Services published by a disabled plugin are withdrawn: the lookup
    /// treats them as missing until the plugin is enabled again.
    pub fn require<T: Service>(
        &self,
        name: &str,
        required: &VersionReq,
    ) -> Result<Arc<T>, KernelError> {
        let inner = self.lock();
        let entry = inner
            .services
            .get(name)
            .filter(|entry| {
                inner
                    .plugins
                    .get(&entry.provider)
                    .is_some_and(|record| record.enabled)
            })
            .ok_or_else(|| KernelError::ServiceMissing {
                name: name.to_string(),
            })?;
        if !required.matches(&entry.version) {
            return Err(KernelError::ServiceVersionMismatch {
                name: name.to_string(),
                found: entry.version.to_string(),
                required: required.to_string(),
            });
        }
        entry
            .value
            .clone()
            .downcast::<T>()
            .map_err(|_| KernelError::ServiceTypeMismatch {
                name: name.to_string(),
            })
    }

    pub fn service(&self, name: &str) -> Option<ServiceInfo> {
        let inner = self.lock();
        inner
            .services
            .get(name)
            .filter(|entry| {
                inner
                    .plugins
                    .get(&entry.provider)
                    .is_some_and(|record| record.enabled)
            })
            .map(|entry| ServiceInfo {
                name: name.to_string(),
                version: entry.version.clone(),
                provider: entry.provider.clone(),
            })
    }

    pub fn plugin(&self, plugin: &PluginId) -> Option<PluginSummary> {
        let inner = self.lock();
        inner.plugins.get(plugin).map(Inner::summary)
    }

    pub fn plugins(&self) -> Vec<PluginSummary> {
        let inner = self.lock();
        inner.plugins.values().map(Inner::summary).collect()
    }

    /// Dependency order for starting everything that is registered: providers
    /// first, dependents after. Fails on a missing provider or a cycle.
    pub fn startup_order(&self) -> Result<Vec<PluginId>, KernelError> {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }

        let inner = self.lock();
        let mut marks: BTreeMap<PluginId, Mark> = BTreeMap::new();
        let mut order: Vec<PluginId> = Vec::new();

        for root in inner.plugins.keys() {
            if marks.contains_key(root) {
                continue;
            }
            marks.insert(root.clone(), Mark::Visiting);
            let mut stack: Vec<(PluginId, Vec<PluginId>, usize)> =
                vec![(root.clone(), inner.dependencies(root)?, 0)];

            while !stack.is_empty() {
                let top = stack.len() - 1;
                let (id, dependencies, index) = {
                    let entry = &stack[top];
                    (entry.0.clone(), entry.1.clone(), entry.2)
                };
                if index < dependencies.len() {
                    stack[top].2 += 1;
                    let dependency = dependencies[index].clone();
                    match marks.get(&dependency) {
                        Some(Mark::Visiting) => {
                            let mut plugins: Vec<String> =
                                stack.iter().map(|(id, _, _)| id.to_string()).collect();
                            if let Some(position) =
                                plugins.iter().position(|id| *id == dependency.as_str())
                            {
                                plugins.drain(..position);
                            }
                            plugins.push(dependency.to_string());
                            return Err(KernelError::DependencyCycle { plugins });
                        }
                        Some(Mark::Done) => {}
                        None => {
                            marks.insert(dependency.clone(), Mark::Visiting);
                            let dependencies = inner.dependencies(&dependency)?;
                            stack.push((dependency, dependencies, 0));
                        }
                    }
                } else {
                    stack.pop();
                    marks.insert(id.clone(), Mark::Done);
                    order.push(id);
                }
            }
        }
        Ok(order)
    }

    /// Take every lifecycle event recorded so far.
    pub fn drain_events(&self) -> Vec<LifecycleEvent> {
        std::mem::take(&mut self.lock().events)
    }
}
