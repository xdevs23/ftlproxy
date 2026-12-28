// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod error;
mod manifest;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ftlproxy_out_dir::{OutDir, finish_build_script};
use quote::{format_ident, quote};

use error::RegistrationsUnwritten;
use manifest::{MANIFEST, Manifest, Workspace, path_exists};

pub use error::RegistrationsUnread;

pub const REGISTRATIONS_FILE: &str = "registrations.rs";

const REGISTER_MODULE: &str = "src/register.rs";

const SOURCE_DIRECTORY: &str = "src";

#[derive(Debug, PartialEq, Eq)]
pub struct Registrations {
    registered: Vec<String>,
    watched: Vec<PathBuf>,
}

impl Registrations {
    /// # Errors
    ///
    /// When a manifest cannot be read or parsed, when no directory above `crate_dir` is the root of
    /// a workspace, or when a dependency inherits an entry that the workspace does not have.
    pub fn discover(crate_dir: &Path) -> Result<Self, RegistrationsUnread> {
        let crate_manifest = crate_dir.join(MANIFEST);
        let dependencies = Manifest::read(&crate_manifest)?.dependencies;
        let workspace = Workspace::enclosing(crate_dir)?;
        let mut registered = Vec::new();
        let mut watched = vec![workspace.manifest.clone(), crate_manifest];
        for (name, dependency) in &dependencies {
            let Some(directory) = workspace.local_directory(name, dependency, crate_dir)? else {
                continue;
            };
            let register = directory.join(REGISTER_MODULE);
            if path_exists(&register)? {
                registered.push(name.clone());
                watched.push(register);
            } else {
                watched.push(directory.join(SOURCE_DIRECTORY));
            }
        }
        Ok(Self {
            registered,
            watched,
        })
    }

    #[must_use]
    pub fn watched(&self) -> &[PathBuf] {
        &self.watched
    }

    #[must_use]
    pub fn source(&self) -> String {
        let variants = variant_names(&self.registered)
            .into_iter()
            .map(|variant| format_ident!("{variant}"));
        let crates = (self.registered.iter()).map(|name| format_ident!("{}", crate_ident(name)));
        quote! { registrations! { #(#variants => #crates),* } }.to_string()
    }
}

#[must_use]
pub fn write_registrations(crate_dir: &Path) -> ExitCode {
    finish_build_script(write_registrations_into_out_dir(crate_dir))
}

fn write_registrations_into_out_dir(crate_dir: &Path) -> Result<(), RegistrationsUnwritten> {
    let registrations = Registrations::discover(crate_dir)?;
    for path in registrations.watched() {
        println!("cargo::rerun-if-changed={}", path.display());
    }
    let out_dir = OutDir::of_build_script()?;
    out_dir
        .write(REGISTRATIONS_FILE, registrations.source())
        .map(drop)?;
    Ok(())
}

fn crate_ident(name: &str) -> String {
    name.replace('-', "_")
}

/// The variants of the crates `names`: each name in upper camel case without the words that every
/// name has at its start or at its end, so that crates named after one scheme differ in the words
/// that tell them apart. Each variant keeps at least one word and starts with a letter, and a lone
/// name keeps all.
fn variant_names(names: &[String]) -> Vec<String> {
    let words: Vec<Vec<&str>> = (names.iter())
        .map(|name| name.split(['-', '_']).collect())
        .collect();
    let shortest = words.iter().map(Vec::len).min().unwrap_or(0);
    let most = if words.len() > 1 { shortest - 1 } else { 0 };
    let leading = (0..=shared_words(&words, most))
        .rev()
        .find(|&first| words.iter().all(|words| starts_with_letter(words[first])))
        .unwrap_or(0);
    let reversed: Vec<Vec<&str>> = (words.iter())
        .map(|words| words.iter().rev().copied().collect())
        .collect();
    let trailing = shared_words(&reversed, most - leading);
    (words.iter())
        .map(|words| upper_camel_case(&words[leading..words.len() - trailing]))
        .collect()
}

/// How many of the first `most` words every name of `names` shares.
fn shared_words(names: &[Vec<&str>], most: usize) -> usize {
    (0..most)
        .take_while(|&index| names.iter().all(|name| name[index] == names[0][index]))
        .count()
}

fn starts_with_letter(word: &str) -> bool {
    word.chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
}

fn upper_camel_case(words: &[&str]) -> String {
    words
        .iter()
        .flat_map(|word| {
            let mut characters = word.chars();
            characters
                .next()
                .map(|first| first.to_ascii_uppercase())
                .into_iter()
                .chain(characters)
        })
        .collect()
}

#[cfg(test)]
mod tests;
