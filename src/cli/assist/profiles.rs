//! CI profile selection is opt-in. Unconfigured projects keep their existing checks.
use super::*;
use std::env;

const INVALID: &str = "invalid_ci_profile";
pub(super) const NAMES: [&str; 3] = ["fast", "standard", "strict"];

pub(super) struct Profile {
    pub name: &'static str,
    pub source: &'static str,
    pub trigger: Option<&'static str>,
    pub coverage: Option<f64>,
    pub mutation: Option<mutation::ci::Config>,
}

fn automatic(has_base: bool) -> (&'static str, &'static str) {
    let value = |key| env::var(key).unwrap_or_default();
    if value("GITHUB_REF_TYPE") == "tag" {
        ("strict", "GITHUB_REF_TYPE")
    } else if value("GITHUB_REF").starts_with("refs/tags/") {
        ("strict", "GITHUB_REF")
    } else if value("GITHUB_EVENT_NAME") == "release" {
        ("strict", "GITHUB_EVENT_NAME")
    } else if !value("CI_COMMIT_TAG").is_empty() {
        ("strict", "CI_COMMIT_TAG")
    } else if value("CI_ENVIRONMENT_TIER") == "production" {
        ("strict", "CI_ENVIRONMENT_TIER")
    } else if has_base {
        ("standard", "--base")
    } else if matches!(value("CI").as_str(), "true" | "1") {
        ("standard", "CI")
    } else if let Some(key) = [
        "GITHUB_EVENT_NAME",
        "CI_PIPELINE_SOURCE",
        "CI_MERGE_REQUEST_IID",
    ]
    .into_iter()
    .find(|key| !value(key).is_empty())
    {
        ("standard", key)
    } else {
        ("fast", "local")
    }
}

fn valid(name: &str) -> bool {
    name == "auto" || NAMES.contains(&name)
}

impl Profile {
    pub fn resolve(manifest: &toml::Value, cli: Option<&str>, has_base: bool) -> Result<Self> {
        let ci = manifest.get("ci");
        let default = ci
            .and_then(|table| table.get("profile"))
            .map(|v| v.as_str().filter(|s| valid(s)).ok_or(INVALID))
            .transpose()?;
        let env_profile = env::var_os("SOLI_CI_PROFILE");
        let (requested, source) = if let Some(name) = cli {
            (name, "cli")
        } else if let Some(name) = &env_profile {
            (name.to_str().ok_or(INVALID)?, "env")
        } else if let Some(name) = default {
            (name, "manifest")
        } else {
            ("standard", "default")
        };
        let (name, trigger) = if requested == "auto" {
            let (name, signal) = automatic(has_base);
            (name, Some(signal))
        } else {
            (
                NAMES.into_iter().find(|n| *n == requested).ok_or(INVALID)?,
                None,
            )
        };
        let shared = ci.and_then(|table| table.get("mutation"));
        let inherited = mutation::ci::Config::read(shared)?;
        let mut profile = Self {
            name,
            source,
            trigger,
            coverage: None,
            mutation: if name == "fast" { None } else { inherited },
        };
        // Validate every named section before allowing ci --fix to edit the checkout.
        if let Some(profiles) = ci.and_then(|table| table.get("profiles")) {
            for (key, section) in profiles.as_table().ok_or(INVALID)? {
                let table = section.as_table().ok_or(INVALID)?;
                if !NAMES.contains(&key.as_str())
                    || table
                        .keys()
                        .any(|k| !matches!(k.as_str(), "coverage_min" | "mutation"))
                {
                    return Err(INVALID);
                }
                if let Some(v) = table.get("coverage_min") {
                    let threshold = v
                        .as_float()
                        .or_else(|| v.as_integer().map(|n| n as f64))
                        .filter(|n| (0.0..=100.0).contains(n))
                        .ok_or(INVALID)?;
                    if key == name {
                        profile.coverage = Some(threshold);
                    }
                }
                if let Some(local) = table.get("mutation") {
                    let mut merged = shared
                        .and_then(toml::Value::as_table)
                        .cloned()
                        .unwrap_or_default();
                    merged.extend(local.as_table().ok_or(INVALID)?.clone());
                    let mutation = mutation::ci::Config::read(Some(&toml::Value::Table(merged)))?;
                    if key == name {
                        profile.mutation = mutation;
                    }
                }
            }
        }
        Ok(profile)
    }

    pub fn annotate(&self, report: &mut Value) {
        report["profile"] = json!(self.name);
        report["profile_source"] = json!(self.source);
        report["profile_auto"] = json!(self.trigger.is_some());
    }
}
