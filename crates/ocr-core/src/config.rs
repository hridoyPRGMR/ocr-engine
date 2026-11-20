//! Preprocessing profiles loaded from TOML.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::error::{OcrError, Result};

pub const DEFAULT_PROFILES_TOML: &str = include_str!("../../../config/profiles.toml");

fn t() -> bool {
    true
}
fn max_side() -> u32 {
    3000
}
fn clip() -> f32 {
    0.01
}
fn block() -> f32 {
    0.06
}
fn bias() -> f32 {
    0.12
}
fn max_deg() -> f32 {
    10.0
}
fn col_gap() -> f32 {
    2.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default = "max_side")]
    pub max_side: u32,
    #[serde(default = "t")]
    pub grayscale: bool,
    #[serde(default = "t")]
    pub contrast: bool,
    #[serde(default = "clip")]
    pub contrast_clip: f32,
    #[serde(default)]
    pub adaptive_threshold: bool,
    #[serde(default = "block")]
    pub threshold_block: f32,
    #[serde(default = "bias")]
    pub threshold_bias: f32,
    #[serde(default)]
    pub deskew: bool,
    #[serde(default = "max_deg")]
    pub deskew_max_degrees: f32,
    /// Reserved; no-op.
    #[serde(default)]
    pub perspective: bool,
    #[serde(default = "col_gap")]
    pub column_gap: f32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Profiles {
    pub profiles: BTreeMap<String, Profile>,
}

impl Profiles {
    pub fn from_toml(s: &str) -> Result<Self> {
        let p: Profiles = toml::from_str(s)
            .map_err(|e| OcrError::internal(format!("invalid profiles TOML: {e}")))?;
        if !p.profiles.contains_key("document") {
            return Err(OcrError::internal(
                "profiles TOML must define a `document` profile",
            ));
        }
        Ok(p)
    }

    pub fn embedded() -> Self {
        Self::from_toml(DEFAULT_PROFILES_TOML).expect("embedded profiles.toml is valid")
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let s = std::fs::read_to_string(path).map_err(|e| {
            OcrError::internal(format!("cannot read profiles {}: {e}", path.display()))
        })?;
        Self::from_toml(&s)
    }

    pub fn get(&self, name: &str) -> Result<&Profile> {
        self.profiles.get(name).ok_or_else(|| {
            OcrError::invalid(format!(
                "unknown profile `{name}`; available: {}",
                self.names().join(", ")
            ))
        })
    }

    pub fn names(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_profiles_parse() {
        let p = Profiles::embedded();
        for n in ["document", "receipt", "photo"] {
            assert!(p.get(n).is_ok(), "{n}");
        }
        assert!(p.get("receipt").unwrap().deskew);
        assert!(p.get("nope").is_err());
    }

    #[test]
    fn custom_profile_with_defaults() {
        let p = Profiles::from_toml("[profiles.document]\n[profiles.x]\ndeskew = true\n").unwrap();
        assert!(p.get("x").unwrap().deskew);
        assert_eq!(p.get("x").unwrap().max_side, 3000);
    }
}
