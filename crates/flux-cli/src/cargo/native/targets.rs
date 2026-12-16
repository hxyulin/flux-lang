//! Cargo target discovery and selection for the native planner.
use super::{Options, Package, Result, Table, boolean, canonical, string, strings};
use crate::package::manifest;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize)]
pub(super) struct Target {
    pub(super) name: String,
    pub(super) root: PathBuf,
    pub(super) edition: String,
    pub(super) kind: String,
    pub(super) required_features: Vec<String>,
    #[serde(skip)]
    test: bool,
    #[serde(skip)]
    doctest: bool,
    /// Whether tests of this target use the built-in harness.
    #[serde(skip)]
    pub(super) harness: bool,
    #[serde(skip)]
    pub(super) proc_macro: bool,
}

/// The fields of a [`Target`] in a plan record. The audit plan leaves the
/// flags out.
pub(super) type Stored = (
    (String, PathBuf, String, String, Vec<String>),
    (bool, bool, bool, bool),
);

impl Target {
    pub(super) fn store(&self) -> Stored {
        let Self {
            name,
            root,
            edition,
            kind,
            required_features,
            test,
            doctest,
            harness,
            proc_macro,
        } = self.clone();
        (
            (name, root, edition, kind, required_features),
            (test, doctest, harness, proc_macro),
        )
    }

    pub(super) fn load(stored: Stored) -> Self {
        let ((name, root, edition, kind, required_features), (test, doctest, harness, proc_macro)) =
            stored;
        Self {
            name,
            root,
            edition,
            kind,
            required_features,
            test,
            doctest,
            harness,
            proc_macro,
        }
    }

    pub(super) fn build_script(root: PathBuf, edition: &str) -> Self {
        Self {
            name: "build_script_build".into(),
            root,
            edition: edition.into(),
            kind: "build-script".into(),
            required_features: Vec::new(),
            test: false,
            doctest: false,
            harness: false,
            proc_macro: false,
        }
    }

    fn with_kind(&self, kind: &str) -> Self {
        Self {
            kind: kind.into(),
            ..self.clone()
        }
    }
}

/// The targets of `package` that a build or test command selects.
pub(super) fn select(package: &Package, options: &Options) -> Result<Vec<Target>> {
    let library = package.library.as_ref();
    let doctest = library
        .filter(|library| library.doctest)
        .map(|library| library.with_kind("doctest"));
    if options.doc_mode {
        return Ok(doctest.into_iter().collect());
    }
    let named = options.lib || options.bins || options.bin.is_some();
    let named = named || options.test_target.is_some();
    let binary = |target: &Target| options.bin.as_ref().is_none_or(|name| *name == target.name);
    let mut targets = Vec::new();
    if !options.test_mode {
        targets.extend(library.filter(|_| options.lib || !named).cloned());
        if !named || options.bins || options.bin.is_some() {
            targets.extend(declared(package, "bin")?.into_iter().filter(binary));
        }
        return Ok(targets);
    }
    // Naming a target tests it even when the manifest turns its tests off.
    let tested = |target: &Target| named || target.test;
    if options.lib || !named {
        targets.extend(
            library
                .filter(|library| tested(library))
                .map(|library| library.with_kind("test-lib")),
        );
    }
    if options.bins || options.bin.is_some() || !named {
        targets.extend(
            declared(package, "bin")?
                .iter()
                .filter(|target| binary(target) && tested(target))
                .map(|target| target.with_kind("test-bin")),
        );
    }
    if options.test_target.is_some() || !named {
        let mut tests = declared(package, "test")?;
        tests.retain(|target| {
            tested(target)
                && options
                    .test_target
                    .as_ref()
                    .is_none_or(|name| *name == target.name)
        });
        if !tests.is_empty() {
            // Integration tests can run the package's binaries.
            targets.splice(0..0, declared(package, "bin")?);
        }
        targets.extend(tests);
    }
    if !named && !options.tests_only && !options.test_no_run {
        targets.extend(doctest);
    }
    Ok(targets)
}

fn declared(package: &Package, kind: &str) -> Result<Vec<Target>> {
    let dir = package.manifest.parent().ok_or("manifest has no parent")?;
    let automatic = match kind {
        "bin" => "autobins",
        _ => "autotests",
    };
    let automatic = package
        .fields
        .get(automatic)
        .map(|_| boolean(&package.fields, automatic, true))
        .transpose()?;
    manifest::target_sources(
        dir,
        &package.table,
        string(&package.fields, "name")?,
        string(&package.fields, "edition")?,
        kind,
        automatic,
    )?
    .into_iter()
    .map(|source| {
        let mut fields = match source.declaration {
            Some(toml::Value::Table(fields)) => fields,
            _ => Table::new(),
        };
        fields.insert("name".into(), source.name.into());
        fields.insert("path".into(), source.path.into());
        target(dir, &package.fields, &fields, kind)
    })
    .collect()
}

/// Reads a target table whose `name` defaults to the package name.
pub(super) fn target(dir: &Path, package: &Table, fields: &Table, kind: &str) -> Result<Target> {
    let name = fields
        .get("name")
        .and_then(toml::Value::as_str)
        .unwrap_or(string(package, "name")?);
    let path = fields
        .get("path")
        .and_then(toml::Value::as_str)
        .unwrap_or("src/lib.rs");
    Ok(Target {
        name: if matches!(kind, "bin" | "test") {
            name.into()
        } else {
            name.replace('-', "_")
        },
        root: canonical(&dir.join(path))?,
        edition: fields
            .get("edition")
            .and_then(toml::Value::as_str)
            .unwrap_or(string(package, "edition")?)
            .into(),
        kind: kind.into(),
        required_features: strings(fields.get("required-features"))?,
        test: boolean(fields, "test", true)?,
        doctest: boolean(fields, "doctest", true)?,
        harness: boolean(fields, "harness", true)?,
        proc_macro: kind == "proc-macro",
    })
}
