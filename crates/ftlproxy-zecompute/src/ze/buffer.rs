// SPDX-License-Identifier: GPL-3.0-only

use std::alloc::Layout;
use std::any::Any;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::rc::Rc;

use ftlproxy_levelzero::ze;
use zerocopy::{FromBytes, IntoBytes};

use super::context::{Context, ContextObject};
use super::{Structure, ZeError, check, destroyed};

impl Context {
    pub(crate) fn host_buffer<T>(&self, len: usize) -> Result<Buffer<T, Host>, ZeError> {
        let layout = Layout::array::<T>(len).map_err(ZeError::Size)?;
        let desc = ze::ZeHostMemAllocDesc::typed();
        let mut address = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // is valid, the description lives until the call returns, and the alignment of a layout is
        // a power of two.
        let result = unsafe {
            self.ze().ze_mem_alloc_host(ze::ZeMemAllocHostArguments {
                h_context: self.object.handle,
                host_desc: &raw const desc,
                size: layout.size(),
                alignment: layout.align(),
                pptr: &raw mut address,
            })
        };
        check(result).map_err(ZeError::Allocation)?;
        self.buffer(address, len)
    }

    pub(crate) fn device_buffer<T>(&self, len: usize) -> Result<Buffer<T, Local>, ZeError> {
        let layout = Layout::array::<T>(len).map_err(ZeError::Size)?;
        let desc = ze::ZeDeviceMemAllocDesc::typed();
        let mut address = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // and the device are valid, the description lives until the call returns, and the alignment
        // of a layout is a power of two.
        let result = unsafe {
            self.ze()
                .ze_mem_alloc_device(ze::ZeMemAllocDeviceArguments {
                    h_context: self.object.handle,
                    device_desc: &raw const desc,
                    size: layout.size(),
                    alignment: layout.align(),
                    h_device: self.device,
                    pptr: &raw mut address,
                })
        };
        check(result).map_err(ZeError::Allocation)?;
        self.buffer(address, len)
    }

    fn buffer<T, M>(&self, address: *mut c_void, len: usize) -> Result<Buffer<T, M>, ZeError> {
        let address = NonNull::new(address).ok_or(ZeError::NullAllocation)?;
        Ok(Buffer {
            allocation: Rc::new(Allocation {
                context: Rc::clone(&self.object),
                address,
            }),
            len,
            elements: PhantomData,
        })
    }
}

struct Allocation {
    context: Rc<ContextObject>,
    address: NonNull<c_void>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        let context = &self.context;
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // allocated the memory, and no work uses it: a submission that used it owns a reference to
        // it until a wait for its commands succeeded.
        let result = unsafe {
            context.ze.ze_mem_free(ze::ZeMemFreeArguments {
                h_context: context.handle,
                ptr: self.address.as_ptr(),
            })
        };
        destroyed("buffer", result);
    }
}

pub(crate) struct Host;

pub(crate) struct Local;

pub(crate) struct Buffer<T, M> {
    allocation: Rc<Allocation>,
    len: usize,
    elements: PhantomData<(T, M)>,
}

impl<T, M> Buffer<T, M> {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn address(&self) -> *mut c_void {
        self.allocation.address.as_ptr()
    }
}

impl<T: FromBytes + IntoBytes> Buffer<T, Host> {
    pub(crate) fn values_mut(&mut self) -> Result<&mut [T], ZeError> {
        let allocation = Rc::get_mut(&mut self.allocation).ok_or(ZeError::InUse)?;
        // SAFETY: the memory is host memory of `len` elements at the alignment of `T`, which the
        // CPU can access, every byte pattern is a `T`, and nothing else reads or writes it: this is
        // its only reference, so no command uses it. A slice over the allocation needs a raw
        // pointer; no safe form exists.
        Ok(unsafe { std::slice::from_raw_parts_mut(allocation.address.as_ptr().cast(), self.len) })
    }
}

pub(crate) trait Memory {
    fn address(&self) -> *mut c_void;

    fn owner(&self) -> Rc<dyn Any>;
}

impl<T, M> Memory for Buffer<T, M> {
    fn address(&self) -> *mut c_void {
        Buffer::address(self)
    }

    fn owner(&self) -> Rc<dyn Any> {
        Rc::<Allocation>::clone(&self.allocation)
    }
}
