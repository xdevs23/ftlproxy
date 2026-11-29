// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Transport,
    Presented,
}

impl Value {
    pub const ALL: [Value; 2] = [Value::Transport, Value::Presented];

    #[must_use]
    pub fn placeholder(self) -> &'static str {
        match self {
            Value::Transport => "{transport}",
            Value::Presented => "{presented}",
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.placeholder())
    }
}

#[derive(Debug, Default)]
pub struct Values(BTreeMap<Value, String>);

impl Values {
    /// # Errors
    ///
    /// Fails when `found` differs from the value found before.
    pub fn record(&mut self, value: Value, found: String) -> Result<(), ValueChanged> {
        match self.0.get(&value) {
            Some(known) if *known != found => Err(ValueChanged {
                value,
                found,
                known: known.clone(),
            }),
            Some(_) => Ok(()),
            None => {
                let _none_for_a_new_value = self.0.insert(value, found);
                Ok(())
            }
        }
    }

    /// # Errors
    ///
    /// Fails for a placeholder of a value that no step found yet.
    pub fn fill(&self, text: &str, form: impl Fn(&str) -> String) -> Result<String, ValueNotFound> {
        let mut filled = text.to_owned();
        for value in Value::ALL {
            if !filled.contains(value.placeholder()) {
                continue;
            }
            let found = self.0.get(&value).ok_or(ValueNotFound(value))?;
            filled = filled.replace(value.placeholder(), &form(found));
        }
        Ok(filled)
    }

    /// # Errors
    ///
    /// Fails for a placeholder of a value that no step found yet.
    pub fn fill_text(&self, text: &str) -> Result<String, ValueNotFound> {
        self.fill(text, str::to_owned)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueChanged {
    pub value: Value,
    pub found: String,
    pub known: String,
}

impl fmt::Display for ValueChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ValueChanged {
            value,
            found,
            known,
        } = self;
        write!(f, "{value} is {found}, before {known}")
    }
}

impl Error for ValueChanged {}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueNotFound(pub Value);

impl fmt::Display for ValueNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no step found {} yet", self.0)
    }
}

impl Error for ValueNotFound {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_replaced_once_their_value_is_found() {
        let mut values = Values::default();
        let text = "/sys/bus/pci/devices/{transport}/virtio*";
        assert!(values.fill_text(text).is_err());
        assert_eq!(values.fill_text("${d##*/}"), Ok("${d##*/}".into()));
        values
            .record(Value::Transport, "0000:00:03.0".into())
            .unwrap();
        assert_eq!(
            values.fill_text(text),
            Ok("/sys/bus/pci/devices/0000:00:03.0/virtio*".into())
        );
        assert!(values.fill_text("{transport} {presented}").is_err());
        assert_eq!(
            values.fill("{transport}", |found| found.replace('.', r"\.")),
            Ok(r"0000:00:03\.0".into())
        );
    }

    #[test]
    fn a_value_found_again_must_be_the_same() {
        let mut values = Values::default();
        values
            .record(Value::Presented, "0001:00:00.0".into())
            .unwrap();
        values
            .record(Value::Presented, "0001:00:00.0".into())
            .unwrap();
        assert_eq!(
            values.record(Value::Presented, "0002:00:00.0".into()),
            Err(ValueChanged {
                value: Value::Presented,
                found: "0002:00:00.0".into(),
                known: "0001:00:00.0".into(),
            })
        );
        assert_eq!(values.fill_text("{presented}"), Ok("0001:00:00.0".into()));
    }
}
