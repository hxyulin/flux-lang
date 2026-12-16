//! Keeps a package plan on disk for the next process that asks for it.
//!
//! The record holds the plan and everything the planner read: hashes of the
//! manifests, lock file, configuration and directory listings, the paths that
//! were missing, and the canonical spelling of the others. A later request
//! takes the plan only after it has read all of them again and found them
//! unchanged. The options, directory, environment and compiler are the key.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use super::plan_inputs::{self, Inputs, StoredInput};
use super::{Options, Plan, PlannedPackage, Result, Unit, config::Configuration, targets::Target};
use crate::flib::executable::Stamp;

type Digest = [u8; 32];

/// Changes whenever the layout of a record does.
const VERSION: &[u8] = b"flux package plan 1";
/// A directory with more files than this is emptied before the next record.
/// Each record can have a list of files to read ahead beside it.
const MAX_FILES: usize = 128;

#[derive(Deserialize, Serialize)]
struct Record {
    inputs: Vec<(PathBuf, StoredInput)>,
    plan: StoredPlan,
}

#[derive(Deserialize, Serialize)]
struct StoredPlan {
    version: u32,
    host: String,
    target: String,
    workspace_root: PathBuf,
    lockfile: PathBuf,
    packages: Vec<StoredPackage>,
    units: Vec<StoredUnit>,
    root_unit: Option<usize>,
    root_units: Vec<usize>,
    configuration: Configuration,
    profiles: Option<StoredValue>,
}

#[derive(Deserialize, Serialize)]
struct StoredPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    manifest: PathBuf,
    links: Option<String>,
    fields: Vec<(String, StoredValue)>,
}

#[derive(Deserialize, Serialize)]
struct StoredUnit {
    package: usize,
    domain: super::Domain,
    feature_domain: super::Domain,
    target: super::targets::Stored,
    features: Vec<String>,
    dependencies: Vec<(String, usize)>,
    build_script: Option<usize>,
}

/// A manifest value. `toml::Value` can only be read from a format that
/// describes its own types.
#[derive(Deserialize, Serialize)]
enum StoredValue {
    String(String),
    Integer(i64),
    Float(f64),
    Boolean(bool),
    Datetime(String),
    Array(Vec<StoredValue>),
    Table(Vec<(String, StoredValue)>),
}

fn store_table(table: &toml::Table) -> Vec<(String, StoredValue)> {
    table
        .iter()
        .map(|(key, value)| (key.clone(), StoredValue::new(value)))
        .collect()
}

fn load_table(entries: Vec<(String, StoredValue)>) -> Option<toml::Table> {
    entries
        .into_iter()
        .map(|(key, value)| Some((key, value.load()?)))
        .collect()
}

impl StoredValue {
    fn new(value: &toml::Value) -> Self {
        match value {
            toml::Value::String(value) => Self::String(value.clone()),
            toml::Value::Integer(value) => Self::Integer(*value),
            toml::Value::Float(value) => Self::Float(*value),
            toml::Value::Boolean(value) => Self::Boolean(*value),
            toml::Value::Datetime(value) => Self::Datetime(value.to_string()),
            toml::Value::Array(values) => Self::Array(values.iter().map(Self::new).collect()),
            toml::Value::Table(table) => Self::Table(store_table(table)),
        }
    }

    fn load(self) -> Option<toml::Value> {
        Some(match self {
            Self::String(value) => toml::Value::String(value),
            Self::Integer(value) => toml::Value::Integer(value),
            Self::Float(value) => toml::Value::Float(value),
            Self::Boolean(value) => toml::Value::Boolean(value),
            Self::Datetime(value) => toml::Value::Datetime(value.parse().ok()?),
            Self::Array(values) => {
                toml::Value::Array(values.into_iter().map(Self::load).collect::<Option<_>>()?)
            }
            Self::Table(entries) => toml::Value::Table(load_table(entries)?),
        })
    }
}

impl StoredPlan {
    fn new(plan: &Plan) -> Self {
        Self {
            version: plan.version,
            host: plan.host.clone(),
            target: plan.target.clone(),
            workspace_root: plan.workspace_root.clone(),
            lockfile: plan.lockfile.clone(),
            packages: plan
                .packages
                .iter()
                .map(|package| StoredPackage {
                    name: package.name.clone(),
                    version: package.version.clone(),
                    source: package.source.clone(),
                    checksum: package.checksum.clone(),
                    manifest: package.manifest.clone(),
                    links: package.links.clone(),
                    fields: store_table(&package.fields),
                })
                .collect(),
            units: plan
                .units
                .iter()
                .map(|unit| StoredUnit {
                    package: unit.package,
                    domain: unit.domain,
                    feature_domain: unit.feature_domain,
                    target: unit.target.store(),
                    features: unit.features.clone(),
                    dependencies: unit.dependencies.clone(),
                    build_script: unit.build_script,
                })
                .collect(),
            root_unit: plan.root_unit,
            root_units: plan.root_units.clone(),
            configuration: plan.configuration.clone(),
            profiles: plan.profiles.as_ref().map(StoredValue::new),
        }
    }

    fn load(self) -> Option<Plan> {
        let packages = self
            .packages
            .into_iter()
            .map(|package| {
                Some(PlannedPackage {
                    name: package.name,
                    version: package.version,
                    source: package.source,
                    checksum: package.checksum,
                    manifest: package.manifest,
                    links: package.links,
                    fields: load_table(package.fields)?,
                })
            })
            .collect::<Option<_>>()?;
        let profiles = match self.profiles {
            Some(profiles) => Some(profiles.load()?),
            None => None,
        };
        Some(Plan {
            version: self.version,
            kind: super::PLAN_KIND,
            host: self.host,
            target: self.target,
            workspace_root: self.workspace_root,
            lockfile: self.lockfile,
            packages,
            units: self
                .units
                .into_iter()
                .map(|unit| Unit {
                    package: unit.package,
                    domain: unit.domain,
                    feature_domain: unit.feature_domain,
                    target: Target::load(unit.target),
                    features: unit.features,
                    dependencies: unit.dependencies,
                    build_script: unit.build_script,
                })
                .collect(),
            root_unit: self.root_unit,
            root_units: self.root_units,
            configuration: self.configuration,
            profiles,
        })
    }
}

/// Plans `options`, or takes the plan of an earlier process whose inputs
/// still match. Calls `found` with the path of the record before it reads an
/// existing one, or after it has planned.
pub(super) fn plan(options: &Options, timings: bool, mut found: impl FnMut(&Path)) -> Result<Plan> {
    let Some(name) = record_name(options) else {
        return super::make_plan(options);
    };
    let manifest = std::path::absolute(&options.manifest_path).ok();
    let jobs = options.jobs.map_or(MAX_WORKERS, |jobs| jobs as usize);
    let roots = manifest.iter().flat_map(|path| path.ancestors().skip(1));
    let record = (roots.map(|root| directory(root).join(&name)))
        .find_map(|path| Some((std::fs::read(&path).ok()?, path)));
    if let Some((bytes, path)) = &record {
        found(path);
        if let Some(plan) = read(bytes, jobs) {
            if timings {
                eprintln!("reused recorded package plan");
            }
            return Ok(plan);
        }
    }
    let (plan, inputs) = plan_inputs::trace(|| super::make_plan(options));
    let plan = plan?;
    if record.is_none() {
        found(&directory(&plan.workspace_root).join(&name));
    }
    // The next process plans again if the record cannot be written.
    let _ = write(&plan, &inputs, &name);
    Ok(plan)
}

/// The record of `plan` as a process without a daemon names it.
pub(super) fn path(options: &Options, plan: &Plan) -> Option<PathBuf> {
    Some(directory(&plan.workspace_root).join(record_name(options)?))
}

fn directory(workspace: &Path) -> PathBuf {
    workspace.join("target/flux/plans")
}

/// Names the record after everything that selects a plan apart from the
/// files that the planner reads.
fn record_name(options: &Options) -> Option<String> {
    let compiler = std::env::current_exe().ok()?;
    let stamp = Stamp::of(&std::fs::metadata(&compiler).ok()?);
    let mut selection = options.clone();
    selection.plan = None;
    selection.jobs = None;
    let key = (
        compiler.to_str()?,
        stamp,
        std::env::current_dir().ok()?,
        format!("{selection:?}"),
    );
    let mut hash = blake3::Hasher::new();
    hash.update(VERSION);
    hash.update(&postcard::to_allocvec(&key).ok()?);
    let mut environment: Vec<_> = crate::daemon::build_environment().collect();
    environment.sort_unstable();
    for (name, value) in environment {
        for field in [name, value] {
            let bytes = field.as_encoded_bytes();
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
    Some(format!("{}.bin", hash.finalize().to_hex()))
}

const MAX_WORKERS: usize = 4;

fn read(bytes: &[u8], jobs: usize) -> Option<Plan> {
    let (digest, body) = bytes.split_at_checked(blake3::OUT_LEN)?;
    if blake3::hash(body).as_bytes() != digest {
        return None;
    }
    let Record { inputs, plan } = postcard::from_bytes(body).ok()?;
    inputs_match(&inputs, jobs.min(MAX_WORKERS))
        .then(|| plan.load())
        .flatten()
}

fn inputs_match(inputs: &[(PathBuf, StoredInput)], workers: usize) -> bool {
    const GROUP: usize = 16;
    let groups: Vec<_> = inputs.chunks(GROUP).collect();
    let next = AtomicUsize::new(0);
    let current = AtomicBool::new(true);
    let check = || {
        while current.load(Ordering::Relaxed)
            && let Some(group) = groups.get(next.fetch_add(1, Ordering::Relaxed))
        {
            if !group.iter().all(|(path, input)| input.matches(path)) {
                current.store(false, Ordering::Relaxed);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..workers.min(groups.len()) {
            // The other threads take the groups of one that cannot start.
            let _ = std::thread::Builder::new().spawn_scoped(scope, check);
        }
        check();
    });
    current.into_inner()
}

fn write(plan: &Plan, inputs: &Inputs, name: &str) -> Option<()> {
    let record = Record {
        inputs: inputs.store()?,
        plan: StoredPlan::new(plan),
    };
    let body = postcard::to_allocvec(&record).ok()?;
    let digest: Digest = blake3::hash(&body).into();
    let directory = directory(&plan.workspace_root);
    std::fs::create_dir_all(&directory).ok()?;
    if std::fs::read_dir(&directory).ok()?.count() > MAX_FILES {
        for entry in std::fs::read_dir(&directory).ok()?.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    crate::flib::write_cache(&directory.join(name), &[digest.as_slice(), &body].concat()).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn manifest_values_survive_a_record() {
        let table: toml::Table = toml::from_str(
            "text = 'a'\nnumber = -3\nfloat = 1.5\nflag = true\nday = 2026-12-17\n\
             list = [1, 'b', { c = 2 }]\n[nested]\nkey = 'value'\n",
        )
        .unwrap();
        let bytes = postcard::to_allocvec(&store_table(&table)).unwrap();
        let stored = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(load_table(stored), Some(table));
    }

    #[test]
    fn recorded_inputs_reject_changes_to_files_listings_and_missing_paths() {
        use std::time::Duration;

        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-plan-record"));
        let root = scratch.path().canonicalize().unwrap();
        let manifest = root.join("Cargo.toml");
        let binaries = root.join("bin");
        let missing = root.join("build.rs");
        std::fs::create_dir(&binaries).unwrap();
        std::fs::write(&manifest, "first").unwrap();
        std::fs::write(binaries.join("one.rs"), "").unwrap();
        let observe = || {
            let (_, inputs) = plan_inputs::trace(|| {
                plan_inputs::canonical(&manifest).unwrap();
                plan_inputs::file_contents(&manifest);
                plan_inputs::file_contents(&binaries);
                assert!(!plan_inputs::is_file(&missing));
            });
            inputs.store()
        };
        // A file written just now could change again with the same stamp.
        assert!(observe().is_none());
        std::thread::sleep(Duration::from_millis(2100));
        let inputs = observe().unwrap();
        assert_eq!(inputs.len(), 3);
        assert!(inputs_match(&inputs, 4));

        // Equal contents match whatever the time of the write.
        std::fs::write(&manifest, "first").unwrap();
        assert!(inputs_match(&inputs, 4));
        std::fs::write(&manifest, "other").unwrap();
        assert!(!inputs_match(&inputs, 4));
        std::fs::write(&manifest, "first").unwrap();

        std::fs::write(binaries.join("two.rs"), "").unwrap();
        assert!(!inputs_match(&inputs, 4));
        std::fs::remove_file(binaries.join("two.rs")).unwrap();
        assert!(inputs_match(&inputs, 4));
        std::fs::remove_file(binaries.join("one.rs")).unwrap();
        std::fs::create_dir(binaries.join("one.rs")).unwrap();
        assert!(!inputs_match(&inputs, 4));
        std::fs::remove_dir(binaries.join("one.rs")).unwrap();
        std::fs::write(binaries.join("one.rs"), "").unwrap();

        std::fs::write(&missing, "").unwrap();
        assert!(!inputs_match(&inputs, 4));
        std::fs::remove_file(&missing).unwrap();
        assert!(inputs_match(&inputs, 4));

        let moved = root.join("elsewhere.toml");
        std::fs::rename(&manifest, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &manifest).unwrap();
        assert!(!inputs_match(&inputs, 4));
    }
}
