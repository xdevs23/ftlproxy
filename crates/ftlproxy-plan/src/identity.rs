// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::str::FromStr;

use ftlproxy_wire::DeviceIdentity;
use serde::de::IntoDeserializer;
use serde::de::value::Error as NoField;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub vendor: u16,
    pub device: u16,
    pub revision: u8,
    pub class: u32,
    pub subsystem_vendor: u16,
    pub subsystem_device: u16,
    pub driver: String,
    pub driver_desc: String,
    pub driver_major: i32,
    pub driver_minor: i32,
    pub driver_patch: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityField {
    Vendor,
    Device,
    Revision,
    Class,
    SubsystemVendor,
    SubsystemDevice,
    Driver,
    DriverDesc,
    DriverMajor,
    DriverMinor,
    DriverPatch,
}

impl FromStr for IdentityField {
    type Err = NoField;

    fn from_str(name: &str) -> Result<Self, NoField> {
        IdentityField::deserialize(name.into_deserializer())
    }
}

impl fmt::Display for IdentityField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_json::to_value(self) {
            Ok(Value::String(name)) => f.write_str(&name),
            _ => Err(fmt::Error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field<'a> {
    Register(u32),
    Number(i32),
    Text(&'a str),
}

impl Identity {
    pub fn of(device: &DeviceIdentity<impl AsRef<[u8]>>) -> Identity {
        let header = &device.pci_config;
        let text = |bytes: &dyn AsRef<[u8]>| String::from_utf8_lossy(bytes.as_ref()).into_owned();
        Identity {
            vendor: header.vendor(),
            device: header.device(),
            revision: header.revision(),
            class: header.class(),
            subsystem_vendor: header.subsystem_vendor(),
            subsystem_device: header.subsystem(),
            driver: text(&device.drm.name),
            driver_desc: text(&device.drm.desc),
            driver_major: device.drm.major,
            driver_minor: device.drm.minor,
            driver_patch: device.drm.patch,
        }
    }

    #[must_use]
    pub fn get(&self, field: IdentityField) -> Field<'_> {
        match field {
            IdentityField::Vendor => Field::Register(self.vendor.into()),
            IdentityField::Device => Field::Register(self.device.into()),
            IdentityField::Revision => Field::Register(self.revision.into()),
            IdentityField::Class => Field::Register(self.class),
            IdentityField::SubsystemVendor => Field::Register(self.subsystem_vendor.into()),
            IdentityField::SubsystemDevice => Field::Register(self.subsystem_device.into()),
            IdentityField::Driver => Field::Text(&self.driver),
            IdentityField::DriverDesc => Field::Text(&self.driver_desc),
            IdentityField::DriverMajor => Field::Number(self.driver_major),
            IdentityField::DriverMinor => Field::Number(self.driver_minor),
            IdentityField::DriverPatch => Field::Number(self.driver_patch),
        }
    }
}

impl Field<'_> {
    #[must_use]
    pub fn shown_as(self, text: &str) -> bool {
        match self {
            Field::Register(value) => {
                let digits = text.strip_prefix("0x").unwrap_or(text);
                u32::from_str_radix(digits, 16) == Ok(value)
            }
            Field::Number(value) => text.parse() == Ok(value),
            Field::Text(value) => text == value,
        }
    }

    #[must_use]
    pub fn in_json(self, json: &Value) -> bool {
        match (self, json) {
            (Field::Register(value), Value::Number(number)) => {
                number.as_u64() == Some(value.into())
            }
            (Field::Number(value), Value::Number(number)) => number.as_i64() == Some(value.into()),
            (Field::Register(_) | Field::Text(_), Value::String(text)) => self.shown_as(text),
            _ => false,
        }
    }
}

impl fmt::Display for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Field::Register(value) => write!(f, "{value:#x}"),
            Field::Number(value) => write!(f, "{value}"),
            Field::Text(value) => write!(f, "{value:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_wire::{CharacterMinors, DrmVersion, PCI_CONFIG_HEADER_LEN, PciConfigHeader};
    use serde_json::json;

    use super::*;

    fn sample_device() -> Identity {
        let mut header = [0; PCI_CONFIG_HEADER_LEN];
        header[..12].copy_from_slice(&[0x34, 0x12, 0xcd, 0xab, 0, 0, 0, 0, 0, 0, 0, 3]);
        header[44..48].copy_from_slice(&[0x34, 0x12, 0x00, 0x11]);
        Identity::of(&DeviceIdentity {
            pci_config: PciConfigHeader(header),
            drm: DrmVersion {
                major: 1,
                minor: 1,
                patch: 0,
                name: &b"stub"[..],
                date: b"0",
                desc: b"Stub Graphics",
            },
            character_minors: CharacterMinors::new(&b""[..]).unwrap(),
        })
    }

    #[test]
    fn an_identity_has_the_fields_of_the_device() {
        let identity = sample_device();
        assert_eq!(
            (identity.vendor, identity.device, identity.class),
            (0x1234, 0xabcd, 0x03_00_00)
        );
        assert_eq!(identity.subsystem_device, 0x1100);
        assert_eq!(identity.get(IdentityField::Driver), Field::Text("stub"));
        assert_eq!(identity.get(IdentityField::DriverMinor), Field::Number(1));
    }

    #[test]
    fn a_field_is_named_as_its_member() {
        assert_eq!(
            "subsystem_vendor".parse(),
            Ok(IdentityField::SubsystemVendor)
        );
        assert!("date".parse::<IdentityField>().is_err());
        assert_eq!(IdentityField::DriverDesc.to_string(), "driver_desc");
    }

    #[test]
    fn registers_show_in_hex_and_versions_in_decimal() {
        let identity = sample_device();
        let vendor = identity.get(IdentityField::Vendor);
        for shown in ["1234", "0x1234"] {
            assert!(vendor.shown_as(shown), "{shown}");
        }
        assert!(!vendor.shown_as("4660"));
        assert!(identity.get(IdentityField::Revision).shown_as("00"));
        assert!(identity.get(IdentityField::Class).shown_as("0x030000"));
        let major = identity.get(IdentityField::DriverMajor);
        assert!(major.shown_as("1") && !major.shown_as("0x1"));
    }

    #[test]
    fn json_shows_registers_as_numbers_or_text() {
        let identity = sample_device();
        let vendor = identity.get(IdentityField::Vendor);
        assert!(vendor.in_json(&json!(0x1234)) && vendor.in_json(&json!("1234")));
        assert!(!vendor.in_json(&json!(0x1235)));
        let major = identity.get(IdentityField::DriverMajor);
        assert!(major.in_json(&json!(1)) && !major.in_json(&json!("1")));
        let driver = identity.get(IdentityField::Driver);
        assert!(driver.in_json(&json!("stub")) && !driver.in_json(&json!(1)));
    }
}
