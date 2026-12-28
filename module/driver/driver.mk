# SPDX-License-Identifier: GPL-2.0-only

ftlproxy_driver_dir := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
include $(ftlproxy_driver_dir)/../../kbuild/crates.mk

ftlproxy-driver-objs := ftlproxy_driver.o ftlproxy_shim.o $(ftlproxy-crate-objs)
ftlproxy-driver-externs := --extern ftlproxy_driver=$(obj)/libftlproxy_driver.rlib $(ftlproxy_crate_search)

ftlproxy_kernel_rust_variable = $(shell MAKEFLAGS= $(MAKE) -s -f $(srctree)/rust/Makefile \
	srctree=$(srctree) objtree=$(objtree) SRCARCH=$(SRCARCH) BINDGEN=$(BINDGEN) \
	CONFIG_RUST=$(CONFIG_RUST) CONFIG_CC_IS_CLANG=$(CONFIG_CC_IS_CLANG) \
	CONFIG_INIT_STACK_ALL_ZERO=$(CONFIG_INIT_STACK_ALL_ZERO) c_flags= \
	--eval='ftlproxy_print_variable: ; @echo $$($(1))' ftlproxy_print_variable \
	2>$(call ftlproxy_kernel_rust_errors,$(1)))
ftlproxy_kernel_rust_errors = $(obj)/.ftlproxy-$(1).stderr
ftlproxy_kernel_rust_unread = $(error cannot read $(1) from $(srctree)/rust/Makefile: $(or \
	$(file < $(call ftlproxy_kernel_rust_errors,$(1))),the variable is empty and make wrote no error))

ftlproxy_bindgen_skip_c_flags := $(call ftlproxy_kernel_rust_variable,bindgen_skip_c_flags)
ifndef CONFIG_CC_IS_CLANG
ifeq ($(ftlproxy_bindgen_skip_c_flags),)
$(call ftlproxy_kernel_rust_unread,bindgen_skip_c_flags)
endif
endif

ftlproxy_bindgen_extra_c_flags := $(call ftlproxy_kernel_rust_variable,bindgen_c_flags_final)
ifeq ($(ftlproxy_bindgen_extra_c_flags),)
$(call ftlproxy_kernel_rust_unread,bindgen_c_flags_final)
endif

quiet_cmd_ftlproxy_bindgen = BINDGEN $@
      cmd_ftlproxy_bindgen = $(BINDGEN) $< --use-core --ctypes-prefix kernel::ffi \
	--with-derive-custom-struct '.*=pin_init::MaybeZeroable' \
	--with-derive-custom-union '.*=pin_init::MaybeZeroable' \
	--rust-target 1.85 --formatter none --no-layout-tests --no-doc-comments --no-debug '.*' \
	--no-recursive-allowlist \
	--allowlist-function '__drmm_add_action|ftlproxy_.*' \
	--allowlist-function 'drm_syncobj_(find|find_fence|replace_fence|add_point)' \
	--allowlist-function 'dma_fence_(get_stub|wait_timeout)|vmf_insert_(mixed|pfn)|__free_pages' \
	--allowlist-function 'dma_fence_(init64|context_alloc|chain_walk|chain_find_seqno)|rcu_barrier' \
	--allowlist-function 'nsecs_to_jiffies|drm_timeout_abs_to_jiffies' \
	--allowlist-function 'arch_io_(reserve|free)_memtype_wc' \
	--allowlist-function 'wait_for_completion_(interruptible|killable|killable_timeout)|complete_all' \
	--allowlist-function 'drm_gem_(private_object_init|object_release|object_lookup)' \
	--allowlist-function 'drm_(ioctl|compat_ioctl|ioctl_kernel)' \
	--allowlist-function 'drm_gem_(handle_create|create_mmap_offset|vm_open|vm_close|prime_handle_to_fd)' \
	--allowlist-function '__register_virtio_driver|unregister_virtio_driver|virtio_reset_device' \
	--allowlist-function 'virtio_device_shutdown' \
	--allowlist-function 'virtqueue_(add_sgs|kick|get_buf|detach_unused_buf)' \
	--allowlist-function 'virtqueue_(enable_cb|disable_cb|get_vring_size)' \
	--allowlist-type 'drmres_release_t|vq_callback_t|virtqueue_info|virtqueue' \
	--allowlist-type 'virtio_(device|device_id|driver|config_ops|map|shm_region)' \
	--allowlist-var 'VIRTIO_DEV_ANY_ID' \
	--allowlist-type 'virtio_map_ops|vringh_config_ops|vduse_vq_group|drm_syncobj' \
	--allowlist-function 'cdev_device_(add|del)' --allowlist-type 'cdev' \
	--allowlist-type 'dma_fence_chain' \
	--opaque-type 'virtio_map_ops|vringh_config_ops|vduse_vq_group|drm_syncobj' \
	--opaque-type 'dma_fence_chain' --blocklist-type 'dma_fence_chain__.*' \
	--default-non-copy-union-style manually_drop \
	-o $@ -- $(filter-out $(ftlproxy_bindgen_skip_c_flags),$(c_flags)) \
	$(ftlproxy_bindgen_extra_c_flags); \
	$(FTLPROXY_SYS_LINT_CLEAN) $@

$(obj)/ftlproxy_sys.rs: $(ftlproxy_driver_dir)/sys.h $(ftlproxy_driver_dir)/shim.h FORCE
	$(call if_changed_dep,ftlproxy_bindgen)

export FTLPROXY_SYS_BINDINGS = $(abspath $(obj)/ftlproxy_sys.rs)

$(obj)/ftlproxy_driver.o: private ftlproxy_crate_flags = --edition=2021 \
	--extern kernel --extern pin_init $(ftlproxy-vendor-free-externs) \
	$(call ftlproxy_extern,ftlproxy_zerocopy)
$(obj)/ftlproxy_driver.o: $(ftlproxy_driver_dir)/lib.rs \
		$(call ftlproxy_rust_files,$(ftlproxy_driver_dir)) $(obj)/ftlproxy_sys.rs \
		$(ftlproxy-crate-targets) FORCE
	$(call if_changed,ftlproxy_crate)

$(obj)/ftlproxy_shim.o: $(ftlproxy_driver_dir)/shim.c FORCE
	$(call if_changed_rule,cc_o_c)

targets += ftlproxy_sys.rs ftlproxy_driver.o ftlproxy_shim.o
clean-files += ftlproxy_sys.rs libftlproxy_driver.rlib libftlproxy_driver.rmeta
