// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, mpsc};

use ftlproxy_host_driver::Mapped;
use ftlproxy_wire::Errno;

use super::{Mmap, WakeSignal};

const SIZE: u32 = 4096;

#[test]
fn a_mapping_that_no_longer_reaches_memory_fails_the_copy_instead_of_the_process() {
    use rustix::fs::{MemfdFlags, ftruncate, memfd_create};

    let file = memfd_create("object", MemfdFlags::CLOEXEC).unwrap();
    ftruncate(&file, u64::from(SIZE)).unwrap();
    let memory = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/proc/self/mem")
        .unwrap();
    let mapping = Mmap::new(&file, 0, SIZE as usize, &Arc::new(memory)).unwrap();
    mapping.write(8, &[1, 2]).unwrap();
    let mut out = [0; 3];
    mapping.read(7, &mut out).unwrap();
    assert_eq!(out, [0, 1, 2]);
    ftruncate(&file, 0).unwrap();
    assert_eq!(mapping.read(0, &mut out), Err(Errno::EIO));
    assert_eq!(mapping.write(0, &[1]), Err(Errno::EIO));
}

#[test]
fn an_interrupt_ends_a_blocking_call_with_eintr() {
    use std::io::{Read, Write};
    use std::os::unix::thread::JoinHandleExt;

    let (mut reading, mut writing) = std::io::pipe().unwrap();
    let wake = WakeSignal::install().unwrap();
    let (sender, task) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        sender
            .send(std::fs::read_link("/proc/thread-self").unwrap())
            .unwrap();
        reading.read(&mut [0])
    });
    let task = ProcTask::open(&std::path::Path::new("/proc").join(task.recv().unwrap()));
    while !task.blocks_in_read() {
        assert!(!reader.is_finished(), "the read ended before the signal");
        std::thread::yield_now();
    }
    wake.interrupt(reader.as_pthread_t()).unwrap();
    while !reader.is_finished() {
        if !task.has_pending(libc::SIGUSR1) && task.blocks_in_read() {
            writing.write_all(&[0]).unwrap();
            break;
        }
        std::thread::yield_now();
    }
    let read = reader.join().unwrap();
    assert!(
        read.as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::Interrupted),
        "the read ended with {read:?} instead of EINTR"
    );
}

// Linux 6.18.53, fs/proc/base.c `task_dump_owner`, checked 2026-11-02: an exiting thread's proc
// files belong to root, so opening `syscall` without CAP_DAC_OVERRIDE fails with EACCES.
struct ProcTask {
    syscall: std::fs::File,
    status: std::fs::File,
}

impl ProcTask {
    fn open(directory: &std::path::Path) -> ProcTask {
        let open = |name| std::fs::File::open(directory.join(name)).unwrap();
        ProcTask {
            syscall: open("syscall"),
            status: open("status"),
        }
    }

    fn blocks_in_read(&self) -> bool {
        Self::read(&self.syscall).is_some_and(|syscall| {
            syscall.split_whitespace().next() == Some(libc::SYS_read.to_string().as_str())
        })
    }

    fn has_pending(&self, signal: libc::c_int) -> bool {
        Self::read(&self.status).is_some_and(|status| {
            let mask = status
                .lines()
                .find_map(|line| line.strip_prefix("SigPnd:"))
                .map(|mask| u64::from_str_radix(mask.trim(), 16).unwrap())
                .unwrap();
            mask & (1 << (signal - 1)) != 0
        })
    }

    fn read(mut file: &std::fs::File) -> Option<String> {
        use std::io::{Read, Seek};

        file.rewind().unwrap();
        let mut text = String::new();
        match file.read_to_string(&mut text) {
            Ok(_) => Some(text),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => None,
            Err(error) => panic!("{error} while reading a proc file of the thread"),
        }
    }
}
