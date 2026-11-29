// SPDX-License-Identifier: GPL-3.0-only

use std::any::Any;
use std::mem::ManuallyDrop;
use std::ptr;
use std::rc::Rc;

use ftlproxy_levelzero::ze::{self, LevelZero};

use super::buffer::{Buffer, Memory};
use super::context::{Context, ContextObject};
use super::module::{Argument, Kernel, KernelObject};
use super::{Structure, ZeError, check, destroyed};

impl Context {
    pub(crate) fn command_list(&self) -> Result<CommandList, ZeError> {
        let desc = ze::ZeCommandQueueDesc {
            ordinal: self.compute_group,
            flags: ze::ZE_COMMAND_QUEUE_FLAG_IN_ORDER,
            mode: ze::ZE_COMMAND_QUEUE_MODE_ASYNCHRONOUS,
            ..Structure::typed()
        };
        let mut handle = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // and the device are valid, the ordinal is that of a group of the device, and the
        // description lives until the call returns.
        let result = unsafe {
            self.ze()
                .ze_command_list_create_immediate(ze::ZeCommandListCreateImmediateArguments {
                    h_context: self.object.handle,
                    h_device: self.device,
                    altdesc: &raw const desc,
                    ph_command_list: &raw mut handle,
                })
        };
        check(result).map_err(ZeError::CommandList)?;
        Ok(CommandList(Rc::new(ListObject {
            context: Rc::clone(&self.object),
            handle,
        })))
    }
}

struct ListObject {
    context: Rc<ContextObject>,
    handle: ze::ZeCommandListHandle,
}

impl Drop for ListObject {
    fn drop(&mut self) {
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // created the list, and none of its commands runs: a submission owns a reference to the
        // list until a wait for its commands succeeded.
        let result = unsafe {
            self.context
                .ze
                .ze_command_list_destroy(ze::ZeCommandListDestroyArguments {
                    h_command_list: self.handle,
                })
        };
        destroyed("command list", result);
    }
}

pub(crate) struct CommandList(Rc<ListObject>);

impl CommandList {
    pub(crate) fn submission(&mut self) -> Submission<'_> {
        let list: Rc<dyn Any> = Rc::<ListObject>::clone(&self.0);
        Submission {
            used: ManuallyDrop::new(vec![list]),
            list: self,
        }
    }
}

pub(crate) struct Submission<'a> {
    list: &'a mut CommandList,
    used: ManuallyDrop<Vec<Rc<dyn Any>>>,
}

impl<'a> Submission<'a> {
    fn ze(&self) -> &LevelZero {
        &self.list.0.context.ze
    }

    pub(crate) fn copy<T, M, N>(
        &mut self,
        to: &'a Buffer<T, M>,
        from: &'a Buffer<T, N>,
    ) -> Result<(), ZeError> {
        if to.len() != from.len() {
            return Err(ZeError::CopyLength {
                to: to.len(),
                from: from.len(),
            });
        }
        self.used.extend([to.owner(), from.owner()]);
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the list and
        // both buffers belong to the context, each buffer has room for `len` elements of `T`, and
        // no command waits for an event. The buffers exist until no work uses them, since the
        // submission owns them.
        let result = unsafe {
            self.ze().ze_command_list_append_memory_copy(
                ze::ZeCommandListAppendMemoryCopyArguments {
                    h_command_list: self.list.0.handle,
                    dstptr: to.address(),
                    srcptr: from.address(),
                    size: size_of::<T>() * from.len(),
                    h_signal_event: ptr::null_mut(),
                    num_wait_events: 0,
                    ph_wait_events: ptr::null_mut(),
                },
            )
        };
        check(result).map_err(ZeError::Copy)
    }

    pub(crate) fn launch(
        &mut self,
        kernel: &'a Kernel,
        items: u32,
        arguments: &[Argument<'a>],
    ) -> Result<(), ZeError> {
        let object = &kernel.0;
        let ze = object.ze();
        let (mut x, mut y, mut z) = (0, 0, 0);
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the kernel is
        // valid, and the group sizes live until the call returns.
        let suggested = unsafe {
            ze.ze_kernel_suggest_group_size(ze::ZeKernelSuggestGroupSizeArguments {
                h_kernel: object.handle,
                global_size_x: items,
                global_size_y: 1,
                global_size_z: 1,
                group_size_x: &raw mut x,
                group_size_y: &raw mut y,
                group_size_z: &raw mut z,
            })
        };
        check(suggested).map_err(ZeError::Arguments)?;
        if x == 0 || !items.is_multiple_of(x) {
            return Err(ZeError::Groups { items, group: x });
        }
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the kernel is
        // valid, and the driver suggested the sizes for it.
        let result = unsafe {
            ze.ze_kernel_set_group_size(ze::ZeKernelSetGroupSizeArguments {
                h_kernel: object.handle,
                group_size_x: x,
                group_size_y: y,
                group_size_z: z,
            })
        };
        check(result).map_err(ZeError::Arguments)?;
        for (index, argument) in (0..).zip(arguments) {
            let address;
            let bytes = match argument {
                Argument::Buffer(buffer) => {
                    self.used.push(buffer.owner());
                    address = buffer.address().addr().to_ne_bytes();
                    &address
                }
                Argument::Value(bytes) => *bytes,
            };
            // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the
            // kernel is valid, and the value lives until the call returns, which copies it. The
            // driver checks its size against the argument of the kernel.
            let result = unsafe {
                ze.ze_kernel_set_argument_value(ze::ZeKernelSetArgumentValueArguments {
                    h_kernel: object.handle,
                    arg_index: index,
                    arg_size: bytes.len(),
                    p_arg_value: bytes.as_ptr().cast(),
                })
            };
            check(result).map_err(ZeError::Arguments)?;
        }
        self.used.push(Rc::<KernelObject>::clone(object));
        let groups = ze::ZeGroupCount {
            group_count_x: items / x,
            group_count_y: 1,
            group_count_z: 1,
        };
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the list and
        // the kernel belong to the context, the groups live until the call returns, and no command
        // waits for an event. The kernel and the buffers of its arguments exist until no work uses
        // them, since the submission owns them.
        let result = unsafe {
            self.ze().ze_command_list_append_launch_kernel(
                ze::ZeCommandListAppendLaunchKernelArguments {
                    h_command_list: self.list.0.handle,
                    h_kernel: object.handle,
                    p_launch_func_args: &raw const groups,
                    h_signal_event: ptr::null_mut(),
                    num_wait_events: 0,
                    ph_wait_events: ptr::null_mut(),
                },
            )
        };
        check(result).map_err(ZeError::Launch)
    }

    pub(crate) fn wait(self) -> Result<(), ZeError> {
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the list is
        // valid. A timeout of `u64::MAX` waits until the commands completed.
        let result = unsafe {
            self.ze()
                .ze_command_list_host_synchronize(ze::ZeCommandListHostSynchronizeArguments {
                    h_command_list: self.list.0.handle,
                    timeout: u64::MAX,
                })
        };
        check(result).map_err(ZeError::Wait)?;
        drop(ManuallyDrop::into_inner(self.used));
        Ok(())
    }
}
