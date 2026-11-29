// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::Path;
use std::str::FromStr;
use std::{fmt, fs, io};

use serde::{Serialize, Serializer};

/// # Errors
/// Fails when the attribute is unreadable or holds no 16-bit hexadecimal ID.
pub fn read_id(path: &Path) -> io::Result<u16> {
    let text = fs::read_to_string(path)?;
    let digits = text
        .trim_end()
        .strip_prefix("0x")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a PCI ID starts with 0x"))?;
    u16::from_str_radix(digits, 16)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciAddress {
    pub domain: u32,
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

impl fmt::Display for PciAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let PciAddress {
            domain,
            bus,
            device,
            function,
        } = self;
        write!(f, "{domain:04x}:{bus:02x}:{device:02x}.{function:x}")
    }
}

impl Serialize for PciAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl FromStr for PciAddress {
    type Err = InvalidPciAddress;

    fn from_str(text: &str) -> Result<PciAddress, InvalidPciAddress> {
        let invalid = || InvalidPciAddress(text.into());
        let part = |digits: &str, length: usize, limit: u32| {
            (digits.len() == length && digits.chars().all(|digit| digit.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(digits, 16).ok())
                .flatten()
                .filter(|&value| value <= limit)
                .ok_or_else(invalid)
        };
        let (domain, rest) = text.split_once(':').ok_or_else(invalid)?;
        let (bus, rest) = rest.split_once(':').ok_or_else(invalid)?;
        let (device, function) = rest.split_once('.').ok_or_else(invalid)?;
        Ok(PciAddress {
            domain: part(domain, 4, 0xffff)?,
            bus: part(bus, 2, 0xff)?,
            device: part(device, 2, 0x1f)?,
            function: part(function, 1, 0x7)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidPciAddress(String);

impl fmt::Display for InvalidPciAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` is not a PCI address of the form 0000:09:00.0",
            self.0
        )
    }
}

impl Error for InvalidPciAddress {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_read_and_written_in_the_form_of_sysfs() {
        let address: PciAddress = "0000:09:1f.7".parse().expect("an address");
        let expected = PciAddress {
            domain: 0,
            bus: 9,
            device: 0x1f,
            function: 7,
        };
        assert_eq!(address, expected);
        assert_eq!(address.to_string(), "0000:09:1f.7");
        assert_eq!(serde_json::to_value(address).unwrap(), "0000:09:1f.7");
        assert_eq!(
            "10DE:FF:00.0".parse::<PciAddress>().map(|a| a.bus),
            Ok(0xff)
        );
        for invalid in [
            "",
            "09:00.0",
            "0000:09:00",
            "0000:9:00.0",
            "0000:09:20.0",
            "0000:09:00.8",
            "0000:09:00.0.1",
            "000g:09:00.0",
            "+000:09:00.0",
        ] {
            assert_eq!(
                invalid.parse::<PciAddress>(),
                Err(InvalidPciAddress(invalid.into())),
                "{invalid}"
            );
        }
    }
}
