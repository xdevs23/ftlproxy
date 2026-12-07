// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

use proc_macro2::{LexError, TokenStream};

use crate::layers::{Layer, Layers};
use crate::metadata::{Kind, Workspace};
use crate::unsafe_code::{self, MissingForbid};
use crate::vendor_names::{self, FoundIn, VendorMention};

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) struct SourceFile {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
}

impl SourceFile {
    pub(crate) fn tokens(&self) -> Result<TokenStream, Error> {
        self.text.parse().map_err(|source| Error::Lex {
            path: self.path.clone(),
            source,
        })
    }
}

pub(crate) const REGISTER_MODULE: &str = "src/register.rs";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MissingRegistration {
    pub(crate) listing_crate: String,
    pub(crate) crate_name: String,
    pub(crate) path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Findings {
    pub(crate) missing_forbids: Vec<MissingForbid>,
    pub(crate) vendor_mentions: Vec<VendorMention>,
    pub(crate) missing_directories: Vec<PathBuf>,
    pub(crate) missing_registrations: Vec<MissingRegistration>,
}

impl Findings {
    pub(crate) fn failed(&self) -> bool {
        !self.missing_forbids.is_empty()
            || !self.vendor_mentions.is_empty()
            || !self.missing_directories.is_empty()
            || !self.missing_registrations.is_empty()
    }
}

pub(crate) fn check(workspace: &Workspace, layers: &Layers) -> Result<Findings, Error> {
    let vendors = layers.vendors();
    let mut findings = Findings {
        missing_forbids: Vec::new(),
        vendor_mentions: Vec::new(),
        missing_directories: Vec::new(),
        missing_registrations: find_missing_registrations(workspace, layers)?,
    };
    for (name, member) in &workspace.crates {
        findings
            .missing_forbids
            .extend(unsafe_code::find_missing_forbids(
                name,
                &member.roots,
                &mut read_source,
            )?);
        if let Some(layer) = layers
            .layer_of(name)
            .filter(|layer| layer.names_no_vendor())
        {
            let files = read_rust_files(&member.directory)?;
            let found_in = FoundIn::Crate {
                name: name.clone(),
                layer,
            };
            findings
                .vendor_mentions
                .extend(vendor_names::find_mentions(&found_in, &files, &vendors));
        }
    }
    for directory in layers.directories_without_vendor() {
        let exists = directory.path.try_exists().map_err(|source| Error::Read {
            path: directory.path.clone(),
            source,
        })?;
        if exists {
            let files = read_files(&directory.path, |_| true)?;
            let found_in = FoundIn::Directory(directory.listed.clone());
            findings
                .vendor_mentions
                .extend(vendor_names::find_mentions(&found_in, &files, &vendors));
        } else {
            findings.missing_directories.push(directory.listed.clone());
        }
    }
    Ok(findings)
}

fn find_missing_registrations(
    workspace: &Workspace,
    layers: &Layers,
) -> Result<Vec<MissingRegistration>, Error> {
    let registered = workspace.edges.iter().filter(|edge| {
        layers
            .listing_crates()
            .any(|listing| listing == edge.dependent)
            && edge.kinds.contains(&Kind::Normal)
            && layers.layer_of(&edge.dependency) == Some(Layer::Vendor)
    });
    let mut missing = Vec::new();
    for edge in registered {
        let Some(member) = workspace.crates.get(&edge.dependency) else {
            continue;
        };
        let path = member.directory.join(REGISTER_MODULE);
        let exists = path.try_exists().map_err(|source| Error::Read {
            path: path.clone(),
            source,
        })?;
        if !exists {
            missing.push(MissingRegistration {
                listing_crate: edge.dependent.clone(),
                crate_name: edge.dependency.clone(),
                path,
            });
        }
    }
    Ok(missing)
}

fn read_source(path: &Path) -> Result<Option<String>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn read_rust_files(directory: &Path) -> Result<Vec<SourceFile>, Error> {
    read_files(directory, |path| {
        path.extension().is_some_and(|extension| extension == "rs")
    })
}

fn read_files(directory: &Path, keeps: impl Fn(&Path) -> bool) -> Result<Vec<SourceFile>, Error> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_owned()];
    while let Some(directory) = pending.pop() {
        let read_error = |source: io::Error| Error::Read {
            path: directory.clone(),
            source,
        };
        for entry in fs::read_dir(&directory).map_err(read_error)? {
            let entry = entry.map_err(read_error)?;
            let path = entry.path();
            if entry.file_type().map_err(read_error)?.is_dir() {
                pending.push(path);
            } else if keeps(&path) {
                let text = fs::read_to_string(&path).map_err(|source| Error::Read {
                    path: path.clone(),
                    source,
                })?;
                files.push(SourceFile { path, text });
            }
        }
    }
    files.sort_by(|first, second| first.path.cmp(&second.path));
    Ok(files)
}

#[derive(Debug)]
pub(crate) enum Error {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Lex {
        path: PathBuf,
        source: LexError,
    },
    NoModuleFile {
        declared_in: PathBuf,
        module: String,
    },
    PathAttribute {
        path: PathBuf,
        literal: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(
                formatter,
                "{} cannot be read: {source}. Run the check in a directory where the sources of \
                 the crates are readable.",
                path.display()
            ),
            Self::Lex { path, source } => write!(
                formatter,
                "{} is not Rust code that the check can read: {source}. Correct the file.",
                path.display()
            ),
            Self::NoModuleFile {
                declared_in,
                module,
            } => write!(
                formatter,
                "{} declares the module {module}, and no file has it. Add the file of the module, \
                 or remove the declaration.",
                declared_in.display()
            ),
            Self::PathAttribute { path, literal } => write!(
                formatter,
                "{} has a module with the path {literal}, which the check cannot read. Write the \
                 path as a string literal without escapes.",
                path.display()
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Lex { source, .. } => Some(source),
            Self::NoModuleFile { .. } | Self::PathAttribute { .. } => None,
        }
    }
}
