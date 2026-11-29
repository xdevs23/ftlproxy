// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

// QEMU 11.1.2 qemu_config_foreach in util/qemu-config.c reads lines into 1024 bytes with a NUL; checked on 2026-11-23.
pub(crate) const CONFIG_LINE_LIMIT: usize = 1023;

// QEMU 11.1.2 get_opt_value in util/qemu-option.c reads ",," as one comma; checked on 2026-11-24.
const ESCAPED_COMMA: &[u8] = b",,";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QemuOption {
    key: &'static str,
    value: OsString,
}

impl QemuOption {
    pub(crate) fn new(key: &'static str, value: impl Into<OsString>) -> QemuOption {
        QemuOption {
            key,
            value: value.into(),
        }
    }

    pub(crate) fn value(&self) -> &OsStr {
        &self.value
    }

    pub(crate) fn config_line(&self) -> Result<String, UnfitConfigValue> {
        let value = (self.value.to_str()).ok_or(UnfitConfigValue::NotUnicode)?;
        if value.contains('"') {
            return Err(UnfitConfigValue::Quote);
        }
        if value.contains(char::is_control) {
            return Err(UnfitConfigValue::ControlCharacter);
        }
        let line = format!("  {} = \"{value}\"\n", self.key);
        match line.len() {
            line_length if line_length > CONFIG_LINE_LIMIT => {
                Err(UnfitConfigValue::TooLong { line_length })
            }
            _ => Ok(line),
        }
    }

    fn command_line_text(&self) -> Vec<u8> {
        let parts = self.value.as_bytes().split(|&byte| byte == b',');
        let value = parts.collect::<Vec<_>>().join(ESCAPED_COMMA);
        [self.key.as_bytes(), b"=", &value].concat()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnfitConfigValue {
    NotUnicode,
    Quote,
    ControlCharacter,
    TooLong { line_length: usize },
}

pub(crate) struct OptionGroup<'a> {
    pub name: &'static str,
    pub id: Option<&'a str>,
    pub options: Vec<QemuOption>,
}

impl OptionGroup<'_> {
    pub(crate) fn config_section(&self) -> Result<String, UnfitConfigValue> {
        let header = match self.id {
            Some(id) => format!("[{} \"{id}\"]\n", self.name),
            None => format!("[{}]\n", self.name),
        };
        (self.options.iter())
            .map(QemuOption::config_line)
            .try_fold(header, |section, line| Ok(section + &line?))
    }

    pub(crate) fn command_line_arguments(&self) -> [OsString; 2] {
        let id = self.id.map(|id| QemuOption::new("id", id));
        let options = (id.iter().chain(&self.options))
            .map(QemuOption::command_line_text)
            .collect::<Vec<_>>();
        [
            format!("-{}", self.name).into(),
            OsString::from_vec(options.join(&b',')),
        ]
    }
}

pub(crate) fn config_file(groups: &[OptionGroup<'_>]) -> Result<String, UnfitConfigValue> {
    let sections = (groups.iter())
        .map(OptionGroup::config_section)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(sections.join("\n"))
}
