// SPDX-License-Identifier: GPL-3.0-only

pub(crate) const OPEN_FILES_LIMIT: &str = "check the limit of open files of the harness, ulimit -n";
pub(crate) const TEMPORARY_DIR_WRITABLE: &str =
    "check that the temporary directory, TMPDIR or /tmp, is writable";
pub(crate) const NAMED_DIR_WRITABLE: &str =
    "check that the directory that the error names is writable";
pub(crate) const SOCKET_PATH_SHORTER: &str =
    "start the harness where the directory that the error names has a shorter path";
pub(crate) const SOCKET_PATH_PLAIN: &str = "start the harness where the directory that the error names has a UTF-8 path without quotes or control characters";
pub(crate) const SOCKET_BINDABLE: &str =
    "check that the directory of the socket that the error names is writable";
pub(crate) const RUN_DIR_WRITABLE: &str =
    "check that the run directory is writable and has space left";
pub(crate) const FILE_DIR_WRITABLE: &str =
    "check that the directory of the file is writable and has space left";
