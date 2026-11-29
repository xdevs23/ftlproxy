// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::num::ParseIntError;
use std::path::{Path, PathBuf};

use ftlproxy_causes::NextStep;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PciIds {
    pub vendor: u32,
    pub device: u32,
}

/// # Errors
///
/// Fails unless exactly one render node is open, and when its IDs cannot be read from sysfs.
pub fn open_render_node_ids() -> Result<PciIds, RenderNodeError> {
    let node = the_render_node(&open_files()?)?;
    let device = Path::new("/sys/class/drm").join(node).join("device");
    Ok(PciIds {
        vendor: read_id(&device.join("vendor"))?,
        device: read_id(&device.join("device"))?,
    })
}

fn open_files() -> Result<Vec<PathBuf>, RenderNodeError> {
    let mut files = Vec::new();
    for entry in fs::read_dir("/proc/self/fd").map_err(RenderNodeError::OpenFiles)? {
        let entry = entry.map_err(RenderNodeError::OpenFiles)?;
        match fs::read_link(entry.path()) {
            Ok(file) => files.push(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(RenderNodeError::OpenFiles(error)),
        }
    }
    Ok(files)
}

fn the_render_node(files: &[PathBuf]) -> Result<String, RenderNodeError> {
    let mut nodes: Vec<String> = (files.iter())
        .filter_map(|file| render_node_name(file.as_path()))
        .map(str::to_owned)
        .collect();
    nodes.sort();
    nodes.dedup();
    match <[String; 1]>::try_from(nodes) {
        Ok([node]) => Ok(node),
        Err(nodes) if nodes.is_empty() => Err(RenderNodeError::NoRenderNode),
        Err(nodes) => Err(RenderNodeError::SeveralRenderNodes(nodes)),
    }
}

fn render_node_name(file: &Path) -> Option<&str> {
    let name = file.file_name()?.to_str()?;
    (file.parent() == Some(Path::new("/dev/dri")) && name.starts_with("renderD")).then_some(name)
}

fn read_id(path: &Path) -> Result<u32, RenderNodeError> {
    let text = fs::read_to_string(path)
        .map_err(|error| RenderNodeError::ReadId(path.to_owned(), error))?;
    parse_id(&text).map_err(|error| RenderNodeError::ParseId(path.to_owned(), error))
}

fn parse_id(text: &str) -> Result<u32, ParseIntError> {
    let text = text.trim();
    u32::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16)
}

#[derive(Debug)]
pub enum RenderNodeError {
    OpenFiles(io::Error),
    NoRenderNode,
    SeveralRenderNodes(Vec<String>),
    ReadId(PathBuf, io::Error),
    ParseId(PathBuf, ParseIntError),
}

impl fmt::Display for RenderNodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderNodeError::OpenFiles(_) => write!(f, "cannot list the open files"),
            RenderNodeError::NoRenderNode => write!(f, "the process has not opened a render node"),
            RenderNodeError::SeveralRenderNodes(nodes) => {
                write!(f, "several render nodes are open: {}", nodes.join(", "))
            }
            RenderNodeError::ReadId(path, _) => write!(f, "cannot read {}", path.display()),
            RenderNodeError::ParseId(path, _) => {
                write!(f, "{} does not contain an ID", path.display())
            }
        }
    }
}

impl Error for RenderNodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RenderNodeError::OpenFiles(error) | RenderNodeError::ReadId(_, error) => Some(error),
            RenderNodeError::ParseId(_, error) => Some(error),
            RenderNodeError::NoRenderNode | RenderNodeError::SeveralRenderNodes(_) => None,
        }
    }
}

impl NextStep for RenderNodeError {
    fn next_step(&self) -> &'static str {
        match self {
            RenderNodeError::OpenFiles(_) => "check that /proc is mounted",
            RenderNodeError::NoRenderNode | RenderNodeError::SeveralRenderNodes(_) => {
                "check that EGL renders through exactly one render node in /dev/dri"
            }
            RenderNodeError::ReadId(..) | RenderNodeError::ParseId(..) => {
                "check that /sys is mounted and the render node belongs to a PCI device"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn the_render_node_is_the_one_render_node_among_the_open_files() {
        let files = paths(&[
            "/dev/null",
            "/dev/dri/renderD128",
            "/dev/dri/card0",
            "/dev/dri/renderD128",
        ]);
        assert_eq!(the_render_node(&files).unwrap(), "renderD128");
        assert!(matches!(
            the_render_node(&paths(&["/dev/dri/card0", "/tmp/renderD128"])),
            Err(RenderNodeError::NoRenderNode)
        ));
        assert!(matches!(
            the_render_node(&paths(&["/dev/dri/renderD128", "/dev/dri/renderD129"])),
            Err(RenderNodeError::SeveralRenderNodes(nodes)) if nodes.len() == 2
        ));
    }

    #[test]
    fn an_id_is_read_in_hexadecimal() {
        assert_eq!(parse_id("0x8086\n"), Ok(0x8086));
        assert_eq!(parse_id("e20b"), Ok(0xe20b));
        assert!(parse_id("").is_err());
    }
}
