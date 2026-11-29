// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
    DrmXeExecQueueGetProperty,
};

/// # Errors
///
/// Fails with the error of `issue`.
pub fn banned<E>(
    queue: u32,
    issue: impl FnOnce(u32, &mut DrmXeExecQueueGetProperty) -> Result<(), E>,
) -> Result<bool, E> {
    let mut ban = DrmXeExecQueueGetProperty {
        exec_queue_id: queue,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    issue(DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, &mut ban)?;
    Ok(ban.value != 0)
}

#[cfg(test)]
mod tests;
