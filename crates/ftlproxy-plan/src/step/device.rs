// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use ftlproxy_compute::pci;
use ftlproxy_wire::{VIRTIO_PCI_DEVICE, VIRTIO_PCI_VENDOR};
use rustix::net::netlink::{self, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketType};

use super::Evidence;
use crate::{Value, ValueChanged, Values};

pub(super) fn transport_device(values: &mut Values) -> (Evidence, Vec<DeviceFailure>) {
    match transport_functions() {
        Ok(functions) => {
            let failures = match functions.as_slice() {
                [function] => (values.record(Value::Transport, function.clone()).err())
                    .map(DeviceFailure::ValueChanged),
                [] => Some(DeviceFailure::NoTransportFunction),
                _ => Some(DeviceFailure::MoreThanOneTransportFunction),
            };
            (
                Evidence::TransportDevice { functions },
                failures.into_iter().collect(),
            )
        }
        Err(error) => (Evidence::None, vec![DeviceFailure::Functions(error)]),
    }
}

pub(super) fn presented_device(values: &mut Values) -> (Evidence, Vec<DeviceFailure>) {
    match presented_function() {
        Ok(function) => {
            let failures = (values.record(Value::Presented, function.clone()).err())
                .map(DeviceFailure::ValueChanged);
            (
                Evidence::PresentedDevice { function },
                failures.into_iter().collect(),
            )
        }
        Err(error) => (Evidence::None, vec![DeviceFailure::Functions(error)]),
    }
}

#[derive(Debug)]
pub(super) enum DeviceFailure {
    Functions(FunctionsError),
    NoTransportFunction,
    MoreThanOneTransportFunction,
    ValueChanged(ValueChanged),
}

impl fmt::Display for DeviceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceFailure::Functions(error) => error.fmt(f),
            DeviceFailure::NoTransportFunction => write!(
                f,
                "the search finds no PCI function that is {VIRTIO_PCI_VENDOR:04x}:{VIRTIO_PCI_DEVICE:04x}"
            ),
            DeviceFailure::MoreThanOneTransportFunction => {
                f.write_str("more than one PCI function is the transport device")
            }
            DeviceFailure::ValueChanged(error) => error.fmt(f),
        }
    }
}

impl Error for DeviceFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DeviceFailure::Functions(error) => error.source(),
            DeviceFailure::ValueChanged(error) => error.source(),
            DeviceFailure::NoTransportFunction | DeviceFailure::MoreThanOneTransportFunction => {
                None
            }
        }
    }
}

const PRESENTING_DRIVER: &str = "/sys/bus/pci/drivers/ftlproxy";
const EVENT_BUFFER_LEN: usize = 8 * 1024;
const KERNEL_EVENT_GROUP: u32 = 1;

fn events_were_lost(error: rustix::io::Errno) -> bool {
    error == rustix::io::Errno::NOBUFS
}

fn presented_function() -> Result<String, FunctionsError> {
    let events = rustix::net::socket(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        Some(netlink::KOBJECT_UEVENT),
    )
    .map_err(|error| FunctionsError::Events(error.into()))?;
    rustix::net::bind(&events, &SocketAddrNetlink::new(0, KERNEL_EVENT_GROUP))
        .map_err(|error| FunctionsError::Events(error.into()))?;
    let mut event = vec![0; EVENT_BUFFER_LEN];
    loop {
        match bound_functions()?.as_slice() {
            [] => {}
            [function] => return Ok(function.clone()),
            functions => return Err(FunctionsError::MoreThanOneBound(functions.to_vec())),
        }
        match rustix::net::recv(&events, &mut event, RecvFlags::empty()) {
            Ok(_) => {}
            Err(error) if events_were_lost(error) => {}
            Err(error) => return Err(FunctionsError::Events(error.into())),
        }
    }
}

fn bound_functions() -> Result<Vec<String>, FunctionsError> {
    let entries = match fs::read_dir(PRESENTING_DRIVER) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(FunctionsError::ReadDriver(error)),
    };
    let mut functions = Vec::new();
    for entry in entries {
        let entry = entry.map_err(FunctionsError::ReadDriver)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if Path::new(PCI_DEVICES).join(&name).exists() {
            functions.push(name);
        }
    }
    functions.sort();
    Ok(functions)
}

const PCI_DEVICES: &str = "/sys/bus/pci/devices";

fn transport_functions() -> Result<Vec<String>, FunctionsError> {
    let mut functions = Vec::new();
    for entry in fs::read_dir(PCI_DEVICES).map_err(FunctionsError::ReadDevices)? {
        let entry = entry.map_err(FunctionsError::ReadDevices)?;
        let function = entry.path();
        let id = |file| pci::read_id(&function.join(file)).map_err(FunctionsError::ReadDevices);
        if id("vendor")? == VIRTIO_PCI_VENDOR && id("device")? == VIRTIO_PCI_DEVICE {
            functions.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    functions.sort();
    Ok(functions)
}

#[derive(Debug)]
pub(super) enum FunctionsError {
    ReadDevices(io::Error),
    ReadDriver(io::Error),
    Events(io::Error),
    MoreThanOneBound(Vec<String>),
}

impl fmt::Display for FunctionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FunctionsError::ReadDevices(_) => write!(f, "{PCI_DEVICES} cannot be read"),
            FunctionsError::ReadDriver(_) => write!(f, "{PRESENTING_DRIVER} cannot be read"),
            FunctionsError::Events(_) => f.write_str("the events of the kernel cannot be read"),
            FunctionsError::MoreThanOneBound(functions) => {
                write!(
                    f,
                    "{PRESENTING_DRIVER} binds more than one function: {functions:?}"
                )
            }
        }
    }
}

impl Error for FunctionsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            FunctionsError::ReadDevices(error)
            | FunctionsError::ReadDriver(error)
            | FunctionsError::Events(error) => Some(error),
            FunctionsError::MoreThanOneBound(_) => None,
        }
    }
}
