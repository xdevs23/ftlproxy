// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use ftlproxy_causes::causes;
use rustix::fs::inotify;
use rustix::io::Errno;

use crate::picture::Picture;
use crate::report::{Failed, Frame, Step};
use crate::scene::{self, SIZE};

// The layer reads its options from `CONFIG` when the instance is created. With `frames=all` and an
// `output_dir`, which has to exist by then, it writes a PNG file for every present of the process,
// named by the number of the present, which counts from 0. A thread of the layer writes each file
// as `<number>.png.tmp` and renames it to `<number>.png` once it is complete, and drops the
// pictures that it has not written yet when the device is destroyed (`screenshot.cpp` and
// `screenshot_params.c` in `src/vulkan/screenshot-layer` of Mesa 26.2.5, checked 2026-10-27).
const CONFIG: &str = "VK_LAYER_MESA_SCREENSHOT_CONFIG";

// The watch reports only the renames through the inode that it watches, so the directory has to be
// on a file system with one inode per directory, as tmpfs does and a 9p share without a cache does
// not.
pub(crate) struct Capture {
    directory: PathBuf,
    frames: u32,
    watch: OwnedFd,
}

impl Capture {
    pub(crate) const LAYERS: &[&CStr] = &[c"VK_LAYER_MESA_screenshot"];

    pub(crate) fn prepare(frames: u32) -> Result<Capture, Failed> {
        let config = env::var(CONFIG)
            .map_err(|error| Failed::found(Step::Capture, &format!("{CONFIG}: {error}")))?;
        match option(&config, "frames") {
            Some("all") => {}
            frames => {
                return Err(Failed::found(
                    Step::Capture,
                    &format!("{CONFIG} selects the frames {frames:?}, and the run needs all"),
                ));
            }
        }
        let directory = option(&config, "output_dir")
            .filter(|directory| !directory.is_empty())
            .ok_or_else(|| Failed::found(Step::Capture, &format!("{CONFIG} has no output_dir")))?;
        let directory = PathBuf::from(directory);
        fs::create_dir_all(&directory).map_err(|error| failed(&directory, &error))?;
        Capture::watch(directory, frames)
    }

    fn watch(directory: PathBuf, frames: u32) -> Result<Capture, Failed> {
        let watch = inotify::init(inotify::CreateFlags::CLOEXEC)
            .map_err(|error| failed(&directory, &error.into()))?;
        let _descriptor = inotify::add_watch(&watch, &directory, inotify::WatchFlags::MOVED_TO)
            .map_err(|error| failed(&directory, &error.into()))?;
        let capture = Capture {
            directory,
            frames,
            watch,
        };
        if let Some(written) = capture.first_written()? {
            return Err(Failed::found(
                Step::Capture,
                &format!(
                    "{} exists before the run presented a frame",
                    written.display()
                ),
            ));
        }
        Ok(capture)
    }

    pub(crate) fn collect(&self, frames: &mut [Frame]) -> Result<(), Failed> {
        self.await_files()?;
        for frame in frames {
            let size = u32::from(SIZE);
            let captured =
                Picture::read_png(&self.path(frame.index), size, size).map_err(|error| {
                    let index = frame.index;
                    Failed::found(Step::Capture, &format!("frame {index}: {}", causes(&error)))
                })?;
            let compared = (captured.compare(&scene::reference(frame.index)))
                .map_err(|error| Failed::of_error(Step::Compare, None, &error))?;
            frame.captured = Some(compared);
        }
        Ok(())
    }

    fn await_files(&self) -> Result<(), Failed> {
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.watch, &mut buffer);
        while self.first_missing()?.is_some() {
            match events.next() {
                Ok(_) | Err(Errno::INTR) => {}
                Err(error) => return Err(failed(&self.directory, &error.into())),
            }
        }
        Ok(())
    }

    fn first_missing(&self) -> Result<Option<PathBuf>, Failed> {
        self.first_where(false)
    }

    fn first_written(&self) -> Result<Option<PathBuf>, Failed> {
        self.first_where(true)
    }

    fn first_where(&self, exists: bool) -> Result<Option<PathBuf>, Failed> {
        for index in 0..self.frames {
            let path = self.path(index);
            if path.try_exists().map_err(|error| failed(&path, &error))? == exists {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn path(&self, index: u32) -> PathBuf {
        self.directory.join(format!("{index}.png"))
    }
}

fn failed(path: &Path, error: &io::Error) -> Failed {
    Failed::found(Step::Capture, &format!("{}: {error}", path.display()))
}

fn option<'a>(config: &'a str, key: &str) -> Option<&'a str> {
    let delimiter = |character: char| matches!(character, ',' | ':' | ';' | '=');
    let until_delimiter = |text: &'a str| text.split_at(text.find(delimiter).unwrap_or(text.len()));
    let mut found = None;
    let mut rest = config;
    while !rest.is_empty() {
        let (name, after_name) = until_delimiter(rest);
        let (value, after_value) = match after_name.strip_prefix('=') {
            Some(after_equals) => until_delimiter(after_equals),
            None => ("1", after_name),
        };
        if name == key {
            found = Some(value);
        }
        rest = after_value.get(1..).unwrap_or("");
    }
    found
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::picture::Compared;

    fn presented(index: u32) -> Frame {
        Frame {
            index,
            drawn: scene::reference(index)
                .compare(&scene::reference(index))
                .unwrap(),
            captured: None,
        }
    }

    fn watched(directory: &Path, frames: u32) -> Capture {
        let Ok(capture) = Capture::watch(directory.to_owned(), frames) else {
            panic!("{} cannot be watched", directory.display());
        };
        capture
    }

    #[test]
    fn an_option_is_read_as_the_layer_reads_it() {
        let config = "frames=all,output_dir=/out/frames";
        assert_eq!(option(config, "output_dir"), Some("/out/frames"));
        assert_eq!(option(config, "frames"), Some("all"));
        assert_eq!(option(config, "comms"), None);
        assert_eq!(
            option("output_dir=/a;output_dir=/b", "output_dir"),
            Some("/b")
        );
        assert_eq!(option("output_dir=/a:b,frames", "output_dir"), Some("/a"));
        assert_eq!(option("output_dir=/a:b,frames", "frames"), Some("1"));
        assert_eq!(option("output_dir=/a:b,frames", "b"), Some("1"));
        assert_eq!(option(",,output_dir=", "output_dir"), Some(""));
    }

    #[test]
    fn a_file_of_a_frame_from_before_the_run_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        assert!(Capture::watch(directory.path().to_owned(), 3).is_ok());
        fs::write(directory.path().join("1.png"), b"from an earlier run").unwrap();
        assert!(Capture::watch(directory.path().to_owned(), 3).is_err());
        assert!(Capture::watch(directory.path().to_owned(), 1).is_ok());
    }

    #[test]
    fn the_wait_ends_once_the_layer_renamed_the_file_of_the_last_frame() {
        let directory = tempfile::tempdir().unwrap();
        let capture = watched(directory.path(), 2);
        scene::reference(0).write_png(&capture.path(0)).unwrap();
        let written = capture.directory.join("1.png.tmp");
        let renamed = capture.path(1);
        let collecting = thread::spawn(move || {
            let mut frames = [presented(0), presented(1)];
            capture.collect(&mut frames).map(|()| frames)
        });
        scene::reference(1).write_png(&written).unwrap();
        fs::rename(&written, &renamed).unwrap();
        let Ok(frames) = collecting.join().unwrap() else {
            panic!("the capture failed");
        };
        for frame in &frames {
            assert!(frame.captured.as_ref().is_some_and(Compared::matched));
        }
    }

    #[test]
    fn each_captured_frame_is_compared_with_its_own_reference() {
        let directory = tempfile::tempdir().unwrap();
        let capture = watched(directory.path(), 2);
        scene::reference(0).write_png(&capture.path(0)).unwrap();
        scene::reference(0).write_png(&capture.path(1)).unwrap();
        let mut frames = [presented(0), presented(1)];
        assert!(capture.collect(&mut frames).is_ok());
        assert!(frames[0].captured.as_ref().is_some_and(Compared::matched));
        let stale = frames[1].captured.as_ref().unwrap();
        assert!(!stale.matched());
    }

    #[test]
    fn a_file_that_is_no_picture_of_the_frame_fails_the_capture() {
        let directory = tempfile::tempdir().unwrap();
        let capture = watched(directory.path(), 1);
        fs::write(capture.path(0), b"not a picture").unwrap();
        assert!(capture.collect(&mut [presented(0)]).is_err());
        Picture::filled(1, 1, [0; 4])
            .write_png(&capture.path(0))
            .unwrap();
        assert!(capture.collect(&mut [presented(0)]).is_err());
    }
}
