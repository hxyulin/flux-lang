//! The pinned IR source closure, shared by IR and float-folder comparisons.
use flux_hir::{SourceCrate, SourceDb};
use flux_intern::Symbol;
use flux_syntax::Edition;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Each package and the indices of its dependencies, which come before it.
const PACKAGES: [(&str, &[usize]); 4] = [
    ("smallvec", &[]),
    ("keel-asm-ir", &[0]),
    ("keel-util", &[]),
    ("keel-ir", &[1, 2]),
];
/// The index of `keel-ir` in [`sources`].
pub const KEEL_IR: usize = PACKAGES.len() - 1;

fn crate_name(index: usize) -> String {
    PACKAGES[index].0.replace('-', "_")
}

pub fn packages(metadata: &Value) -> Vec<&Value> {
    let packages: Vec<_> = PACKAGES
        .iter()
        .map(|(name, _)| {
            metadata["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == *name)
                .unwrap()
        })
        .collect();
    for (index, package) in packages.iter().enumerate() {
        let node = metadata["resolve"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == package["id"])
            .unwrap();
        assert!(node["features"].as_array().unwrap().is_empty());
        let actual: Vec<_> = node["deps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| {
                d["dep_kinds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|k| k["kind"].is_null())
            })
            .map(|d| &d["pkg"])
            .collect();
        let (name, dependencies) = PACKAGES[index];
        let expected: Vec<_> = dependencies.iter().map(|&i| &packages[i]["id"]).collect();
        assert_eq!(actual, expected, "IR closure for {name}");
    }
    packages
}

pub fn source(package: &Value) -> PathBuf {
    PathBuf::from(
        package["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["kind"].as_array().unwrap().iter().any(|k| k == "lib"))
            .unwrap()["src_path"]
            .as_str()
            .unwrap(),
    )
}

pub fn compile_reference(metadata: &Value, root: &Path) -> PathBuf {
    for (index, package) in packages(metadata).iter().enumerate() {
        let name = crate_name(index);
        let mut command = Command::new("rustc");
        command
            .arg(format!(
                "--edition={}",
                package["edition"].as_str().unwrap()
            ))
            .arg(format!("--crate-name={name}"))
            .args(["--crate-type=rlib", "-Cpanic=abort", "-L"])
            .arg(format!("dependency={}", root.display()))
            .arg(source(package))
            .arg("-o")
            .arg(root.join(format!("lib{name}.rlib")));
        for &dependency in PACKAGES[index].1 {
            let dependency = crate_name(dependency);
            command.arg("--extern").arg(format!(
                "{dependency}={}",
                root.join(format!("lib{dependency}.rlib")).display()
            ));
        }
        let output = super::process::run(
            &mut command,
            root,
            &format!("rustc-{name}-library"),
            std::time::Duration::from_secs(60),
        )
        .completed();
        super::oracle::success(&output, &format!("rustc {name} library"));
    }
    root.join("libkeel_ir.rlib")
}

pub fn sources(db: &mut SourceDb, metadata: &Value) -> Vec<SourceCrate> {
    packages(metadata)
        .iter()
        .enumerate()
        .map(|(index, package)| {
            let edition = match package["edition"].as_str().unwrap() {
                "2018" => Edition::E2018,
                "2024" => Edition::E2024,
                _ => panic!("unexpected IR dependency edition"),
            };
            SourceCrate {
                root: db.load_with_edition(&source(package), edition).unwrap(),
                name: Symbol::intern(&crate_name(index)),
                dependencies: PACKAGES[index]
                    .1
                    .iter()
                    .map(|&i| (Symbol::intern(&crate_name(i)), i))
                    .collect(),
            }
        })
        .collect()
}
