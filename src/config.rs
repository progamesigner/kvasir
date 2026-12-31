use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use fancy_regex::Regex;
use serde::Deserialize;
use serde_yaml::Value;

const CONFIG_VERSION: u64 = 1;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub db_path: Option<String>,
    pub zoekt_url: Option<String>,
}

impl Config {
    /// Read the optional YAML file, then let `KVASIR_DB_PATH` and `KVASIR_ZOEKT_URL` override it.
    pub fn load() -> Result<Config> {
        let mut config = Config::default();
        if let Some(path) = non_empty("KVASIR_CONFIG_FILE") {
            let text = std::fs::read_to_string(&path).with_context(|| format!("read {path}"))?;
            config = parse(&text).with_context(|| format!("parse {path}"))?;
            for value in [&mut config.db_path, &mut config.zoekt_url] {
                *value = value.as_deref().map(expand).transpose()?;
            }
        }
        config.db_path = non_empty("KVASIR_DB_PATH").or(config.db_path);
        config.zoekt_url = non_empty("KVASIR_ZOEKT_URL").or(config.zoekt_url);
        Ok(config)
    }
}

/// Check the version before the other keys, which another version may name differently.
fn parse(text: &str) -> Result<Config> {
    let mut data: Value = serde_yaml::from_str(text)?;
    let version = data.as_mapping_mut().and_then(|map| map.remove("version"));
    match version {
        Some(version) if version.as_u64() == Some(CONFIG_VERSION) => {}
        Some(version) => {
            let found = serde_yaml::to_string(&version)?;
            bail!("found version {}, expected {CONFIG_VERSION}", found.trim());
        }
        None => bail!("found no version, expected {CONFIG_VERSION}"),
    }
    Ok(serde_yaml::from_value(data)?)
}

pub fn default_db_path() -> Result<PathBuf> {
    let home = env::home_dir().context("no home directory")?;
    Ok(home.join(".cache/kvasir/index.db"))
}

fn non_empty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// Replace each `${VAR}` with its environment value; an unset variable is an error.
fn expand(value: &str) -> Result<String> {
    let mut expanded = String::new();
    let mut end = 0;
    for captures in Regex::new(r"\$\{(\w+)\}")?.captures_iter(value) {
        let captures = captures?;
        let (Some(reference), Some(name)) = (captures.get(0), captures.get(1)) else {
            continue;
        };
        expanded += &value[end..reference.start()];
        expanded += &env::var(name.as_str()).with_context(|| format!("${{{}}}", name.as_str()))?;
        end = reference.end();
    }
    Ok(expanded + &value[end..])
}
