// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::Feature;
use ftlproxy_uapi_xe::*;

use crate::Use;

#[test]
fn only_the_user_pointer_operation_of_a_bind_maps_memory_of_the_process() {
    assert!(Use::VmBindOperation(DRM_XE_VM_BIND_OP_MAP_USERPTR).maps_process_memory());
    for other in [
        Use::VmBindOperation(DRM_XE_VM_BIND_OP_MAP),
        Use::VmBindOperation(DRM_XE_VM_BIND_OP_UNMAP),
        Use::VmBindFlag(DRM_XE_VM_BIND_OP_MAP_USERPTR),
        Use::GemCreateFlag(DRM_XE_VM_BIND_OP_MAP_USERPTR),
    ] {
        assert!(!other.maps_process_memory(), "{other:?}");
    }
}
