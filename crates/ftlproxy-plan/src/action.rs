// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::CStr;
use std::fmt;
use std::path::PathBuf;

use ftlproxy_uapi::Ioctl;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{IdentityField, Pattern};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Run(Run),
    Syncobj(PathBuf),
    DrmIoctls(DrmIoctls),
    TransportDevice,
    PresentedDevice,
    ReleaseHello,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub command: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "variables"
    )]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub status: i32,
    #[serde(default)]
    pub stdout: Vec<Pattern>,
    #[serde(default)]
    pub stderr: Vec<Pattern>,
    #[serde(default)]
    pub json: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub json_matches: BTreeMap<String, Pattern>,
    #[serde(default)]
    pub identity: BTreeMap<String, IdentityField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub json_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_file: Option<PathBuf>,
}

fn variables<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    let variables = BTreeMap::<String, String>::deserialize(deserializer)?;
    let invalid = (variables.iter()).find(|(name, value)| {
        name.is_empty() || name.contains(['=', '\0']) || value.contains('\0')
    });
    match invalid {
        Some((name, _)) => Err(D::Error::custom(format!(
            "the environment variable {name:?} has an empty name, or a name with `=`, or a NUL \
             character"
        ))),
        None => Ok(variables),
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DrmIoctls {
    pub node: PathBuf,
    pub errno: i32,
    pub driver: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "distinct_commands"
    )]
    pub commands: Option<Vec<IoctlCommand>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DriverIoctlsError {
    UnknownDriver(String),
    EmptyTable(String),
    NameNotUtf8(&'static CStr),
}

impl fmt::Display for DriverIoctlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DriverIoctlsError::UnknownDriver(driver) => write!(
                f,
                "the program does not have a table of the ioctls of the DRM driver {driver:?}. Set \
                 `driver` to a DRM driver that a vendor of the program supports"
            ),
            DriverIoctlsError::EmptyTable(driver) => write!(
                f,
                "the table of the ioctls of the DRM driver {driver:?} is empty. Add the ioctls of \
                 the driver to the table in the vendor crate of the driver"
            ),
            DriverIoctlsError::NameNotUtf8(name) => {
                write!(f, "the name of the ioctl {name:?} is not UTF-8")
            }
        }
    }
}

impl Error for DriverIoctlsError {}

impl DrmIoctls {
    pub(crate) fn fill_commands(
        &mut self,
        table: impl Fn(&str) -> Option<&'static [Option<Ioctl>]>,
    ) -> Result<(), DriverIoctlsError> {
        let unknown = || DriverIoctlsError::UnknownDriver(self.driver.clone());
        let ioctls = table(&self.driver).ok_or_else(unknown)?;
        let commands: Vec<_> = ioctls
            .iter()
            .flatten()
            .map(|ioctl| {
                let name = ioctl.name.to_str();
                let name = name.map_err(|_| DriverIoctlsError::NameNotUtf8(ioctl.name))?;
                Ok(IoctlCommand {
                    name: name.to_owned(),
                    cmd: ioctl.cmd,
                })
            })
            .collect::<Result<_, _>>()?;
        if commands.is_empty() {
            return Err(DriverIoctlsError::EmptyTable(self.driver.clone()));
        }
        self.commands = Some(commands);
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IoctlCommand {
    pub name: String,
    pub cmd: u32,
}

fn distinct_commands<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<IoctlCommand>>, D::Error> {
    let commands = Vec::<IoctlCommand>::deserialize(deserializer)?;
    if commands.is_empty() {
        return Err(D::Error::custom(
            "the list of commands of a drm_ioctls action is empty",
        ));
    }
    let mut names = BTreeSet::new();
    match commands.iter().find(|command| !names.insert(&command.name)) {
        Some(twice) => Err(D::Error::custom(format!(
            "a drm_ioctls action lists the command {:?} twice",
            twice.name
        ))),
        None => Ok(Some(commands)),
    }
}

#[cfg(test)]
mod tests {
    use crate::{Plan, Value, Values};

    use super::*;

    #[test]
    fn plan_parses_each_action() {
        let plan = Plan::parse(
            r#"
            [[step]]
            name = "run"
            hold_open = ["/dev/null"]
            action.run = { command = ["true"], json = { "/a" = 1 } }

            [[step]]
            name = "syncobj"
            action.syncobj = "/dev/dri/renderD128"
            exists = ["/dev"]

            [[step]]
            name = "ioctls"
            action.drm_ioctls = { node = "/dev/dri/renderD128", errno = 22, driver = "made_up" }

            [[step]]
            name = "transport"
            action = "transport_device"
            "#,
        )
        .unwrap();
        assert_eq!(plan.steps.len(), 4);
        let Action::Run(run) = &plan.steps[0].action else {
            panic!("the first step runs a command");
        };
        assert_eq!(run.status, 0);
        assert_eq!(run.json["/a"], 1);
        assert!(matches!(plan.steps[1].action, Action::Syncobj(_)));
        let Action::DrmIoctls(drm) = &plan.steps[2].action else {
            panic!("the third step issues ioctls");
        };
        assert_eq!((drm.errno, drm.driver.as_str()), (22, "made_up"));
        assert!(drm.commands.is_none(), "nothing filled them in");
        assert!(matches!(plan.steps[3].action, Action::TransportDevice));
    }

    #[test]
    fn a_command_has_its_environment() {
        let text = r#"
            parameters = { level = "integer" }

            [[step]]
            name = "render"
            [step.action.run]
            command = ["render"]
            env = { DEVICE = "{presented}", LEVEL = "{level}" }
            "#;
        let plan = Plan::parse_with(text, &["level=2".parse().unwrap()]).unwrap();
        let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
        let mut values = Values::default();
        values
            .record(Value::Presented, "0001:00:00.0".into())
            .unwrap();
        let filled = written.steps[0].fill(&values).unwrap();
        let Action::Run(run) = &filled.action else {
            panic!("the step runs a command");
        };
        let env: Vec<(&str, &str)> = (run.env.iter())
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(env, [("DEVICE", "0001:00:00.0"), ("LEVEL", "2")]);
        let bare = Plan::parse("[[step]]\nname = \"s\"\naction.run = { command = [\"x\"] }\n");
        let toml = bare.unwrap().to_toml().unwrap();
        assert!(!toml.contains("env"), "{toml}");
    }

    #[test]
    fn a_command_refuses_an_environment_it_cannot_have() {
        let step = |run: &str| format!("[[step]]\nname = \"s\"\naction.run = {run}\n");
        assert!(Plan::parse(&step(r#"{ command = ["x"], env = { A_1 = "" } }"#)).is_ok());
        for refused in [
            r#"{ command = ["x"], env = { "" = "a" } }"#,
            r#"{ command = ["x"], env = { "A=B" = "a" } }"#,
            r#"{ command = ["x"], env = { "A\u0000" = "a" } }"#,
            r#"{ command = ["x"], env = { A = "a\u0000" } }"#,
            r#"{ command = ["x"], env = { A = 1 } }"#,
        ] {
            assert!(Plan::parse(&step(refused)).is_err(), "{refused}");
        }
    }

    const MADE_UP: [Option<Ioctl>; 3] = [
        Some(Ioctl::new(0xc020_6443, c"MADE_UP_SECOND")),
        None,
        Some(Ioctl::new(0xc028_6440, c"MADE_UP_FIRST")),
    ];

    fn table(driver: &str) -> Option<&'static [Option<Ioctl>]> {
        (driver == "made_up").then_some(&MADE_UP[..])
    }

    #[test]
    fn the_ioctls_of_a_driver_survive_toml_and_filling_in_the_order_of_its_table() {
        let mut plan = Plan::parse(
            r#"
            [[step]]
            name = "ioctls"
            action.drm_ioctls = { node = "/dev/dri/{presented}", errno = 22, driver = "made_up" }
            "#,
        )
        .unwrap();
        plan.fill_driver_ioctls(table).unwrap();
        let mut values = Values::default();
        values
            .record(Value::Presented, "0001:00:00.0".into())
            .unwrap();
        let written = Plan::parse(&plan.to_toml().unwrap()).unwrap();
        let filled = written.steps[0].fill(&values).unwrap();
        let Action::DrmIoctls(drm) = &filled.action else {
            panic!("the step issues ioctls");
        };
        assert_eq!(drm.node, PathBuf::from("/dev/dri/0001:00:00.0"));
        let commands = drm.commands.as_deref().unwrap();
        let names: Vec<_> = commands.iter().map(|command| &*command.name).collect();
        assert_eq!(names, ["MADE_UP_SECOND", "MADE_UP_FIRST"]);
        assert_eq!(commands[0].cmd, 0xc020_6443);
    }

    #[test]
    fn a_driver_without_a_table_fills_in_no_ioctls() {
        let mut plan = Plan::parse(
            "[[step]]\nname = \"s\"\n\
             action.drm_ioctls = { node = \"/dev/null\", errno = 22, driver = \"other\" }\n",
        )
        .unwrap();
        assert_eq!(
            plan.fill_driver_ioctls(table),
            Err(DriverIoctlsError::UnknownDriver("other".into()))
        );
    }

    #[test]
    fn an_action_refuses_ioctls_it_cannot_issue_or_judge() {
        let step = |commands: &str| {
            format!(
                "[[step]]\nname = \"s\"\naction.drm_ioctls = \
                 {{ node = \"/dev/null\", errno = 22, driver = \"d\", commands = {commands} }}\n"
            )
        };
        assert!(Plan::parse(&step(r#"[{ name = "A", cmd = 1 }]"#)).is_ok());
        for refused in [
            "[]",
            r#"[{ name = "A", cmd = 1 }, { name = "A", cmd = 2 }]"#,
            r#"[{ name = "A" }]"#,
            r"[{ cmd = 1 }]",
            r#"[{ name = "A", cmd = -1 }]"#,
            r#"[{ name = "A", cmd = 0x1_0000_0000 }]"#,
            r#"[{ name = "A", cmd = 1, nr = 1 }]"#,
            r#"["A"]"#,
        ] {
            assert!(Plan::parse(&step(refused)).is_err(), "{refused}");
        }
        let without =
            "[[step]]\nname = \"s\"\naction.drm_ioctls = { node = \"/dev/null\", errno = 22 }\n";
        assert!(Plan::parse(without).is_err(), "no driver");
    }
}
