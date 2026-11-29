// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::{io, mem};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::sources::{Error, SourceFile};

#[cfg(test)]
mod tests;

struct Scope {
    directory: PathBuf,
    module_directory: Option<String>,
    module_files: Presence,
}

impl Scope {
    fn of_mod_rs(file: &Path) -> Scope {
        Scope {
            directory: file.parent().map(Path::to_owned).unwrap_or_default(),
            module_directory: None,
            module_files: Presence::Required,
        }
    }

    fn modules(&self) -> PathBuf {
        match &self.module_directory {
            Some(module) => self.directory.join(module),
            None => self.directory.clone(),
        }
    }
}

#[derive(Default)]
enum ModulePath {
    #[default]
    Default,
    PerConfiguration(Vec<String>),
    Always(Vec<String>),
}

impl ModulePath {
    fn with_path(self, path: String) -> ModulePath {
        let mut paths = self.into_paths();
        paths.push(path);
        ModulePath::Always(paths)
    }

    fn with_cfg_attr_paths(self, added: Vec<String>) -> ModulePath {
        match self {
            ModulePath::Always(mut paths) => {
                paths.extend(added);
                ModulePath::Always(paths)
            }
            selection if added.is_empty() => selection,
            selection => {
                let mut paths = selection.into_paths();
                paths.extend(added);
                ModulePath::PerConfiguration(paths)
            }
        }
    }

    fn default_file(&self) -> Option<Presence> {
        match self {
            ModulePath::Default => Some(Presence::Required),
            ModulePath::PerConfiguration(_) => Some(Presence::MayBeMissing),
            ModulePath::Always(_) => None,
        }
    }

    fn into_paths(self) -> Vec<String> {
        match self {
            ModulePath::Default => Vec::new(),
            ModulePath::PerConfiguration(paths) | ModulePath::Always(paths) => paths,
        }
    }
}

#[derive(Clone, Copy)]
enum Presence {
    Required,
    MayBeMissing,
}

impl Presence {
    fn within(self, module_files: Presence) -> Presence {
        match module_files {
            Presence::Required => self,
            Presence::MayBeMissing => Presence::MayBeMissing,
        }
    }
}

struct ModuleFile {
    candidates: Vec<(PathBuf, Scope)>,
    presence: Presence,
}

struct ModuleItem {
    declared_in: PathBuf,
    name: String,
    files: Vec<ModuleFile>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Visit {
    file: PathBuf,
    modules: PathBuf,
}

impl Visit {
    fn new(file: &Path, scope: &Scope) -> Visit {
        Visit {
            file: file.to_owned(),
            modules: scope.modules(),
        }
    }
}

enum FirstCandidate {
    New(PathBuf, Scope, String),
    Visited,
}

pub(crate) fn read_module_tree(
    root: &Path,
    read: &mut impl FnMut(&Path) -> Result<Option<String>, Error>,
) -> Result<Vec<TokenStream>, Error> {
    let text = read(root)?.ok_or_else(|| Error::Read {
        path: root.to_owned(),
        source: io::ErrorKind::NotFound.into(),
    })?;
    let scope = Scope::of_mod_rs(root);
    let mut visited = BTreeSet::from([Visit::new(root, &scope)]);
    let mut pending = vec![(root.to_owned(), scope, text)];
    let mut files = Vec::new();
    while let Some((path, scope, text)) = pending.pop() {
        let file = SourceFile { path, text };
        let tokens = file.tokens()?;
        let mut items = Vec::new();
        find_module_items(&file.path, tokens.clone(), &scope, &mut items)?;
        for item in items {
            pending.extend(read_files(item, &mut visited, read)?);
        }
        files.push(tokens);
    }
    Ok(files)
}

fn read_files(
    item: ModuleItem,
    visited: &mut BTreeSet<Visit>,
    read: &mut impl FnMut(&Path) -> Result<Option<String>, Error>,
) -> Result<Vec<(PathBuf, Scope, String)>, Error> {
    let mut found = Vec::new();
    for file in item.files {
        match (read_first(file.candidates, visited, read)?, file.presence) {
            (Some(FirstCandidate::New(path, scope, text)), _) => found.push((path, scope, text)),
            (Some(FirstCandidate::Visited), _) | (None, Presence::MayBeMissing) => {}
            (None, Presence::Required) => {
                return Err(Error::NoModuleFile {
                    declared_in: item.declared_in,
                    module: item.name,
                });
            }
        }
    }
    Ok(found)
}

fn read_first(
    candidates: Vec<(PathBuf, Scope)>,
    visited: &mut BTreeSet<Visit>,
    read: &mut impl FnMut(&Path) -> Result<Option<String>, Error>,
) -> Result<Option<FirstCandidate>, Error> {
    for (path, scope) in candidates {
        let visit = Visit::new(&path, &scope);
        if visited.contains(&visit) {
            return Ok(Some(FirstCandidate::Visited));
        }
        if let Some(text) = read(&path)? {
            let _not_visited_before = visited.insert(visit);
            return Ok(Some(FirstCandidate::New(path, scope, text)));
        }
    }
    Ok(None)
}

fn find_module_items(
    file: &Path,
    tokens: TokenStream,
    scope: &Scope,
    found: &mut Vec<ModuleItem>,
) -> Result<(), Error> {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut module_path = ModulePath::default();
    let mut rest = trees.as_slice();
    loop {
        rest = match rest {
            [
                TokenTree::Punct(hash),
                TokenTree::Group(attribute),
                rest @ ..,
            ] if hash.as_char() == '#' && attribute.delimiter() == Delimiter::Bracket => {
                let attribute: Vec<TokenTree> = attribute.stream().into_iter().collect();
                module_path = match path_attribute(file, &attribute)? {
                    Some(path) => module_path.with_path(path),
                    None => module_path.with_cfg_attr_paths(cfg_attr_paths(file, &attribute)?),
                };
                rest
            }
            [
                TokenTree::Ident(word),
                TokenTree::Group(restriction),
                rest @ ..,
            ] if word == "pub" && restriction.delimiter() == Delimiter::Parenthesis => rest,
            [TokenTree::Ident(word), rest @ ..] if word == "pub" => rest,
            [
                TokenTree::Ident(word),
                TokenTree::Ident(name),
                TokenTree::Punct(end),
                rest @ ..,
            ] if word == "mod" && end.as_char() == ';' => {
                found.push(module_item(
                    file,
                    scope,
                    name.to_string(),
                    mem::take(&mut module_path),
                ));
                rest
            }
            [
                TokenTree::Ident(word),
                TokenTree::Ident(name),
                TokenTree::Group(body),
                rest @ ..,
            ] if word == "mod" && body.delimiter() == Delimiter::Brace => {
                let module_path = mem::take(&mut module_path);
                let default =
                    (module_path.default_file()).map(|presence| (name.to_string(), presence));
                let paths = (module_path.into_paths().into_iter())
                    .map(|path| (path, Presence::Required))
                    .chain(default);
                for (path, presence) in paths {
                    let inline = Scope {
                        directory: scope.modules().join(path),
                        module_directory: None,
                        module_files: presence.within(scope.module_files),
                    };
                    find_module_items(file, body.stream(), &inline, found)?;
                }
                rest
            }
            [_, rest @ ..] => {
                module_path = ModulePath::default();
                rest
            }
            [] => return Ok(()),
        };
    }
}

fn module_item(file: &Path, scope: &Scope, name: String, module_path: ModulePath) -> ModuleItem {
    let default_file = module_path.default_file();
    let mut files: Vec<ModuleFile> = (module_path.into_paths().into_iter())
        .map(|path| {
            let path = scope.directory.join(path);
            let scope_of_file = Scope::of_mod_rs(&path);
            ModuleFile {
                candidates: vec![(path, scope_of_file)],
                presence: scope.module_files,
            }
        })
        .collect();
    if let Some(presence) = default_file {
        let modules = scope.modules();
        let file_of_module = Scope {
            directory: modules.clone(),
            module_directory: Some(name.clone()),
            module_files: Presence::Required,
        };
        let mod_rs = Scope {
            directory: modules.join(&name),
            module_directory: None,
            module_files: Presence::Required,
        };
        files.push(ModuleFile {
            candidates: vec![
                (modules.join(format!("{name}.rs")), file_of_module),
                (modules.join(&name).join("mod.rs"), mod_rs),
            ],
            presence: presence.within(scope.module_files),
        });
    }
    ModuleItem {
        declared_in: file.to_owned(),
        name,
        files,
    }
}

fn path_attribute(file: &Path, attribute: &[TokenTree]) -> Result<Option<String>, Error> {
    match attribute {
        [
            TokenTree::Ident(name),
            TokenTree::Punct(equals),
            TokenTree::Literal(literal),
        ] if name == "path" && equals.as_char() == '=' => {
            read_path(file, literal.to_string()).map(Some)
        }
        _ => Ok(None),
    }
}

fn cfg_attr_paths(file: &Path, attribute: &[TokenTree]) -> Result<Vec<String>, Error> {
    match attribute {
        [TokenTree::Ident(name), TokenTree::Group(arguments)]
            if name == "cfg_attr" && arguments.delimiter() == Delimiter::Parenthesis =>
        {
            let arguments: Vec<TokenTree> = arguments.stream().into_iter().collect();
            let mut paths = Vec::new();
            for attribute in arguments.split(is_comma).skip(1) {
                match path_attribute(file, attribute)? {
                    Some(path) => paths.push(path),
                    None => paths.extend(cfg_attr_paths(file, attribute)?),
                }
            }
            Ok(paths)
        }
        _ => Ok(Vec::new()),
    }
}

fn is_comma(tree: &TokenTree) -> bool {
    matches!(tree, TokenTree::Punct(punct) if punct.as_char() == ',')
}

fn read_path(file: &Path, literal: String) -> Result<String, Error> {
    literal
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
        .filter(|path| !path.contains('\\'))
        .map(str::to_owned)
        .ok_or_else(|| Error::PathAttribute {
            path: file.to_owned(),
            literal,
        })
}
