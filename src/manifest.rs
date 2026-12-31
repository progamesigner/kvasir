use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use serde_json::Value as Json;

pub struct ManifestDep {
    pub target_package: String,
    pub dep_type: &'static str,
    pub manifest_path: String,
}

#[derive(Default)]
pub struct RepoManifests {
    pub package_names: BTreeSet<String>,
    pub dependencies: Vec<ManifestDep>,
}

impl RepoManifests {
    /// Read a package manifest; other files and unreadable manifests add nothing.
    pub fn add(&mut self, path: &Path, rel_path: &str) {
        let parse = match path.file_name().and_then(|name| name.to_str()) {
            Some("pyproject.toml") => Self::pyproject,
            Some("go.mod") => Self::go_mod,
            Some("Cargo.toml") => Self::cargo,
            Some("package.json") => Self::package_json,
            _ => return,
        };
        if let Ok(raw) = std::fs::read(path) {
            let _ = parse(self, &String::from_utf8_lossy(&raw), rel_path);
        }
    }

    fn pyproject(&mut self, text: &str, rel_path: &str) -> Result<()> {
        let data: Json = toml::from_str(text)?;
        self.package(&data["project"]["name"]);
        for dep in data["project"]["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let end = |c: char| "<>=!~;[".contains(c) || c.is_whitespace();
            let package = dep.as_str().and_then(|dep| dep.split(end).next());
            self.dependency(package.unwrap_or_default(), "pyproject", rel_path);
        }
        Ok(())
    }

    fn go_mod(&mut self, text: &str, rel_path: &str) -> Result<()> {
        let mut in_require = false;
        for raw in text.lines() {
            let line = raw.split("//").next().unwrap_or_default().trim();
            let mut words = line.split_whitespace();
            if line.starts_with("module ") {
                self.package_names.extend(words.nth(1).map(Into::into));
            } else if line.starts_with("require (") {
                in_require = true;
            } else if in_require && line == ")" {
                in_require = false;
            } else if in_require {
                self.dependency(words.next().unwrap_or_default(), "go.mod", rel_path);
            } else if line.starts_with("require ") {
                self.dependency(words.nth(1).unwrap_or_default(), "go.mod", rel_path);
            }
        }
        Ok(())
    }

    fn cargo(&mut self, text: &str, rel_path: &str) -> Result<()> {
        let data: Json = toml::from_str(text)?;
        self.package(&data["package"]["name"]);
        let sections = ["dependencies", "dev-dependencies", "build-dependencies"];
        self.sections(&data, &sections, "Cargo.toml", rel_path);
        Ok(())
    }

    fn package_json(&mut self, text: &str, rel_path: &str) -> Result<()> {
        let data: Json = serde_json::from_str(text)?;
        self.package(&data["name"]);
        let sections = ["dependencies", "devDependencies", "peerDependencies"];
        self.sections(&data, &sections, "package.json", rel_path);
        Ok(())
    }

    fn sections(&mut self, data: &Json, names: &[&str], dep_type: &'static str, rel_path: &str) {
        for name in names {
            for (package, _) in data[*name].as_object().into_iter().flatten() {
                self.dependency(package, dep_type, rel_path);
            }
        }
    }

    fn package(&mut self, name: &Json) {
        let name = name.as_str().filter(|name| !name.is_empty());
        self.package_names.extend(name.map(Into::into));
    }

    fn dependency(&mut self, package: &str, dep_type: &'static str, rel_path: &str) {
        if !package.is_empty() {
            self.dependencies.push(ManifestDep {
                target_package: package.into(),
                dep_type,
                manifest_path: rel_path.into(),
            });
        }
    }
}
