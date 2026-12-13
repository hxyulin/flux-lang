//! The pinned IR source closure, shared by IR and float-folder comparisons.
use flux_hir::{CrateCfg, SourceCrate, SourceDb};
use flux_intern::Symbol;
use flux_syntax::Edition;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Each package, its enabled features and the indices of its dependencies,
/// which come before it, in the order Cargo lists them.
const PACKAGES: [(&str, &[&str], &[usize]); 5] = [
    ("smallvec", &[], &[]),
    ("memchr", &["alloc", "default", "std"], &[]),
    ("keel-util", &[], &[]),
    ("keel-asm-ir", &[], &[2, 1, 0]),
    ("keel-ir", &[], &[3, 2]),
];
/// The index of `keel-ir` in [`sources`].
pub const KEEL_IR: usize = PACKAGES.len() - 1;

fn crate_name(index: usize) -> String {
    PACKAGES[index].0.replace('-', "_")
}

pub fn packages(metadata: &Value) -> Vec<&Value> {
    let packages: Vec<_> = PACKAGES
        .iter()
        .map(|(name, ..)| {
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
        let (name, features, dependencies) = PACKAGES[index];
        assert_eq!(node["features"], serde_json::json!(features), "{name}");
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
        for feature in PACKAGES[index].1 {
            command.arg("--cfg").arg(format!("feature=\"{feature}\""));
        }
        for &dependency in PACKAGES[index].2 {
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
                "2021" => Edition::E2021,
                "2024" => Edition::E2024,
                _ => panic!("unexpected IR dependency edition"),
            };
            let root = db.load_with_edition(&source(package), edition).unwrap();
            let values = PACKAGES[index]
                .1
                .iter()
                .map(|feature| (Symbol::intern("feature"), Symbol::intern(feature)))
                .collect();
            db.set_crate_cfg(
                root,
                CrateCfg {
                    names: vec![],
                    values,
                },
            )
            .unwrap();
            SourceCrate {
                root,
                name: Symbol::intern(&crate_name(index)),
                dependencies: PACKAGES[index]
                    .2
                    .iter()
                    .map(|&i| (Symbol::intern(&crate_name(i)), i))
                    .collect(),
            }
        })
        .collect()
}
