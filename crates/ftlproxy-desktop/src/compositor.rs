// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{error, fmt};

use regex::Regex;
use rustix::fs::Dev;
use rustix::process::Signal;
use wayland_client::globals::{BindError, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_dispatch, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};

use crate::drm::{DrmDevice, DrmError, SYSFS};
use crate::process::{EndError, Process};
use crate::report;
use crate::scene::Size;
use crate::wayland::{self, ConnectionError, Registry};

const PROGRAM: &str = "sway";

const WLROOTS_RENDERER: &str = "gles2";

const HEADLESS_OUTPUT_PREFIX: &str = "HEADLESS-";

pub(crate) const OUTPUT_SIZE: Size = Size {
    width: 1280,
    height: 720,
};

const SWAY_LOG_FILE: &str = "sway.log";

const RUNNING: &str = r"Running compositor on wayland display '(?<socket>[^']+)'";

const DEVICE_MESSAGE: &str = r"GL renderer: (?<device>.+)$";

const NO_OTHER_PROGRAMS: &str = "xwayland disable\nswaybg_command -\nswaynag_command -\n";

fn config() -> String {
    format!(
        "{NO_OTHER_PROGRAMS}default_border none\n\
         output {HEADLESS_OUTPUT_PREFIX}1 resolution {}x{}\n",
        OUTPUT_SIZE.width, OUTPUT_SIZE.height
    )
}

pub(crate) struct Compositor {
    process: Process,
    pub socket: PathBuf,
    device: String,
    node: DrmDevice,
}

impl Compositor {
    pub(crate) fn start(render_node: &Path, out: &Path) -> Result<Compositor, CompositorError> {
        let runtime_dir = env::var_os("XDG_RUNTIME_DIR").ok_or(CompositorError::RuntimeDirUnset)?;
        let node =
            DrmDevice::of_node(Path::new(SYSFS), render_node).map_err(CompositorError::Node)?;
        let config = out.join("sway.conf");
        fs::write(&config, self::config()).map_err(|source| CompositorError::WriteConfig {
            path: config.clone(),
            source,
        })?;
        let log = out.join(SWAY_LOG_FILE);
        let mut startup = StartupLogReader::new();
        let (mut process, started) = Process::spawn_watched(
            PROGRAM,
            log.clone(),
            Command::new(PROGRAM)
                .arg("--config")
                .arg(&config)
                .arg("--verbose")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .env("WLR_BACKENDS", "headless")
                .env("WLR_RENDERER", WLROOTS_RENDERER)
                .env("WLR_RENDER_DRM_DEVICE", render_node),
            move |line| startup.read(line),
        )
        .map_err(CompositorError::Spawn)?;
        let Started { socket, device } =
            (process.wait_for_start(&started)).map_err(CompositorError::Unstarted)?;
        let device = device.ok_or(CompositorError::RendererMissing { log })?;
        Ok(Compositor {
            process,
            socket: Path::new(&runtime_dir).join(socket),
            device,
            node,
        })
    }

    pub(crate) fn report(&self) -> report::Compositor {
        report::Compositor {
            program: PROGRAM,
            device: self.device.clone(),
            node: self.node.clone(),
        }
    }

    pub(crate) fn inspect(&self) -> Result<Vec<String>, CompositorError> {
        let connection = wayland::connect(&self.socket)?;
        let (globals, mut queue) =
            registry_queue_init::<Inspection>(&connection).map_err(ConnectionError::Globals)?;
        let qh = queue.handle();
        let _outputs = globals.contents().with_list(|list| {
            (list.iter())
                .filter(|global| global.interface == wl_output::WlOutput::interface().name)
                .map(|global| bind_output(globals.registry(), global.name, global.version, &qh))
                .collect::<Result<Vec<_>, _>>()
        })?;
        let _feedback =
            match globals.bind::<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, _, _>(&qh, 4..=4, ()) {
                Ok(dmabuf) => dmabuf.get_default_feedback(&qh, ()),
                Err(BindError::NotPresent) => return Err(CompositorError::SoftwareRenderer),
                Err(error) => return Err(ConnectionError::Bind(error).into()),
            };
        let mut inspection = Inspection::default();
        let _dispatched = (queue.roundtrip(&mut inspection)).map_err(ConnectionError::Dispatch)?;
        let dev = (inspection.main_device.as_deref())
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map(Dev::from_ne_bytes)
            .ok_or(CompositorError::MainDevice)?;
        let renderer = DrmDevice::of(Path::new(SYSFS), dev).map_err(CompositorError::Renderer)?;
        if renderer != self.node {
            return Err(CompositorError::RendererDevice {
                renderer,
                node: self.node.clone(),
            });
        }
        match inspection.outputs.as_slice() {
            [output] if output.starts_with(HEADLESS_OUTPUT_PREFIX) => Ok(inspection.outputs),
            _ => Err(CompositorError::Outputs {
                outputs: inspection.outputs,
            }),
        }
    }

    pub(crate) fn stop(mut self) -> Result<(), CompositorError> {
        self.process
            .stop(Signal::TERM)
            .map_err(CompositorError::Stop)
    }
}

fn bind_output(
    registry: &wl_registry::WlRegistry,
    name: u32,
    version: u32,
    qh: &QueueHandle<Inspection>,
) -> Result<wl_output::WlOutput, ConnectionError> {
    if version < wl_output::EVT_NAME_SINCE {
        return Err(ConnectionError::Bind(BindError::UnsupportedVersion));
    }
    Ok(registry.bind(name, wl_output::EVT_NAME_SINCE, qh, ()))
}

#[derive(Default)]
struct Inspection {
    outputs: Vec<String>,
    main_device: Option<Vec<u8>>,
}

delegate_dispatch!(Inspection: [wl_registry::WlRegistry: GlobalListContents] => Registry);
delegate_noop!(Inspection: ignore zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);

impl Dispatch<wl_output::WlOutput, ()> for Inspection {
    fn event(
        inspection: &mut Inspection,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Inspection>,
    ) {
        if let wl_output::Event::Name { name } = event {
            inspection.outputs.push(name);
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for Inspection {
    fn event(
        inspection: &mut Inspection,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Inspection>,
    ) {
        if let zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } = event {
            inspection.main_device = Some(device);
        }
    }
}

#[derive(Debug, PartialEq)]
struct Started {
    socket: String,
    device: Option<String>,
}

struct StartupLogReader {
    running: Regex,
    device_message: Regex,
    device: Option<String>,
}

impl StartupLogReader {
    fn new() -> StartupLogReader {
        let pattern = |pattern| Regex::new(pattern).expect("the pattern is valid");
        StartupLogReader {
            running: pattern(RUNNING),
            device_message: pattern(DEVICE_MESSAGE),
            device: None,
        }
    }

    fn read(&mut self, line: &str) -> Option<Started> {
        if let Some(captures) = self.device_message.captures(line) {
            self.device = Some(captures["device"].to_owned());
        }
        let running = self.running.captures(line)?;
        Some(Started {
            socket: running["socket"].to_owned(),
            device: self.device.take(),
        })
    }
}

#[derive(Debug)]
pub(crate) enum CompositorError {
    RuntimeDirUnset,
    Node(DrmError),
    WriteConfig {
        path: PathBuf,
        source: io::Error,
    },
    Spawn(io::Error),
    Unstarted(EndError),
    RendererMissing {
        log: PathBuf,
    },
    Inspect(ConnectionError),
    SoftwareRenderer,
    MainDevice,
    Renderer(DrmError),
    RendererDevice {
        renderer: DrmDevice,
        node: DrmDevice,
    },
    Outputs {
        outputs: Vec<String>,
    },
    Stop(EndError),
}

impl From<ConnectionError> for CompositorError {
    fn from(error: ConnectionError) -> Self {
        CompositorError::Inspect(error)
    }
}

impl fmt::Display for CompositorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompositorError::RuntimeDirUnset => f.write_str("XDG_RUNTIME_DIR is not set"),
            CompositorError::Node(error) => {
                write!(f, "find the device of the render node: {error}")
            }
            CompositorError::WriteConfig { path, source } => {
                write!(f, "write {}: {source}", path.display())
            }
            CompositorError::Spawn(error) => write!(f, "start {PROGRAM}: {error}"),
            CompositorError::Unstarted(error) => write!(f, "{PROGRAM} did not start: {error}"),
            CompositorError::RendererMissing { log } => write!(
                f,
                "the device of the renderer {WLROOTS_RENDERER} is not in {}",
                log.display()
            ),
            CompositorError::Inspect(error) => write!(f, "inspect {PROGRAM}: {error}"),
            CompositorError::SoftwareRenderer => write!(
                f,
                "{PROGRAM} lacks linux-dmabuf, so its renderer does not run on a GPU"
            ),
            CompositorError::MainDevice => {
                f.write_str("the default feedback of linux-dmabuf lacks a main device of 8 bytes")
            }
            CompositorError::Renderer(error) => {
                write!(f, "find the device of the renderer: {error}")
            }
            CompositorError::RendererDevice { renderer, node } => write!(
                f,
                "{PROGRAM} renders on {}, and the render node is {}",
                renderer.pci_address, node.pci_address
            ),
            CompositorError::Outputs { outputs } => write!(
                f,
                "{PROGRAM} shows the outputs {outputs:?}, and the session needs one headless \
                 output"
            ),
            CompositorError::Stop(error) => write!(f, "end {PROGRAM}: {error}"),
        }
    }
}

impl error::Error for CompositorError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            CompositorError::Node(error) | CompositorError::Renderer(error) => Some(error),
            CompositorError::WriteConfig { source, .. } => Some(source),
            CompositorError::Spawn(error) => Some(error),
            CompositorError::Unstarted(error) | CompositorError::Stop(error) => Some(error),
            CompositorError::Inspect(error) => Some(error),
            CompositorError::RuntimeDirUnset
            | CompositorError::RendererMissing { .. }
            | CompositorError::SoftwareRenderer
            | CompositorError::MainDevice
            | CompositorError::RendererDevice { .. }
            | CompositorError::Outputs { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWAY_LOG: &str = "\
00:00:00.010 [INFO] [wlr] [render/egl.c:374] EGL vendor: Mesa Project
00:00:00.020 [INFO] [wlr] [render/gles2/renderer.c:541] GL renderer: Stub Graphics
00:00:00.300 [INFO] [sway/server.c:787] Starting backend on wayland display 'wayland-1'
00:00:00.400 [INFO] [sway/server.c:799] Running compositor on wayland display 'wayland-1'
";

    fn read_until_running(log: &str) -> Option<Started> {
        let mut startup = StartupLogReader::new();
        log.lines().find_map(|line| startup.read(line))
    }

    #[test]
    fn the_log_shows_the_socket_and_the_device_once_sway_runs() {
        assert_eq!(
            read_until_running(SWAY_LOG),
            Some(Started {
                socket: "wayland-1".into(),
                device: Some("Stub Graphics".into()),
            })
        );
        let without_device = (SWAY_LOG.lines())
            .filter(|line| !line.contains("GL renderer"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            read_until_running(&without_device).map(|started| started.device),
            Some(None)
        );
    }
}
