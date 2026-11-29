# SPDX-License-Identifier: GPL-3.0-only

{ lib, root }:
let
  rootPrefix = "${toString root}/";
  isLocalState =
    path: type:
    let
      name = baseNameOf path;
    in
    lib.elem name [
      ".cache"
      ".local"
      ".git"
    ]
    || (type == "directory" && name == "target")
    || (type == "symlink" && lib.hasPrefix "result" name);
  directoriesContaining =
    fileName: directory:
    let
      entries = builtins.readDir directory;
      subdirectories = lib.filter (
        name: entries.${name} == "directory" && !isLocalState (directory + "/${name}") "directory"
      ) (lib.attrNames entries);
    in
    lib.optional (entries ? ${fileName}) (
      if toString directory == toString root then
        "."
      else
        lib.removePrefix rootPrefix (toString directory)
    )
    ++ lib.concatMap (name: directoriesContaining fileName (directory + "/${name}")) subdirectories;
in
{
  directoriesContaining = fileName: directoriesContaining fileName root;

  only =
    name: paths:
    builtins.path {
      path = root;
      inherit name;
      filter =
        path: type:
        let
          relative = lib.removePrefix rootPrefix (toString path);
          selected = lib.any (
            wanted:
            relative == wanted || lib.hasPrefix "${wanted}/" relative || lib.hasPrefix "${relative}/" wanted
          ) paths;
        in
        selected && !isLocalState path type;
    };
}
