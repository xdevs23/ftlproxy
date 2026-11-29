// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use ftlproxy_guest_shares::SHARES;
use rustix::mount::{MountFlags, mount};
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};
use rustix::system::{RebootCommand, finit_module, reboot};

struct Mount {
    source: &'static str,
    target: &'static str,
    fs: &'static str,
    flags: MountFlags,
    data: Option<&'static CStr>,
}

impl Mount {
    const fn new(source: &'static str, target: &'static str, fs: &'static str) -> Mount {
        Mount {
            source,
            target,
            fs,
            flags: MountFlags::empty(),
            data: None,
        }
    }

    fn mount(&self) -> io::Result<()> {
        mount(self.source, self.target, self.fs, self.flags, self.data)
            .map_err(|error| context(&format!("mount {}", self.target), &error.into()))
    }
}

const KERNEL: [Mount; 3] = [
    Mount::new("proc", "/proc", "proc"),
    Mount::new("sysfs", "/sys", "sysfs"),
    Mount::new("tmpfs", "/run", "tmpfs"),
];

const SHARED_MEMORY: Mount = Mount {
    flags: MountFlags::NOSUID.union(MountFlags::NODEV),
    data: Some(c"mode=1777"),
    ..Mount::new("tmpfs", "/dev/shm", "tmpfs")
};

const RUNTIME_DIR: &str = "/run/user/0";

fn devices() -> [Mount; 3] {
    let shares = &SHARES;
    [
        Mount {
            flags: MountFlags::RDONLY,
            ..Mount::new(shares.store_disk, "/nix/store", "erofs")
        },
        Mount {
            flags: MountFlags::RDONLY,
            data: Some(c"trans=virtio,version=9p2000.L"),
            ..Mount::new(shares.input.tag, shares.input.mount_point, "9p")
        },
        Mount {
            data: Some(c"trans=virtio,version=9p2000.L"),
            ..Mount::new(shares.output.tag, shares.output.mount_point, "9p")
        },
    ]
}

const MODULES: &str = "/modules";

fn main() {
    if let Err(error) = boot() {
        eprintln!("ftlproxy-init: {error}");
        if let Err(error) = SHARES.write_kernel_log(Path::new("/bin/dmesg")) {
            eprintln!("ftlproxy-init: {error}");
        }
    }
    rustix::fs::sync();
    if let Err(error) = reboot(RebootCommand::PowerOff) {
        eprintln!("ftlproxy-init: power off: {error}");
    }
}

fn boot() -> io::Result<()> {
    Mount::new("devtmpfs", "/dev", "devtmpfs").mount()?;
    let console = File::options()
        .read(true)
        .write(true)
        .open("/dev/console")?;
    dup2_stdin(&console)?;
    dup2_stdout(&console)?;
    dup2_stderr(&console)?;
    for mount in &KERNEL {
        mount.mount()?;
    }
    fs::create_dir(SHARED_MEMORY.target).map_err(|error| context(SHARED_MEMORY.target, &error))?;
    SHARED_MEMORY.mount()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(RUNTIME_DIR)
        .map_err(|error| context(RUNTIME_DIR, &error))?;
    let mut modules: Vec<PathBuf> = fs::read_dir(MODULES)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<_>>()?;
    modules.sort();
    for module in &modules {
        load(module)?;
    }
    for mount in &devices() {
        mount.mount()?;
    }

    let profile = PathBuf::from(
        std::env::var_os("ftlproxy_profile")
            .ok_or_else(|| io::Error::other("the kernel argument ftlproxy_profile is missing"))?,
    );
    link_udev_rules_into_etc(&profile)?;
    let mut environment =
        programs_environment(&profile, std::env::var_os("ftlproxy_copying").is_some())?;
    environment.extend([("XDG_RUNTIME_DIR".into(), RUNTIME_DIR.into())]);
    let profiled = |program: &Path| {
        let mut command = Command::new(program);
        let _same_command = command.envs(&environment);
        command
    };
    let udevadm = profile.join("bin/udevadm");
    run(profiled(&profile.join("lib/systemd/systemd-udevd")).arg("--daemon"))?;
    run(profiled(&udevadm).args(["trigger", "--action=add"]))?;
    run(profiled(&udevadm).arg("settle"))?;
    load(&SHARES.module())?;
    run(profiled(&udevadm).arg("settle"))?;
    run(&mut profiled(&profile.join("bin/ftlproxy-plan")))
}

fn link_udev_rules_into_etc(profile: &Path) -> io::Result<()> {
    fs::create_dir_all("/etc/udev")?;
    symlink(profile.join("lib/udev/rules.d"), "/etc/udev/rules.d")
}

fn programs_environment(profile: &Path, copying: bool) -> io::Result<BTreeMap<String, String>> {
    let directory = profile.join("etc/ftlproxy");
    let mut environment = read_environment(&directory.join("environment.json"))?;
    if copying {
        environment.extend(read_environment(
            &directory.join("environment-copying.json"),
        )?);
    }
    Ok(environment)
}

fn read_environment(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let text = fs::read(path).map_err(|error| context(&path.display().to_string(), &error))?;
    serde_json::from_slice(&text)
        .map_err(|error| context(&path.display().to_string(), &io::Error::other(error)))
}

fn load(path: &Path) -> io::Result<()> {
    let file = File::open(path).map_err(|error| context(&path.display().to_string(), &error))?;
    finit_module(&file, c"", 0)
        .map_err(|error| context(&format!("load {}", path.display()), &error.into()))
}

fn run(command: &mut Command) -> io::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|error| context(&program, &error))?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} ended with {status}")))
    }
}

fn context(what: &str, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> tempfile::TempDir {
        let profile = tempfile::tempdir().unwrap();
        let directory = profile.path().join("etc/ftlproxy");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("environment.json"),
            r#"{"SHARED": "base", "BASE": "1"}"#,
        )
        .unwrap();
        fs::write(
            directory.join("environment-copying.json"),
            r#"{"SHARED": "copying", "COPYING": "0"}"#,
        )
        .unwrap();
        profile
    }

    fn variables(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        (pairs.iter())
            .map(|&(name, value)| (name.into(), value.into()))
            .collect()
    }

    #[test]
    fn the_programs_get_only_the_base_environment_without_the_copying_residency() {
        let profile = profile();
        assert_eq!(
            programs_environment(profile.path(), false).unwrap(),
            variables(&[("SHARED", "base"), ("BASE", "1")]),
        );
    }

    #[test]
    fn the_copying_environment_goes_over_the_base_one_with_the_copying_residency() {
        let profile = profile();
        assert_eq!(
            programs_environment(profile.path(), true).unwrap(),
            variables(&[("SHARED", "copying"), ("BASE", "1"), ("COPYING", "0")]),
        );
    }
}
