// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::ffi::OsStr;

use ftlproxy_plan::Argument;
use serde::Deserialize;

use crate::qemu::MemoryMib;
use crate::run::GuestSettings;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    closure: Option<String>,
    memory: Option<MemoryMib>,
    cpus: Option<u32>,
    params: Option<BTreeMap<String, String>>,
}

impl Changes {
    fn apply_to(&self, batch: &GuestSettings) -> GuestSettings {
        let arguments = (self.params.as_ref()).map(|params| {
            (params.iter())
                .map(|(name, value)| Argument {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect()
        });
        GuestSettings {
            closure: (self.closure.clone()).unwrap_or_else(|| batch.closure.clone()),
            memory: self.memory.unwrap_or(batch.memory),
            cpus: self.cpus.unwrap_or(batch.cpus),
            arguments: arguments.unwrap_or_else(|| batch.arguments.clone()),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(transparent)]
pub(super) struct PlanSettings(BTreeMap<String, Changes>);

impl PlanSettings {
    pub(super) fn of(&self, plan: &OsStr, batch: &GuestSettings) -> GuestSettings {
        match plan.to_str().and_then(|name| self.0.get(name)) {
            Some(changes) => changes.apply_to(batch),
            None => batch.clone(),
        }
    }

    pub(super) fn plans(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch() -> GuestSettings {
        GuestSettings {
            closure: "base".into(),
            memory: MemoryMib(2048),
            cpus: 4,
            arguments: vec!["seed=1".parse().unwrap()],
        }
    }

    #[test]
    fn a_plan_has_the_settings_of_the_batch_apart_from_those_its_table_changes() {
        let settings: PlanSettings = toml::from_str(
            r#"
            ["blender.toml"]
            closure = "blender"
            memory = 8192
            params = { width = "320", blend = "shapes.blend" }

            ["vulkan.toml"]
            cpus = 2
            params = {}
            "#,
        )
        .unwrap();
        assert_eq!(
            settings.of(OsStr::new("blender.toml"), &batch()),
            GuestSettings {
                closure: "blender".into(),
                memory: MemoryMib(8192),
                arguments: vec![
                    "blend=shapes.blend".parse().unwrap(),
                    "width=320".parse().unwrap(),
                ],
                ..batch()
            }
        );
        assert_eq!(
            settings.of(OsStr::new("vulkan.toml"), &batch()),
            GuestSettings {
                cpus: 2,
                arguments: Vec::new(),
                ..batch()
            }
        );
        assert_eq!(settings.of(OsStr::new("exec.toml"), &batch()), batch());
        assert_eq!(
            settings.plans().collect::<Vec<_>>(),
            ["blender.toml", "vulkan.toml"]
        );
    }

    #[test]
    fn a_settings_file_with_a_plan_or_a_parameter_twice_or_an_unknown_setting_is_invalid() {
        for text in [
            "[\"a.toml\"]\ncpus = 2\n\n[\"a.toml\"]\nmemory = 4096\n",
            "[\"a.toml\"]\nparams = { width = \"1\", width = \"2\" }\n",
            "[\"a.toml\"]\nmemory_mib = 4096\n",
            "[\"a.toml\"]\nmemory = \"4096\"\n",
            "memory = 4096\n",
        ] {
            assert!(toml::from_str::<PlanSettings>(text).is_err(), "{text}");
        }
    }
}
