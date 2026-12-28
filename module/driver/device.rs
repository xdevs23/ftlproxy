// SPDX-License-Identifier: GPL-2.0-only

//! The transport device, which presents a host device in the guest.

use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};

use ftlproxy_core::character::Memory;
use ftlproxy_guest::Wait;
use ftlproxy_vendors::Vendor;
use ftlproxy_wire::{
    DrmVersion, Errno, PciConfigHeader, Reply, Request, HELLO_REPLY_LEN, PROTOCOL_VERSION,
};
use kernel::device::Device;
use kernel::error::to_result;
use kernel::fmt;
use kernel::new_mutex;
use kernel::prelude::*;
use kernel::str::CString;
use kernel::sync::{Arc, ArcBorrow, Mutex};
use kernel::types::Opaque;
use kernel::workqueue::{impl_has_work, new_work, Work, WorkItem};

use crate::drm;
use crate::errno::errno;
use crate::forward::Presented;
use crate::function::{Function, DRIVER_NAME};
use crate::link::Link;
use crate::pci_driver;
use crate::sys;
use crate::workqueue::OwnedQueue;

/// The devices that the driver binds, as a module device table.
#[repr(transparent)]
pub struct VirtioDeviceTable([sys::virtio_device_id; 2]);

/// The transport device, of any vendor.
pub const IDS: VirtioDeviceTable = VirtioDeviceTable([
    sys::virtio_device_id {
        device: ftlproxy_wire::VIRTIO_DEVICE_ID as u32,
        vendor: sys::VIRTIO_DEV_ANY_ID,
    },
    sys::virtio_device_id {
        device: 0,
        vendor: 0,
    },
]);

static ID_TABLE: VirtioDeviceTable = IDS;

/// The virtio driver of the transport device, registered as long as it lives.
pub struct Driver(KBox<Drivers>);

// SAFETY: the virtio core serializes the use of a registered driver, and `drop` only unregisters
// it.
unsafe impl Send for Driver {}

// SAFETY: a shared driver gives no access to the drivers.
unsafe impl Sync for Driver {}

struct Drivers {
    virtio: Opaque<sys::virtio_driver>,
    hello: OwnedQueue,
    presenter: Presenter,
    transports: AtomicU64,
}

struct Presenter {
    removals: OwnedQueue,
    pci: pci_driver::Driver<Presented>,
}

impl Presenter {
    fn present(
        &self,
        header: &PciConfigHeader,
        payload: Presented,
    ) -> Result<Pin<KBox<Presentation>>> {
        self.removals.flush();
        let function = Function::new(header, payload, &self.pci)?;
        KBox::pin_init(
            pin_init!(Presentation {
                function,
                work <- new_work!("ftlproxy::Presentation::work"),
            }),
            GFP_KERNEL,
        )
    }

    fn withdraw(&self, presentation: Pin<KBox<Presentation>>) {
        self.removals.enqueue(presentation);
    }
}

#[derive(Clone, Copy)]
struct PresenterRef(NonNull<Presenter>);

// SAFETY: the handle gives only shared access to a presenter, which is `Sync`.
unsafe impl Send for PresenterRef {}

// SAFETY: as for `Send`.
unsafe impl Sync for PresenterRef {}

impl PresenterRef {
    /// # Safety
    ///
    /// `presenter` is the presenter of registered drivers. It lives until their virtio driver is
    /// unregistered and their Hello queue is destroyed, so as long as every transport that uses
    /// the handle: until its device is removed and its Hello work ends.
    unsafe fn new(presenter: &Presenter) -> Self {
        Self(NonNull::from(presenter))
    }

    fn get(&self) -> &Presenter {
        // SAFETY: `new` vouches for the presenter while the handle is in use.
        unsafe { self.0.as_ref() }
    }
}

impl Driver {
    /// Registers the drivers as drivers of `module`.
    pub fn register(module: &'static ThisModule) -> Result<Self> {
        let drivers = KBox::new(
            Drivers {
                virtio: Opaque::new(sys::virtio_driver {
                    driver: sys::device_driver {
                        name: DRIVER_NAME.as_ptr().cast(),
                        ..Default::default()
                    },
                    id_table: ID_TABLE.0.as_ptr(),
                    probe: Some(probe),
                    remove: Some(remove),
                    shutdown: Some(shutdown),
                    freeze: Some(freeze),
                    ..pin_init::zeroed()
                }),
                hello: OwnedQueue::new(c"hello")?,
                presenter: Presenter {
                    removals: OwnedQueue::new(c"removals")?,
                    pci: pci_driver::Driver::register(module)?,
                },
                transports: AtomicU64::new(1),
            },
            GFP_KERNEL,
        )?;
        // SAFETY: the driver is at its address until `drop` unregisters it.
        to_result(unsafe { sys::__register_virtio_driver(drivers.virtio.get(), module.as_ptr()) })?;
        Ok(Self(drivers))
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // SAFETY: `register` registered the driver.
        unsafe { sys::unregister_virtio_driver(self.0.virtio.get()) };
        wait_for_proxy_fence_frees();
    }
}

fn wait_for_proxy_fence_frees() {
    // SAFETY: the call has no precondition.
    unsafe { sys::rcu_barrier() };
}

/// # Safety
///
/// `vdev` is valid for as long as the device is used.
unsafe fn device<'a>(vdev: *mut sys::virtio_device) -> &'a Device {
    // SAFETY: the caller vouches for the device.
    unsafe { Device::from_raw(&raw mut (*vdev).dev) }
}

unsafe extern "C" fn probe(vdev: *mut sys::virtio_device) -> c_int {
    // SAFETY: the virtio core probes a valid device with the `driver` part of the virtio driver
    // that `Driver::register` registered, which is the `virtio` part of a `Drivers`.
    let drivers = unsafe {
        let virtio = kernel::container_of!((*vdev).dev.driver, sys::virtio_driver, driver);
        kernel::container_of!(virtio.cast::<Opaque<sys::virtio_driver>>(), Drivers, virtio)
    };
    // SAFETY: the device is valid and has no driver data yet. The drivers are registered.
    match unsafe { bind(vdev, &*drivers) } {
        Ok(()) => 0,
        Err(error) => error.to_errno(),
    }
}

unsafe extern "C" fn remove(vdev: *mut sys::virtio_device) {
    // SAFETY: the virtio core removes a device that `probe` accepted, which has its transport.
    unsafe { transport(vdev) }.release_region();
    // SAFETY: the virtio core removes a device that `probe` accepted.
    unsafe { stop(vdev) };
}

unsafe extern "C" fn shutdown(vdev: *mut sys::virtio_device) {
    // SAFETY: the virtio core shuts down a device that `probe` accepted, which has its transport.
    unsafe { transport(vdev) }.release_region();
    // SAFETY: the device is valid while the virtio core shuts it down.
    unsafe { sys::virtio_device_shutdown(vdev) };
}

unsafe extern "C" fn freeze(vdev: *mut sys::virtio_device) -> c_int {
    // SAFETY: the virtio core suspends a valid device that `probe` accepted.
    let device = unsafe { device(vdev) };
    dev_warn!(device, "the forwarded device cannot suspend\n");
    EBUSY.to_errno()
}

#[pin_data]
struct Transport {
    label: Label,
    link: Arc<Link>,
    presenter: PresenterRef,
    #[pin]
    presence: Mutex<Presence>,
    #[pin]
    work: Work<Transport>,
}

impl_has_work! {
    impl HasWork<Self> for Transport { self.work }
}

enum Presence {
    Asking,
    NothingToPresent,
    Presented(Pin<KBox<Presentation>>),
    Stopped,
}

#[pin_data]
struct Presentation {
    function: Function<Presented>,
    #[pin]
    work: Work<Presentation>,
}

impl_has_work! {
    impl HasWork<Self> for Presentation { self.work }
}

impl WorkItem for Presentation {
    type Pointer = Pin<KBox<Presentation>>;

    fn run(presentation: Pin<KBox<Presentation>>) {
        drop(presentation);
    }
}

struct Label {
    name: CString,
    sequence: u64,
}

impl Label {
    fn new(device: &Device, sequence: u64) -> Result<Self> {
        let name = device.name().to_str().map_err(|_| EINVAL)?;
        Ok(Self {
            name: CString::try_from_fmt(format_args!("{name}"))?,
            sequence,
        })
    }
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.name, f)?;
        write!(f, " #{}", self.sequence)
    }
}

impl Transport {
    fn new(label: Label, link: Arc<Link>, presenter: PresenterRef) -> Result<Arc<Self>> {
        Arc::pin_init(
            pin_init!(Self {
                label,
                link,
                presenter,
                presence <- new_mutex!(Presence::Asking),
                work <- new_work!("ftlproxy::Transport::work"),
            }),
            GFP_KERNEL,
        )
    }

    fn present(&self) {
        let label = &self.label;
        let host = match hello(&self.link) {
            Ok(host) => host,
            Err(HelloError::Call(error)) if errno(error) == Errno::ECANCELED => {
                pr_info!("{label}: Hello is cancelled by the removal of the transport device\n");
                return;
            }
            Err(error) => {
                pr_err!("{label}: {error}\n");
                self.settle(Presence::NothingToPresent);
                return;
            }
        };
        pr_info!(
            "{label}: the backend uses guest protocol {} and presents {} {}.{}.{}\n",
            host.protocol,
            &*host.version.name,
            host.version.major,
            host.version.minor,
            host.version.patchlevel
        );
        if !matches!(*self.presence.lock(), Presence::Asking) {
            return;
        }
        let maps_device = host
            .vendor
            .character_nodes()
            .any(|(_, node)| node.maps == Memory::Device);
        let payload = Presented {
            version: host.version,
            vendor: host.vendor,
            character_minors: host.character_minors,
            link: self.link.clone(),
        };
        let presented = self
            .link
            .region()
            .map_or(Ok(()), |region| region.set_typing(maps_device))
            .and_then(|()| self.presenter.get().present(&host.header, payload));
        match presented {
            Ok(presentation) => self.settle(Presence::Presented(presentation)),
            Err(error) => {
                pr_err!("{label}: the host device cannot be presented: {error:?}\n");
                self.settle(Presence::NothingToPresent);
            }
        }
    }

    fn settle(&self, outcome: Presence) {
        let mut presence = self.presence.lock();
        let unused = match *presence {
            Presence::Asking => {
                *presence = outcome;
                None
            }
            Presence::Stopped | Presence::NothingToPresent | Presence::Presented(_) => {
                Some(outcome)
            }
        };
        drop(presence);
        drop(unused);
    }

    fn release_region(&self) {
        if let Err(error) = self.link.release_region() {
            pr_err!(
                "{}: the region may have mappings at the reset: {error:?}\n",
                self.label
            );
        }
    }

    fn withdraw(&self) {
        let presence = core::mem::replace(&mut *self.presence.lock(), Presence::Stopped);
        match presence {
            Presence::Presented(presentation) => self.presenter.get().withdraw(presentation),
            Presence::Asking | Presence::NothingToPresent | Presence::Stopped => {}
        }
    }
}

impl WorkItem for Transport {
    type Pointer = Arc<Transport>;

    fn run(transport: Arc<Transport>) {
        transport.present();
    }
}

/// # Safety
///
/// `vdev` is a valid device that the virtio driver of `drivers` probes.
unsafe fn bind(vdev: *mut sys::virtio_device, drivers: &Drivers) -> Result {
    let vdev_ptr = NonNull::new(vdev).ok_or(EINVAL)?;
    // SAFETY: the device is valid while it is probed.
    let link = unsafe { Link::new(vdev_ptr) }?;
    // SAFETY: the virtio driver of the drivers probes the device, so they are registered.
    let presenter = unsafe { PresenterRef::new(&drivers.presenter) };
    let sequence = drivers.transports.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the device is valid while it is probed.
    let transport = Transport::new(
        Label::new(unsafe { device(vdev) }, sequence)?,
        link.clone(),
        presenter,
    )?;
    // SAFETY: the device is valid. It keeps a reference of the link, which the interrupt handlers
    // find through it, and a reference of the transport, which `stop` finds through it.
    unsafe {
        (*vdev).priv_ = Arc::into_raw(link.clone()).cast_mut().cast();
        sys::dev_set_drvdata(
            &raw mut (*vdev).dev,
            Arc::into_raw(transport.clone()).cast_mut().cast(),
        );
    }
    // SAFETY: the device is valid while it is probed, and has the link.
    if let Err(error) = unsafe { link.up() } {
        // SAFETY: the device is valid and has its link and transport.
        unsafe { stop(vdev) };
        return Err(error);
    }
    pr_info!("{}: bound, Hello follows\n", transport.label);
    if drivers.hello.enqueue(transport).is_err() {
        // SAFETY: the device is valid and has its link and transport.
        unsafe { stop(vdev) };
        return Err(EINVAL);
    }
    Ok(())
}

/// # Safety
///
/// `vdev` is a valid device that `bind` gave a link and a transport, and `stop` does not run
/// while the transport is borrowed.
unsafe fn transport<'a>(vdev: *mut sys::virtio_device) -> ArcBorrow<'a, Transport> {
    // SAFETY: `bind` gave the device a reference of its transport, which the caller vouches for.
    unsafe { ArcBorrow::from_raw(sys::dev_get_drvdata(&raw const (*vdev).dev).cast::<Transport>()) }
}

/// # Safety
///
/// `vdev` is a valid device that `bind` gave a link and a transport.
unsafe fn stop(vdev: *mut sys::virtio_device) {
    // SAFETY: `bind` gave the device a reference of its link, which this releases.
    let link = unsafe { Arc::from_raw((*vdev).priv_.cast::<Link>()) };
    link.down();
    // SAFETY: the device is valid, and its interrupts ended with the link. `bind` gave the device
    // a reference of its transport, which this releases.
    let transport = unsafe {
        (*vdev).priv_ = ptr::null_mut();
        Arc::from_raw(sys::dev_get_drvdata(&raw const (*vdev).dev).cast::<Transport>())
    };
    transport.withdraw();
}

struct HostDevice {
    protocol: u32,
    header: PciConfigHeader,
    version: drm::Version,
    vendor: Vendor,
    character_minors: KVec<u32>,
}

enum HelloError {
    Call(Error),
    ProtocolMismatch { backend: u32 },
    Failed(Errno),
    NoIdentity,
    DrmNotText,
    ForeignDriver(CString),
    NoMemory,
}

impl fmt::Display for HelloError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HelloError::Call(error) => write!(f, "Hello fails with {error:?}"),
            HelloError::ProtocolMismatch { backend } => write!(
                f,
                "the backend uses guest protocol {backend}, the module {PROTOCOL_VERSION}"
            ),
            HelloError::Failed(errno) => {
                write!(f, "the backend fails Hello with error {}", errno.get())
            }
            HelloError::NoIdentity => {
                f.write_str("the backend does not answer Hello with an identity")
            }
            HelloError::DrmNotText => f.write_str(
                "the name or the description of the DRM driver of the backend is not text without \
                 NUL characters",
            ),
            HelloError::ForeignDriver(name) => write!(
                f,
                "the backend presents a device of the DRM driver {name:?}, \
                 for which the module has no vendor"
            ),
            HelloError::NoMemory => {
                f.write_str("the DRM version or the character minors do not fit into memory")
            }
        }
    }
}

fn hello(link: &Link) -> Result<HostDevice, HelloError> {
    let hello = Request::<&[u8]>::Hello {
        version: PROTOCOL_VERSION,
    };
    let call = |len| {
        let called = link.call(&hello, len, Wait::Interruptible);
        called.map_err(|unanswered| HelloError::Call(unanswered.error()))
    };
    let mut frame = call(HELLO_REPLY_LEN)?;
    if let Ok(Reply::TooShort { needed }) = frame.reply() {
        let needed = usize::try_from(needed).map_err(|_| HelloError::NoIdentity)?;
        frame = call(needed)?;
    }
    let identity = match frame.reply() {
        Ok(Reply::Identity(identity)) if identity.version == PROTOCOL_VERSION => identity,
        Ok(Reply::Identity(identity)) => {
            return Err(HelloError::ProtocolMismatch {
                backend: identity.version,
            })
        }
        Ok(Reply::Failed(errno)) => return Err(HelloError::Failed(errno)),
        _ => return Err(HelloError::NoIdentity),
    };
    let version = version(&identity.device.drm)?;
    let Some(vendor) = Vendor::from_drm_name(version.name.to_bytes()) else {
        return Err(HelloError::ForeignDriver(version.name));
    };
    let mut character_minors = KVec::new();
    for minor in identity.device.character_minors.minors() {
        character_minors
            .push(minor, GFP_KERNEL)
            .map_err(|_| HelloError::NoMemory)?;
    }
    Ok(HostDevice {
        protocol: identity.version,
        header: identity.device.pci_config,
        version,
        vendor,
        character_minors,
    })
}

fn version(drm: &DrmVersion<&mut [u8]>) -> Result<drm::Version, HelloError> {
    let text = |bytes: &[u8]| -> Result<CString, HelloError> {
        let text = core::str::from_utf8(bytes).map_err(|_| HelloError::DrmNotText)?;
        if text.contains('\0') {
            return Err(HelloError::DrmNotText);
        }
        CString::try_from_fmt(format_args!("{text}")).map_err(|_| HelloError::NoMemory)
    };
    Ok(drm::Version {
        name: text(drm.name)?,
        desc: text(drm.desc)?,
        major: drm.major,
        minor: drm.minor,
        patchlevel: drm.patch,
    })
}
