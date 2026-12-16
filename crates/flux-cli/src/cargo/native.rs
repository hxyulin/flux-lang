//! Read-only, locked planning. Host tools are scheduled, never executed here.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::Options;

pub(crate) mod build;
mod config;
mod execute;
mod fetch;
pub(crate) mod plan_inputs;
mod plan_record;
mod resolve;
mod targets;
pub(crate) use fetch::FetchOptions;
pub(crate) use resolve::ResolveOptions;
use targets::Target;

type Table = toml::Table;
type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize)]
struct Lock {
    version: u32,
    package: Vec<Locked>,
}
#[derive(Deserialize)]
struct Locked {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}
#[derive(Clone)]
struct Dependency {
    alias: String,
    spec: Table,
    build: bool,
    dev: bool,
    condition: Option<String>,
}
struct Package {
    manifest: PathBuf,
    table: Table,
    fields: Table,
    features: BTreeMap<String, Vec<String>>,
    dependencies: Vec<Dependency>,
    library: Option<Target>,
    script: Option<PathBuf>,
}

impl Package {
    fn dev_dependency_aliases(&self) -> impl Iterator<Item = &String> {
        let targets = self
            .table
            .get("target")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|targets| targets.values().filter_map(toml::Value::as_table));
        std::iter::once(&self.table)
            .chain(targets)
            .filter_map(|table| {
                table
                    .get("dev-dependencies")
                    .and_then(toml::Value::as_table)
            })
            .flat_map(Table::keys)
    }
}
// Resolver 2/3 unify normal library and binary features, but not host/target features.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Domain {
    Host,
    Target,
}
#[derive(Default, Clone, PartialEq, Eq)]
struct Features {
    /// Entries from the command line, in the form a feature definition uses.
    requested: BTreeSet<String>,
    names: BTreeSet<String>,
    optional: BTreeSet<String>,
    forwarded: BTreeMap<String, BTreeSet<String>>,
}
const PLAN_KIND: &str = "flux-native-offline";

#[derive(Clone, Serialize)]
struct Plan {
    version: u32,
    kind: &'static str,
    host: String,
    target: String,
    workspace_root: PathBuf,
    lockfile: PathBuf,
    packages: Vec<PlannedPackage>,
    units: Vec<Unit>,
    root_unit: Option<usize>,
    root_units: Vec<usize>,
    #[serde(skip)]
    configuration: config::Configuration,
    #[serde(skip)]
    profiles: Option<toml::Value>,
}
#[derive(Clone, Serialize)]
struct PlannedPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    manifest: PathBuf,
    links: Option<String>,
    #[serde(skip)]
    fields: toml::Table,
}
#[derive(Clone, Serialize)]
struct Unit {
    package: usize,
    domain: Domain,
    feature_domain: Domain,
    target: Target,
    features: Vec<String>,
    dependencies: Vec<(String, usize)>,
    build_script: Option<usize>,
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    package: usize,
    domain: Domain,
    kind: String,
}
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ResolvedDependency {
    alias: String,
    /// The key that declares the dependency in the manifest.
    key: String,
    package: usize,
    domain: Domain,
    build: bool,
    dev: bool,
}

struct Planner {
    lock: Lock,
    packages: BTreeMap<usize, Package>,
    states: BTreeMap<(usize, Domain), Features>,
    edges: BTreeMap<(usize, Domain), Vec<ResolvedDependency>>,
    home: PathBuf,
    source_caches: SourceCaches,
    cfg: BTreeSet<String>,
    host: String,
}

fn make_plan(options: &Options) -> Result<Plan> {
    let manifest = canonical(&options.manifest_path)?;
    let (workspace, mut workspace_table) = workspace(&manifest)?;
    validate_overrides(&workspace, &workspace_table)?;
    let lockfile = workspace.join("Cargo.lock");
    let lock: Lock = toml::from_str(&read(&lockfile)?)
        .map_err(|e| format!("invalid {}: {e}", lockfile.display()))?;
    if !matches!(lock.version, 3 | 4) {
        return Err("native planning requires Cargo.lock version 3 or 4".into());
    }
    let host = crate::target::host()?.to_owned();
    let mut cfg: BTreeSet<_> = crate::target::cfg(true)?
        .iter()
        .map(|s| compact(s))
        .collect();
    let configuration = config::Configuration::load(&workspace, &host, &cfg)?;
    cfg.extend(configuration.cfgs.iter().map(|s| compact(s)));
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")))
        .ok_or("set CARGO_HOME to locate offline sources")?;
    let mut planner = Planner {
        lock,
        packages: BTreeMap::new(),
        states: BTreeMap::new(),
        edges: BTreeMap::new(),
        home,
        source_caches: SourceCaches::default(),
        cfg,
        host: host.clone(),
    };
    let members = members(&workspace, &workspace_table, &manifest)?;
    let defaults = if !options.workspace
        && options.package.is_none()
        && manifest == workspace.join("Cargo.toml")
    {
        match workspace_table
            .get("workspace")
            .and_then(|w| w.get("default-members"))
        {
            Some(value) => Some(
                strings(Some(value))?
                    .into_iter()
                    .map(|path| canonical(&workspace.join(path).join("Cargo.toml")))
                    .collect::<Result<BTreeSet<_>>>()?,
            ),
            None if workspace_table.contains_key("package") => {
                Some(BTreeSet::from([manifest.clone()]))
            }
            None => None,
        }
    } else if !options.workspace && options.package.is_none() {
        Some(BTreeSet::from([manifest.clone()]))
    } else {
        None
    };
    if let Some(defaults) = &defaults {
        for path in defaults {
            if !members.contains(path) {
                return Err(format!(
                    "default member {} is not a workspace member",
                    path.display()
                ));
            }
        }
    }
    let mut roots = Vec::new();
    let mut unknown: BTreeSet<_> = options
        .features
        .iter()
        .flat_map(|features| features.split_whitespace())
        .collect();
    let requested = unknown.clone();
    for path in members {
        if defaults
            .as_ref()
            .is_some_and(|paths| !paths.contains(&path))
        {
            continue;
        }
        let mut package = load(&path)?;
        let name = string(&package.fields, "name")?;
        if options.package.as_deref().is_some_and(|n| n != name) {
            continue;
        }
        if options.test_mode {
            let mut tables = vec![(None, package.table.clone())];
            if let Some(targets) = package.table.get("target").and_then(toml::Value::as_table) {
                for (condition, table) in targets {
                    tables.push((
                        Some(condition.clone()),
                        table
                            .as_table()
                            .ok_or("expected target dependency table")?
                            .clone(),
                    ));
                }
            }
            for (condition, mut table) in tables {
                table.remove("dependencies");
                table.remove("build-dependencies");
                if let Some(deps) = table.remove("dev-dependencies") {
                    table.insert("dependencies".into(), deps);
                }
                let mut dev = Vec::new();
                dependency_tables(
                    &table,
                    &workspace,
                    workspace_table.get("workspace"),
                    condition.as_deref(),
                    &mut dev,
                    string(&package.fields, "edition")? == "2024",
                )?;
                for dependency in &mut dev {
                    dependency.dev = true;
                }
                package.dependencies.extend(dev);
            }
        }
        let root = planner.identify(&package, None)?;
        roots.push(root);
        planner.packages.insert(root, package);
        let package = &planner.packages[&root];
        let features = planner.states.entry((root, Domain::Target)).or_default();
        // Each package takes the requested features that it defines.
        for &feature in &requested {
            let entry = match feature.split_once('/') {
                Some((dep, _))
                    if package.dependencies.iter().any(|d| d.alias == dep)
                        || package.dev_dependency_aliases().any(|alias| alias == dep) =>
                {
                    feature
                }
                Some((name, own)) if string(&package.fields, "name")? == name => own,
                Some(_) => continue,
                None => feature,
            };
            if entry.contains('/') || package.features.contains_key(entry) {
                features.requested.insert(entry.into());
                unknown.remove(feature);
            }
        }
        if !options.no_default_features && planner.packages[&root].features.contains_key("default")
        {
            features.names.insert("default".into());
        }
    }
    if roots.is_empty() {
        return Err("no workspace packages selected".into());
    }
    if let Some(feature) = unknown.first() {
        return Err(format!(
            "unknown feature `{feature}` in the selected packages"
        ));
    }
    for &root in &roots {
        if planner.packages[&root]
            .library
            .as_ref()
            .is_some_and(|lib| lib.kind == "proc-macro")
        {
            let state = planner.states[&(root, Domain::Target)].clone();
            planner.states.insert((root, Domain::Host), state);
        }
    }
    planner.resolve()?;
    let mut units = Vec::new();
    let mut indices = BTreeMap::new();
    let mut active = BTreeSet::new();
    let mut root_units = Vec::new();
    for root in roots {
        for target in targets::select(&planner.packages[&root], options)? {
            if !target
                .required_features
                .iter()
                .all(|feature| planner.enabled(root, feature))
            {
                if options.bin.is_some() {
                    return Err("selected binary requires disabled features".into());
                }
                continue;
            }
            let kind = if matches!(
                target.kind.as_str(),
                "bin" | "test" | "test-lib" | "test-bin"
            ) {
                format!("{}:{}", target.kind, target.name)
            } else {
                target.kind.clone()
            };
            root_units.push(planner.unit(
                Key {
                    package: root,
                    domain: if target.kind == "proc-macro" {
                        Domain::Host
                    } else {
                        Domain::Target
                    },
                    kind,
                },
                Some(&target),
                &mut units,
                &mut indices,
                &mut active,
            )?);
        }
    }
    let named = options.bin.is_some() || options.lib || options.test_target.is_some();
    if root_units.is_empty() && named && !options.doc_mode {
        return Err("no matching build targets selected".into());
    }
    let root_unit = root_units.first().copied();
    let used: BTreeSet<_> = units.iter().map(|u| u.package).collect();
    let package_indices: BTreeMap<_, _> = used.iter().enumerate().map(|(i, &p)| (p, i)).collect();
    let packages = used
        .into_iter()
        .map(|id| {
            let locked = &planner.lock.package[id];
            PlannedPackage {
                name: locked.name.clone(),
                version: locked.version.clone(),
                source: locked.source.clone(),
                checksum: locked.checksum.clone(),
                manifest: planner.packages[&id].manifest.clone(),
                fields: planner.packages[&id].fields.clone(),
                links: planner.packages[&id]
                    .fields
                    .get("links")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned),
            }
        })
        .collect();
    for unit in &mut units {
        unit.package = package_indices[&unit.package];
    }
    let plan = Plan {
        version: 1,
        kind: PLAN_KIND,
        host: host.clone(),
        target: host,
        workspace_root: workspace.clone(),
        lockfile,
        packages,
        units,
        root_unit,
        root_units,
        configuration,
        profiles: workspace_table.remove("profile"),
    };
    Ok(plan)
}

pub(super) fn execute(options: &Options) -> Result<ExitCode> {
    let plan = make_plan(options)?;
    let output = options
        .plan
        .clone()
        .unwrap_or_else(|| plan.workspace_root.join("target/flux/native-plan.json"));
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        &output,
        serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("cannot write {}: {e}", output.display()))?;
    eprintln!(
        "planned {} packages and {} build units without Cargo: {}",
        plan.packages.len(),
        plan.units.len(),
        output.display()
    );
    Ok(ExitCode::SUCCESS)
}

impl Planner {
    fn identify(&self, package: &Package, source: Option<&str>) -> Result<usize> {
        let name = string(&package.fields, "name")?;
        let version = string(&package.fields, "version")?;
        let candidates: Vec<_> = self
            .lock
            .package
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.name == name && p.version == version && p.source.as_deref() == source
            })
            .collect();
        match candidates.as_slice() {
            [(id, _)] => Ok(*id),
            _ => Err(format!(
                "manifest {name} {version} is missing or ambiguous in Cargo.lock; refresh it with Cargo"
            )),
        }
    }

    fn dependency(&mut self, parent: usize, dep: &Dependency) -> Result<usize> {
        let name = dep
            .spec
            .get("package")
            .and_then(toml::Value::as_str)
            .unwrap_or(&dep.alias);
        let req = dep
            .spec
            .get("version")
            .and_then(toml::Value::as_str)
            .map(semver::VersionReq::parse)
            .transpose()
            .map_err(|e| format!("invalid dependency version: {e}"))?;
        if let Some(path) = dep.spec.get("path").and_then(toml::Value::as_str) {
            let manifest = canonical(
                &self.packages[&parent]
                    .manifest
                    .parent()
                    .ok_or("manifest has no parent")?
                    .join(path)
                    .join("Cargo.toml"),
            )?;
            let source = self.lock.package[parent]
                .source
                .as_deref()
                .filter(|s| s.starts_with("git+"));
            // Subsequent feature-resolution passes use the manifest already
            // admitted under this exact path and locked source.
            if let Some((&id, package)) = self.packages.iter().find(|(id, package)| {
                package.manifest == manifest && self.lock.package[**id].source.as_deref() == source
            }) {
                check_path_name(package, name)?;
                self.check_locked_edge(parent, id)?;
                check_version(&self.lock.package[id], req.as_ref())?;
                return Ok(id);
            }
            let package = load(&manifest)?;
            check_path_name(&package, name)?;
            let id = self.identify(&package, source)?;
            self.check_locked_edge(parent, id)?;
            check_version(&self.lock.package[id], req.as_ref())?;
            if let Some(old) = self.packages.get(&id) {
                if old.manifest != manifest {
                    return Err(format!("conflicting paths for {name}"));
                }
            } else {
                self.packages.insert(id, package);
            }
            return Ok(id);
        }
        if dep.spec.contains_key("registry") || dep.spec.contains_key("registry-index") {
            return Err("alternate registries are not supported by native planning yet".into());
        }
        let git = dep.spec.get("git").and_then(toml::Value::as_str);
        let candidates: Vec<_> = self
            .lock
            .package
            .iter()
            .enumerate()
            .filter(|(id, p)| {
                p.name == name
                    && check_version(p, req.as_ref()).is_ok()
                    && p.source.as_ref().is_some_and(|s| match git {
                        Some(url) => git_source_matches(s, url, &dep.spec),
                        None => s == "registry+https://github.com/rust-lang/crates.io-index",
                    })
                    && self.check_locked_edge(parent, *id).is_ok()
            })
            .map(|(i, _)| i)
            .collect();
        let id = match candidates.as_slice() {
            [id] => *id,
            _ => {
                return Err(format!(
                    "locked dependency {name} is missing or ambiguous; refresh Cargo.lock with Cargo"
                ));
            }
        };
        if !self.packages.contains_key(&id) {
            let manifest = self.cached(id)?;
            let package = load(&manifest)?;
            if self.identify(&package, self.lock.package[id].source.as_deref())? != id {
                return Err(format!("cached manifest does not match locked {name}"));
            }
            self.packages.insert(id, package);
        }
        Ok(id)
    }

    fn check_locked_edge(&self, parent: usize, child: usize) -> Result<()> {
        let package = &self.lock.package[child];
        let valid = self.lock.package[parent].dependencies.iter().any(|entry| {
            let mut parts = entry.splitn(3, ' ');
            parts.next() == Some(&package.name)
                && parts.next().is_none_or(|v| v == package.version)
                && parts.next().is_none_or(|s| {
                    package.source.as_deref().is_some_and(|source| {
                        lock_source_matches(s.trim_matches(['(', ')']), source)
                    })
                })
        });
        if valid {
            Ok(())
        } else {
            Err(format!(
                "dependency {} is absent from the parent's locked edges",
                package.name
            ))
        }
    }

    fn cached(&mut self, id: usize) -> Result<PathBuf> {
        let package = &self.lock.package[id];
        find_cached_source(&self.home, package, &mut self.source_caches)?.ok_or_else(|| {
            format!(
                "offline source missing for {} {}; run `flux fetch --locked` first",
                package.name, package.version
            )
        })
    }

    /// Whether a target's required feature is enabled, including `dependency/feature`.
    fn enabled(&self, package: usize, feature: &str) -> bool {
        let Some((dependency, feature)) = feature.split_once('/') else {
            return self.states[&(package, Domain::Target)]
                .names
                .contains(feature);
        };
        self.edges[&(package, Domain::Target)].iter().any(|edge| {
            edge.key == dependency
                && self.states[&(edge.package, edge.domain)]
                    .names
                    .contains(feature)
        })
    }

    fn resolve(&mut self) -> Result<()> {
        loop {
            let previous = self.states.clone();
            for (id, domain) in previous.keys().copied() {
                let mut state = self.states[&(id, domain)].clone();
                let package = &self.packages[&id];
                expand(package, &mut state, &self.host, &self.cfg)?;
                let dependencies = package.dependencies.clone();
                let has_script = package.script.is_some();
                self.states.insert((id, domain), state.clone());
                let mut edges = Vec::new();
                for dep in dependencies {
                    if dep.build && !has_script {
                        continue;
                    }
                    if let Some(condition) = &dep.condition
                        && !condition_matches(condition, &self.host, &self.cfg)?
                    {
                        continue;
                    }
                    if boolean(&dep.spec, "optional", false)?
                        && !state.optional.contains(&dep.alias)
                    {
                        continue;
                    }
                    let child = self.dependency(id, &dep)?;
                    let library = self.packages[&child]
                        .library
                        .as_ref()
                        .ok_or_else(|| format!("dependency {} has no library", dep.alias))?;
                    let child_domain =
                        if dep.build || domain == Domain::Host || library.kind == "proc-macro" {
                            Domain::Host
                        } else {
                            Domain::Target
                        };
                    let mut requested = strings(dep.spec.get("features"))?
                        .into_iter()
                        .collect::<BTreeSet<_>>();
                    requested.extend(
                        state
                            .forwarded
                            .get(&dep.alias)
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                    if boolean(&dep.spec, "default-features", true)?
                        && self.packages[&child].features.contains_key("default")
                    {
                        requested.insert("default".into());
                    }
                    self.states
                        .entry((child, child_domain))
                        .or_default()
                        .names
                        .extend(requested);
                    edges.push(ResolvedDependency {
                        key: dep.alias.clone(),
                        alias: if dep.spec.contains_key("package") {
                            dep.alias.replace('-', "_")
                        } else {
                            library.name.clone()
                        },
                        package: child,
                        domain: child_domain,
                        build: dep.build,
                        dev: dep.dev,
                    });
                }
                edges.sort();
                edges.dedup_by(|later, earlier| {
                    if later.alias == earlier.alias
                        && later.package == earlier.package
                        && later.domain == earlier.domain
                        && later.build == earlier.build
                    {
                        earlier.dev &= later.dev;
                        true
                    } else {
                        false
                    }
                });
                for (i, edge) in edges.iter().enumerate() {
                    if edges[..i]
                        .iter()
                        .any(|other| other.alias == edge.alias && other.build == edge.build)
                    {
                        return Err(format!(
                            "conflicting active dependency alias {}",
                            edge.alias
                        ));
                    }
                }
                self.edges.insert((id, domain), edges);
            }
            if self.states == previous {
                break;
            }
        }
        Ok(())
    }

    fn unit(
        &self,
        key: Key,
        binary: Option<&Target>,
        units: &mut Vec<Unit>,
        indices: &mut BTreeMap<Key, usize>,
        active: &mut BTreeSet<Key>,
    ) -> Result<usize> {
        if let Some(&index) = indices.get(&key) {
            return Ok(index);
        }
        if !active.insert(key.clone()) {
            return Err("cyclic build units".into());
        }
        let package = &self.packages[&key.package];
        let state = &self.states[&(key.package, key.domain)];
        let script = key.kind == "build-script";
        let target = if script {
            Target::build_script(
                package.script.clone().ok_or("missing build script")?,
                string(&package.fields, "edition")?,
            )
        } else if let Some(binary) = binary {
            binary.clone()
        } else {
            package.library.clone().ok_or("missing library")?
        };
        let mut dependencies = Vec::new();
        for edge in &self.edges[&(key.package, key.domain)] {
            if edge.build != script
                || (edge.dev && !key.kind.starts_with("test") && key.kind != "doctest")
            {
                continue;
            }
            let index = self.unit(
                Key {
                    package: edge.package,
                    domain: edge.domain,
                    kind: self.packages[&edge.package]
                        .library
                        .as_ref()
                        .ok_or("missing library")?
                        .kind
                        .clone(),
                },
                None,
                units,
                indices,
                active,
            )?;
            dependencies.push((edge.alias.clone(), index));
        }
        if (key.kind.starts_with("bin:")
            || key.kind.starts_with("test:")
            || key.kind.starts_with("test-lib:")
            || key.kind.starts_with("test-bin:")
            || key.kind == "doctest")
            && let Some(library) = &package.library
            && (target.root != library.root || key.kind == "doctest")
        {
            let index = self.unit(
                Key {
                    package: key.package,
                    domain: if library.kind == "proc-macro" {
                        Domain::Host
                    } else {
                        key.domain
                    },
                    kind: library.kind.clone(),
                },
                None,
                units,
                indices,
                active,
            )?;
            dependencies.push((library.name.clone(), index));
        }
        let build_script = if !script && package.script.is_some() {
            Some(self.unit(
                Key {
                    kind: "build-script".into(),
                    ..key.clone()
                },
                None,
                units,
                indices,
                active,
            )?)
        } else {
            None
        };
        let index = units.len();
        units.push(Unit {
            package: key.package,
            domain: if script { Domain::Host } else { key.domain },
            feature_domain: key.domain,
            target,
            features: state.names.iter().cloned().collect(),
            dependencies,
            build_script,
        });
        indices.insert(key.clone(), index);
        active.remove(&key);
        Ok(index)
    }
}

fn check_path_name(package: &Package, name: &str) -> Result<()> {
    if string(&package.fields, "name")? != name {
        return Err(format!(
            "path dependency {name} has a different package name"
        ));
    }
    Ok(())
}

fn expand(
    package: &Package,
    state: &mut Features,
    host: &str,
    cfg: &BTreeSet<String>,
) -> Result<()> {
    let mut optional = BTreeSet::new();
    let mut active = BTreeSet::new();
    // Forwarding can name a dev dependency even in plans without dev units.
    let mut required: BTreeSet<_> = package.dev_dependency_aliases().cloned().collect();
    for dependency in &package.dependencies {
        if boolean(&dependency.spec, "optional", false)? {
            optional.insert(dependency.alias.clone());
            if match &dependency.condition {
                Some(condition) => condition_matches(condition, host, cfg)?,
                None => true,
            } {
                active.insert(dependency.alias.clone());
            }
        } else {
            required.insert(dependency.alias.clone());
        }
    }
    expand_features(&package.features, &optional, &active, &required, state)
        .map_err(|e| format!("{e} in {}", package.manifest.display()))
}

/// Adds everything the enabled features turn on. `active` names the optional
/// dependencies that apply to the selected platform.
fn expand_features(
    definitions: &BTreeMap<String, Vec<String>>,
    optional: &BTreeSet<String>,
    active: &BTreeSet<String>,
    required: &BTreeSet<String>,
    state: &mut Features,
) -> Result<()> {
    loop {
        let before = state.clone();
        for feature in std::iter::once(None).chain(before.names.iter().map(Some)) {
            let entries: Vec<_> = match feature {
                None => before.requested.iter().collect(),
                Some(feature) => definitions
                    .get(feature)
                    .ok_or_else(|| format!("unknown feature `{feature}`"))?
                    .iter()
                    .collect(),
            };
            for entry in entries {
                if let Some(dep) = entry.strip_prefix("dep:") {
                    if !optional.contains(dep) {
                        return Err(format!(
                            "feature references unknown optional dependency `{dep}`"
                        ));
                    }
                    state.optional.insert(dep.into());
                } else if let Some((dep, feature)) = entry.split_once('/') {
                    let weak = dep.ends_with('?');
                    let dep = dep.trim_end_matches('?');
                    if !optional.contains(dep) && !required.contains(dep) {
                        return Err(format!("feature references unknown dependency `{dep}`"));
                    }
                    if !weak {
                        state.optional.insert(dep.into());
                        // An optional dependency also enables the feature
                        // that shares its name.
                        if active.contains(dep) && definitions.contains_key(dep) {
                            state.names.insert(dep.into());
                        }
                    }
                    if !weak || state.optional.contains(dep) || required.contains(dep) {
                        state
                            .forwarded
                            .entry(dep.into())
                            .or_default()
                            .insert(feature.into());
                    }
                } else {
                    state.names.insert(entry.clone());
                }
            }
        }
        if *state == before {
            return Ok(());
        }
    }
}

/// Accepts Cargo's underscore spelling of `key`, which edition 2024 removed.
fn hyphenate(table: &mut Table, key: &str, edition_2024: bool) -> Result<()> {
    let old = key.replace('-', "_");
    if let Some(value) = table.remove(&old) {
        if edition_2024 {
            return Err(format!("edition 2024 requires `{key}` instead of `{old}`"));
        }
        table.entry(key).or_insert(value);
    }
    Ok(())
}

fn load(path: &Path) -> Result<Package> {
    let manifest = canonical(path)?;
    let mut table = read_table(&manifest)?;
    if table.contains_key("patch") || table.contains_key("replace") {
        return Err("native planning does not support patch or replace tables yet".into());
    }
    let (root, outer) = workspace_from_table(&manifest, &table)?;
    let ws = outer.as_ref().unwrap_or(&table).get("workspace").cloned();
    let fields = table
        .get_mut("package")
        .and_then(toml::Value::as_table_mut)
        .ok_or("expected [package]")?;
    for (key, value) in fields.iter_mut() {
        if value.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
            *value = ws
                .as_ref()
                .and_then(|w| w.get("package"))
                .and_then(|p| p.get(key))
                .ok_or_else(|| format!("missing workspace package field {key}"))?
                .clone();
        }
    }
    fields
        .entry("edition".to_owned())
        .or_insert(toml::Value::String("2015".into()));
    super::edition(string(fields, "edition")?)?;
    let fields = fields.clone();
    let edition_2024 = string(&fields, "edition")? == "2024";
    let targets = table.get_mut("target").and_then(toml::Value::as_table_mut);
    for table in targets
        .into_iter()
        .flat_map(|targets| targets.iter_mut())
        .filter_map(|(_, target)| target.as_table_mut())
    {
        hyphenate(table, "dev-dependencies", edition_2024)?;
        hyphenate(table, "build-dependencies", edition_2024)?;
    }
    hyphenate(&mut table, "dev-dependencies", edition_2024)?;
    hyphenate(&mut table, "build-dependencies", edition_2024)?;
    if let Some(library) = table.get_mut("lib").and_then(toml::Value::as_table_mut) {
        hyphenate(library, "proc-macro", edition_2024)?;
    }
    let mut dependencies = Vec::new();
    dependency_tables(
        &table,
        &root,
        ws.as_ref(),
        None,
        &mut dependencies,
        edition_2024,
    )?;
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for (condition, target) in targets {
            dependency_tables(
                target
                    .as_table()
                    .ok_or("expected target dependency table")?,
                &root,
                ws.as_ref(),
                Some(condition),
                &mut dependencies,
                edition_2024,
            )?;
        }
    }
    let mut features = BTreeMap::new();
    if let Some(values) = table.get("features").and_then(toml::Value::as_table) {
        for (name, entries) in values {
            features.insert(name.clone(), strings(Some(entries))?);
        }
    }
    let explicit: BTreeSet<_> = features
        .values()
        .flatten()
        .filter_map(|s| s.strip_prefix("dep:").map(str::to_owned))
        .collect();
    for dep in &dependencies {
        if boolean(&dep.spec, "optional", false)? && !explicit.contains(&dep.alias) {
            features
                .entry(dep.alias.clone())
                .or_insert_with(|| vec![format!("dep:{}", dep.alias)]);
        }
    }
    let dir = manifest.parent().ok_or("manifest has no parent")?;
    let library = if table.contains_key("lib")
        || (boolean(&fields, "autolib", true)? && plan_inputs::is_file(&dir.join("src/lib.rs")))
    {
        let lib = table
            .get("lib")
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default();
        let kind = if boolean(&lib, "proc-macro", false)? {
            "proc-macro"
        } else {
            "lib"
        };
        Some(targets::target(dir, &fields, &lib, kind)?)
    } else {
        None
    };
    let script = match fields.get("build") {
        Some(toml::Value::Boolean(false)) => None,
        Some(toml::Value::String(path)) => Some(canonical(&dir.join(path))?),
        None | Some(toml::Value::Boolean(true)) => {
            plan_inputs::is_file(&dir.join("build.rs")).then(|| dir.join("build.rs"))
        }
        _ => return Err("expected a build script path or boolean".into()),
    };
    Ok(Package {
        manifest,
        table,
        fields,
        features,
        dependencies,
        library,
        script,
    })
}

fn dependency_tables(
    table: &Table,
    root: &Path,
    ws: Option<&toml::Value>,
    condition: Option<&str>,
    output: &mut Vec<Dependency>,
    edition_2024: bool,
) -> Result<()> {
    for (key, build) in [("dependencies", false), ("build-dependencies", true)] {
        if let Some(deps) = table.get(key) {
            for (alias, value) in deps.as_table().ok_or("expected dependencies table")? {
                let mut spec = dependency_spec(value)?;
                hyphenate(&mut spec, "default-features", edition_2024)?;
                for key in ["artifact", "lib", "target"] {
                    if spec.contains_key(key) {
                        return Err(format!(
                            "dependency `{alias}` uses unsupported artifact field `{key}`"
                        ));
                    }
                }
                if boolean(&spec, "workspace", false)? {
                    let inherited = ws
                        .and_then(|w| w.get("dependencies"))
                        .and_then(|d| d.get(alias))
                        .ok_or_else(|| format!("missing workspace dependency {alias}"))?;
                    let mut inherited = dependency_spec(inherited)?;
                    hyphenate(&mut inherited, "default-features", edition_2024)?;
                    if let Some(path) = inherited.get("path").and_then(toml::Value::as_str) {
                        inherited.insert(
                            "path".into(),
                            toml::Value::String(root.join(path).to_string_lossy().into_owned()),
                        );
                    }
                    if !edition_2024
                        && spec.get("default-features").and_then(toml::Value::as_bool)
                            == Some(false)
                        && boolean(&inherited, "default-features", true)?
                    {
                        eprintln!(
                            "warning: `default-features = false` is ignored for {alias}, \
                             which inherits its default features from the workspace"
                        );
                        spec.remove("default-features");
                    }
                    let mut features = strings(inherited.get("features"))?;
                    features.extend(strings(spec.get("features"))?);
                    spec.remove("workspace");
                    inherited.extend(spec);
                    inherited.insert(
                        "features".into(),
                        toml::Value::Array(features.into_iter().map(toml::Value::String).collect()),
                    );
                    spec = inherited;
                }
                output.push(Dependency {
                    alias: alias.clone(),
                    spec,
                    build,
                    dev: false,
                    condition: condition.map(str::to_owned),
                });
            }
        }
    }
    Ok(())
}
fn dependency_spec(value: &toml::Value) -> Result<Table> {
    match value {
        toml::Value::String(v) => Ok(Table::from_iter([(
            "version".into(),
            toml::Value::String(v.clone()),
        )])),
        toml::Value::Table(t) => Ok(t.clone()),
        _ => Err("expected a dependency version or table".into()),
    }
}
fn workspace(manifest: &Path) -> Result<(PathBuf, Table)> {
    let table = read_table(manifest)?;
    let (root, outer) = workspace_from_table(manifest, &table)?;
    Ok((root, outer.unwrap_or(table)))
}

/// A missing outer table means the caller already loaded the workspace table.
fn workspace_from_table(manifest: &Path, table: &Table) -> Result<(PathBuf, Option<Table>)> {
    let dir = manifest.parent().ok_or("manifest has no parent")?;
    if let Some(path) = table
        .get("package")
        .and_then(|p| p.get("workspace"))
        .and_then(toml::Value::as_str)
    {
        let root = canonical(&dir.join(path))?;
        let path = root.join("Cargo.toml");
        let outer = (path != manifest).then(|| read_table(&path)).transpose()?;
        return Ok((root, outer));
    }
    for ancestor in dir.ancestors() {
        let path = ancestor.join("Cargo.toml");
        if path == manifest {
            if table.contains_key("workspace") {
                return Ok((ancestor.into(), None));
            }
        } else if plan_inputs::is_file(&path) {
            let table = read_table(&path)?;
            if table.contains_key("workspace") && !excluded(ancestor, &table, manifest)? {
                return Ok((ancestor.into(), Some(table)));
            }
        }
    }
    Ok((dir.into(), None))
}

/// Whether `workspace.exclude` covers a manifest that no member entry names.
fn excluded(root: &Path, table: &Table, manifest: &Path) -> Result<bool> {
    let listed = |key| -> Result<bool> {
        let paths = strings(table.get("workspace").and_then(|w| w.get(key)))?;
        Ok(paths
            .iter()
            .any(|path| manifest.starts_with(root.join(path))))
    };
    Ok(listed("exclude")? && !listed("members")?)
}

/// The manifests of a workspace: the listed members, and the packages inside
/// it that members reach through path dependencies.
fn members(root: &Path, table: &Table, manifest: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if table.contains_key("package") {
        paths.push(root.join("Cargo.toml"));
    }
    for member in strings(table.get("workspace").and_then(|w| w.get("members")))? {
        if member.contains(['*', '?', '[']) {
            return Err("workspace member globs are not supported by native planning yet".into());
        }
        paths.push(canonical(&root.join(member).join("Cargo.toml"))?);
    }
    if !paths.iter().any(|p| p == manifest) && manifest != root.join("Cargo.toml") {
        paths.push(manifest.into());
    }
    let mut index = 0;
    while index < paths.len() {
        let member = paths[index].clone();
        index += 1;
        for path in path_dependencies(root, table, &member)? {
            // A platform-specific dependency can be absent here.
            let Ok(path) = canonical(&path) else {
                continue;
            };
            if path.starts_with(root)
                && !paths.contains(&path)
                && !excluded(root, table, &path)?
                && workspace(&path)?.0 == root
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn path_dependencies(root: &Path, workspace: &Table, manifest: &Path) -> Result<Vec<PathBuf>> {
    let table = read_table(manifest)?;
    let directory = manifest.parent().ok_or("manifest has no parent")?;
    let targets = table.get("target").and_then(toml::Value::as_table);
    let tables = targets
        .into_iter()
        .flat_map(Table::values)
        .filter_map(toml::Value::as_table)
        .chain([&table]);
    let mut paths = Vec::new();
    for (key, dependencies) in tables.flatten() {
        if !matches!(
            key.replace('_', "-").as_str(),
            "dependencies" | "dev-dependencies" | "build-dependencies"
        ) {
            continue;
        }
        for (alias, spec) in dependencies.as_table().into_iter().flatten() {
            let inherits = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            let (directory, spec) = if inherits {
                let inherited = workspace
                    .get("workspace")
                    .and_then(|w| w.get("dependencies"))
                    .and_then(|dependencies| dependencies.get(alias));
                (root, inherited)
            } else {
                (directory, Some(spec))
            };
            if let Some(path) = spec
                .and_then(|spec| spec.get("path"))
                .and_then(toml::Value::as_str)
            {
                paths.push(directory.join(path).join("Cargo.toml"));
            }
        }
    }
    Ok(paths)
}

fn validate_overrides(root: &Path, table: &Table) -> Result<()> {
    let resolver = table
        .get("workspace")
        .and_then(|w| w.get("resolver"))
        .or_else(|| table.get("package").and_then(|p| p.get("resolver")))
        .and_then(toml::Value::as_str);
    if resolver.is_some_and(|r| r != "2" && r != "3")
        || (resolver.is_none()
            && table
                .get("package")
                .and_then(|p| p.get("edition"))
                .and_then(toml::Value::as_str)
                .is_none_or(|e| e == "2015" || e == "2018"))
    {
        return Err("native planning requires feature resolver 2 or 3".into());
    }
    validate_configuration(root, table, true)
}

fn validate_configuration(root: &Path, table: &Table, reject_target: bool) -> Result<()> {
    if table.contains_key("patch") || table.contains_key("replace") {
        return Err("native source operations do not support patch or replace tables yet".into());
    }
    for config in configuration_paths(root) {
        if !plan_inputs::is_file(&config) {
            continue;
        }
        let table = read_table(&config)?;
        if ["source", "patch", "registries", "paths"]
            .iter()
            .any(|k| table.contains_key(*k))
            || (reject_target && table.get("build").and_then(|v| v.get("target")).is_some())
        {
            return Err(format!(
                "native planning cannot apply source or target overrides in {}",
                config.display()
            ));
        }
    }
    Ok(())
}
fn configuration_paths(root: &Path) -> Vec<PathBuf> {
    let mut configs = root
        .ancestors()
        .flat_map(|p| [p.join(".cargo/config"), p.join(".cargo/config.toml")])
        .collect::<Vec<_>>();
    if let Some(home) = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")))
    {
        for path in [home.join("config"), home.join("config.toml")] {
            if !configs.contains(&path) {
                configs.push(path);
            }
        }
    }
    configs
}

fn condition_matches(condition: &str, host: &str, cfg: &BTreeSet<String>) -> Result<bool> {
    if let Some(inner) = condition
        .strip_prefix("cfg(")
        .and_then(|s| s.strip_suffix(')'))
    {
        predicate(inner, cfg)
    } else {
        Ok(condition == host)
    }
}
fn predicate(input: &str, cfg: &BTreeSet<String>) -> Result<bool> {
    let input = input.trim();
    for op in ["all", "any", "not"] {
        if let Some(inner) = input
            .strip_prefix(op)
            .map(str::trim_start)
            .and_then(|s| s.strip_prefix('('))
            .and_then(|s| s.strip_suffix(')'))
        {
            let mut depth = 0;
            let mut quoted = false;
            let mut start = 0;
            let mut args = Vec::new();
            for (i, c) in inner.char_indices() {
                match c {
                    '"' => quoted = !quoted,
                    '(' if !quoted => depth += 1,
                    ')' if !quoted => depth -= 1,
                    ',' if !quoted && depth == 0 => {
                        args.push(&inner[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            if !inner[start..].trim().is_empty() {
                args.push(&inner[start..]);
            }
            let values: Vec<_> = args
                .into_iter()
                .map(|s| predicate(s, cfg))
                .collect::<Result<_>>()?;
            return match op {
                "all" => Ok(values.iter().all(|v| *v)),
                "any" => Ok(values.iter().any(|v| *v)),
                "not" if values.len() == 1 => Ok(!values[0]),
                _ => Err("expected one not() argument".into()),
            };
        }
    }
    let atom = compact(input);
    // `target_feature` atoms are decided by the same list the compiled
    // code sees (`crate::target::cfg`), so a dependency is planned exactly
    // when its users' `cfg(target_feature = ..)` is true.
    // Cargo evaluates target predicates without the package's own features.
    if let Some(value) = atom.strip_prefix("feature=") {
        if value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .is_some()
        {
            return Ok(false);
        }
        return Err(format!("invalid target dependency predicate {input}"));
    }
    if atom == "test" || atom == "debug_assertions" {
        return Err(format!("unsupported target dependency predicate {input}"));
    }
    if input.contains(['(', ')', ',']) || input.is_empty() {
        return Err(format!("invalid target dependency predicate {input}"));
    }
    Ok(cfg.contains(&atom))
}
fn compact(input: &str) -> String {
    input.chars().filter(|c| !c.is_whitespace()).collect()
}
fn check_version(package: &Locked, req: Option<&semver::VersionReq>) -> Result<()> {
    let version = semver::Version::parse(&package.version).map_err(|e| e.to_string())?;
    if req.is_none_or(|r| r.matches(&version)) {
        Ok(())
    } else {
        Err(format!("locked version does not match {}", package.name))
    }
}
fn package_version(fields: &Table, path: &Path) -> Result<String> {
    if let Some(version) = fields.get("version").and_then(toml::Value::as_str) {
        return Ok(version.to_owned());
    }
    if fields
        .get("version")
        .and_then(|v| v.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true)
    {
        let (_, table) = workspace(path)?;
        return table
            .get("workspace")
            .and_then(|w| w.get("package"))
            .and_then(|p| p.get("version"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
            .ok_or("missing workspace package version".into());
    }
    Err("missing package version".into())
}
struct GitManifest {
    path: PathBuf,
    package: Table,
}

fn read_checkout_manifests(root: &Path, found: &mut Vec<GitManifest>) -> Result<()> {
    let manifest = root.join("Cargo.toml");
    if plan_inputs::is_file(&manifest) {
        let mut table = read_table(&manifest)?;
        if let Some(toml::Value::Table(package)) = table.remove("package")
            && package.get("name").and_then(toml::Value::as_str).is_some()
        {
            found.push(GitManifest {
                path: manifest,
                package,
            });
        }
    }
    for directory in directories(root)? {
        if directory
            .file_name()
            .is_some_and(|n| n != ".git" && n != "target")
        {
            read_checkout_manifests(&directory, found)?;
        }
    }
    Ok(())
}
fn directories(path: &Path) -> Result<Vec<PathBuf>> {
    if !plan_inputs::exists(path) {
        return Ok(Vec::new());
    }
    plan_inputs::file_contents(path);
    let mut paths = Vec::new();
    for entry in
        std::fs::read_dir(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}
fn canonical(path: &Path) -> Result<PathBuf> {
    plan_inputs::canonical(path).map_err(|e| format!("cannot open {}: {e}", path.display()))
}
fn read(path: &Path) -> Result<String> {
    plan_inputs::file_contents(path);
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}
fn read_table(path: &Path) -> Result<Table> {
    toml::from_str(&read(path)?).map_err(|e| format!("invalid {}: {e}", path.display()))
}
fn string<'a>(table: &'a Table, key: &str) -> Result<&'a str> {
    table
        .get(key)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("expected string `{key}`"))
}
fn boolean(table: &Table, key: &str, default: bool) -> Result<bool> {
    table.get(key).map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| format!("expected boolean `{key}`"))
    })
}
fn strings(value: Option<&toml::Value>) -> Result<Vec<String>> {
    value.map_or(Ok(Vec::new()), |v| {
        v.as_array()
            .ok_or("expected an array of strings".to_owned())?
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_owned)
                    .ok_or("expected a string".into())
            })
            .collect()
    })
}

fn git_source_matches(source: &str, url: &str, spec: &Table) -> bool {
    let mut identity = format!("git+{url}");
    for key in ["rev", "branch", "tag"] {
        if let Some(value) = spec.get(key).and_then(toml::Value::as_str) {
            identity.push('?');
            identity.push_str(key);
            identity.push('=');
            identity.push_str(&encode_git_ref(value));
        }
    }
    source
        .rsplit_once('#')
        .is_some_and(|(locked, _)| locked == identity)
}

pub(super) fn prepare(options: &Options, build: Option<crate::BuildOptions>) -> Result<ExitCode> {
    let start = build
        .is_some_and(|b| b.timings)
        .then(std::time::Instant::now);
    let native = crate::native_link::RequestScope::enter();
    crate::flib::freshness::set_jobs(options.jobs.map_or(usize::MAX, |jobs| jobs as usize));
    std::thread::scope(|scope| {
        let mut sdk = None;
        let mut hosts = None;
        let mut read_ahead = None;
        let plan = if crate::daemon::serving() {
            let record = |plan: &Plan| plan_record::path(options, plan);
            let plan = warm_plan(options, start.is_some(), |previous| {
                read_ahead = record(previous)
                    .and_then(|record| start_read_ahead(&native, &record, options, build));
                hosts = execute::prefetch_hosts(scope, previous, options, build);
                if hosts.is_none() {
                    sdk = execute::prefetch_host_sdk(scope, previous, options);
                }
                hosts.is_some()
            })?;
            if read_ahead.is_none() {
                read_ahead = record(&plan)
                    .and_then(|record| start_read_ahead(&native, &record, options, build));
            }
            plan
        } else {
            Arc::new(plan_record::plan(options, start.is_some(), |record| {
                read_ahead = start_read_ahead(&native, record, options, build);
            })?)
        };
        if let Some(start) = start {
            eprintln!("{:<38}  {:>10.2?}", "planning", start.elapsed());
        }
        if options.jobs != Some(1) {
            native.prefetch(execute::native_links(
                &plan,
                options,
                build,
                hosts.is_some(),
            ));
        }
        let code = execute::run(scope, plan, options, build, start, sdk, hosts)?;
        if let Some(read_ahead) = read_ahead {
            read_ahead.finish();
        }
        Ok(code)
    })
}

/// Starts reading what the last request with the plan of `record` read.
fn start_read_ahead(
    native: &crate::native_link::RequestScope,
    record: &Path,
    options: &Options,
    build: Option<crate::BuildOptions>,
) -> Option<crate::read_ahead::ReadAhead> {
    if let Some(directory) = record.parent().and_then(Path::parent) {
        native.keep_sdk(directory.join("sdk"));
    }
    let jobs = options.jobs.map_or(usize::MAX, |jobs| jobs as usize);
    if jobs == 1 {
        return None;
    }
    // Both profiles have the same plan and other artifacts.
    let release = build.is_some_and(|build| build.optimized());
    let reads = record.with_extension(if release { "release" } else { "dev" });
    let started = crate::read_ahead::ReadAhead::start(reads, jobs, options.check_mode);
    if started.has_hosts() {
        native.prefetch([flux_codegen::NativeLink::default()]);
    }
    Some(started)
}

struct WarmPlan {
    options: Options,
    directory: PathBuf,
    environment: BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    inputs: plan_inputs::Inputs,
    plan: Arc<Plan>,
}

// Leave at least five of the eight jobs required for host prefetch to
// check macro and script inputs and resolve the SDK in parallel.
const PLAN_JOBS_WITH_HOSTS: usize = 3;

fn warm_plan(
    options: &Options,
    timings: bool,
    prefetch: impl FnOnce(&Arc<Plan>) -> bool,
) -> Result<Arc<Plan>> {
    static LAST: std::sync::Mutex<Option<WarmPlan>> = std::sync::Mutex::new(None);
    let directory = std::env::current_dir().map_err(|e| e.to_string())?;
    let environment: BTreeMap<_, _> = std::env::vars_os().collect();
    let mut key = options.clone();
    key.check_mode = false;
    key.plan = None;
    key.jobs = None;
    let mut last = LAST.lock().expect("plan cache poisoned");
    if let Some(snapshot) = last.as_mut()
        && snapshot.options == key
        && snapshot.directory == directory
        && snapshot.environment == environment
    {
        let jobs = if prefetch(&snapshot.plan) {
            Some(PLAN_JOBS_WITH_HOSTS)
        } else {
            options.jobs.map(|jobs| jobs as usize)
        };
        if snapshot.inputs.current(jobs) {
            if timings {
                eprintln!("reused native package plan");
            }
            return Ok(snapshot.plan.clone());
        }
    }
    let (plan, inputs) = plan_inputs::trace(|| make_plan(options));
    let plan = Arc::new(plan?);
    *last = Some(WarmPlan {
        options: key,
        directory,
        environment,
        inputs,
        plan: plan.clone(),
    });
    Ok(plan)
}

fn cached_source(home: &Path, package: &Locked) -> Result<Option<PathBuf>> {
    find_cached_source(home, package, &mut SourceCaches::default())
}

#[derive(Default)]
struct SourceCaches {
    registries: Option<Vec<PathBuf>>,
    git_revisions: Option<BTreeMap<String, Vec<PathBuf>>>,
    git_manifests: BTreeMap<PathBuf, Vec<GitManifest>>,
}

fn find_cached_source(
    home: &Path,
    package: &Locked,
    caches: &mut SourceCaches,
) -> Result<Option<PathBuf>> {
    let source = package
        .source
        .as_deref()
        .ok_or("expected a cached dependency")?;
    let mut found = Vec::new();
    if source.starts_with("registry+") {
        let registries = match &mut caches.registries {
            Some(registries) => registries,
            None => caches
                .registries
                .insert(directories(&home.join("registry/src"))?),
        };
        for registry in registries {
            // Only Cargo's standard crates.io caches. Source replacement needs explicit support.
            if !registry
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| {
                    s == "index.crates.io-1949cf8c6b5b557f" || s == "github.com-1ecc6299db9ec823"
                })
            {
                continue;
            }
            let root = registry.join(format!("{}-{}", package.name, package.version));
            if plan_inputs::is_file(&root.join("Cargo.toml")) {
                let checksum_file = root.join(".cargo-checksum.json");
                if plan_inputs::is_file(&checksum_file) {
                    let checksum: serde_json::Value = serde_json::from_str(&read(&checksum_file)?)
                        .map_err(|e| format!("invalid cached checksum: {e}"))?;
                    if checksum["package"].as_str() != package.checksum.as_deref() {
                        return Err(format!("cached checksum differs for {}", package.name));
                    }
                }
                found.push(root.join("Cargo.toml"));
            }
        }
    } else if source.starts_with("git+") {
        let commit = source
            .rsplit_once('#')
            .ok_or("git lock entry has no commit")?
            .1;
        if commit.len() != 40 || !commit.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("expected a full locked git commit".into());
        }
        let revisions = match &mut caches.git_revisions {
            Some(revisions) => revisions,
            None => caches.git_revisions.insert(git_revisions(home)?),
        };
        for checkout in revisions.get(commit).into_iter().flatten() {
            let manifests = match caches.git_manifests.entry(checkout.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let mut manifests = Vec::new();
                    read_checkout_manifests(checkout, &mut manifests)?;
                    entry.insert(manifests)
                }
            };
            for manifest in manifests.iter() {
                if manifest.package.get("name").and_then(toml::Value::as_str)
                    == Some(package.name.as_str())
                    && package_version(&manifest.package, &manifest.path)? == package.version
                {
                    found.push(manifest.path.clone());
                }
            }
        }
    }
    found.sort();
    found.dedup();
    match found.as_slice() {
        [path] => canonical(path).map(Some),
        [] => Ok(None),
        _ => Err(format!(
            "multiple cached sources for {} {}; set CARGO_HOME to one cache",
            package.name, package.version
        )),
    }
}

fn git_revisions(home: &Path) -> Result<BTreeMap<String, Vec<PathBuf>>> {
    let mut revisions: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for repo in directories(&home.join("git/checkouts"))? {
        for checkout in directories(&repo)? {
            if checkout
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".flux-fetch-"))
            {
                continue;
            }
            let head = match read_git_head(&checkout.join(".git")) {
                Some(head) => head,
                None => {
                    plan_inputs::untracked_read();
                    super::output(
                        Command::new("git")
                            .arg("-C")
                            .arg(&checkout)
                            .args(["rev-parse", "HEAD"]),
                        "cached git revision",
                    )?
                    .trim()
                    .to_owned()
                }
            };
            revisions.entry(head).or_default().push(checkout);
        }
    }
    Ok(revisions)
}

/// Reads a checkout's `HEAD` commit from its `.git` directory without
/// starting `git`: a detached hash, or a branch in `refs/` or
/// `packed-refs`. Anything else is left to `git rev-parse`.
fn read_git_head(git: &Path) -> Option<String> {
    let is_hash =
        |text: &str| matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit());
    let head = read(&git.join("HEAD")).ok()?;
    let head = head.trim();
    if is_hash(head) {
        return Some(head.to_owned());
    }
    let name = head.strip_prefix("ref: ")?;
    if !name.starts_with("refs/") || name.split('/').any(|part| part.is_empty() || part == "..") {
        return None;
    }
    if let Ok(target) = read(&git.join(name)) {
        let target = target.trim();
        return is_hash(target).then(|| target.to_owned());
    }
    let packed = read(&git.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| {
        let (hash, reference) = line.split_once(' ')?;
        (reference == name && is_hash(hash)).then(|| hash.to_owned())
    })
}

pub(super) fn fetch(options: &FetchOptions) -> Result<ExitCode> {
    fetch::run(options)
}

pub(super) fn generate_lockfile(options: &ResolveOptions) -> Result<ExitCode> {
    resolve::run(options)
}

fn encode_git_ref(value: &str) -> String {
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            result.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(result, "%{byte:02X}");
        }
    }
    result
}

fn source_reference(source: &str) -> &str {
    if source.starts_with("git+") {
        source
            .rsplit_once('#')
            .map_or(source, |(reference, _)| reference)
    } else {
        source
    }
}
fn lock_source_matches(reference: &str, source: &str) -> bool {
    reference == source || reference == source_reference(source)
}

#[cfg(test)]
mod tests {
    use super::predicate;

    #[test]
    fn git_heads_match_git_rev_parse() {
        let directory = std::env::temp_dir().join(format!("flux-git-head-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&directory)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let read = || super::read_git_head(&directory.join(".git"));
        assert_eq!(read(), Some(git(&["rev-parse", "HEAD"])));
        git(&["pack-refs", "--all"]);
        assert!(!directory.join(".git/refs/heads/main").exists());
        assert_eq!(read(), Some(git(&["rev-parse", "HEAD"])));
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&["checkout", "-q", "--detach", "HEAD~1"]);
        assert_eq!(read(), Some(git(&["rev-parse", "HEAD"])));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn target_features_follow_the_target_cfg() {
        let cfg = crate::target::cfg(true)
            .unwrap()
            .iter()
            .map(|s| super::compact(s))
            .collect();
        let baseline = if cfg!(target_arch = "aarch64") {
            "neon"
        } else {
            "sse2"
        };
        let on = format!("target_feature = \"{baseline}\"");
        assert_eq!(predicate(&on, &cfg), Ok(true));
        assert_eq!(predicate("target_feature = \"atomics\"", &cfg), Ok(false));
        assert_eq!(predicate("target_feature = \"avx2\"", &cfg), Ok(false));
        assert_eq!(
            predicate(
                "all(target_arch = \"wasm32\", target_feature = \"atomics\")",
                &cfg
            ),
            Ok(false)
        );
        assert_eq!(predicate("feature = \"std\"", &cfg), Ok(false));
        assert_eq!(predicate("not(feature = \"std\")", &cfg), Ok(true));
        assert!(predicate("feature = std", &cfg).is_err());
    }
}
