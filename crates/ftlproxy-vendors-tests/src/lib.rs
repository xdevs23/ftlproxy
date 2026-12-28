// SPDX-License-Identifier: GPL-3.0-only

#[cfg(test)]
mod amdgpu_deadline;
#[cfg(test)]
mod amdgpu_direct;
#[cfg(test)]
mod amdgpu_e2e;
#[cfg(test)]
mod concurrent_calls;
#[cfg(test)]
mod node;
#[cfg(test)]
mod nvidia_files;
#[cfg(test)]
mod tests;

#[cfg(test)]
struct NoHold;

#[cfg(test)]
impl ftlproxy_backend_objects::Guest for NoHold {
    fn hold(&self) -> Result<(), ftlproxy_wire::Errno> {
        Ok(())
    }

    fn resume(&self, _: ftlproxy_backend_objects::HoldTimes) {}
}

#[cfg(test)]
fn listed_alone() -> ftlproxy_backend_objects::Listed {
    let ids = ftlproxy_backend_region::SessionIds {
        device: ftlproxy_wire::SessionId(1),
        executor: ftlproxy_wire::SessionId(1),
    };
    std::sync::Arc::<ftlproxy_backend_objects::ExecutorSessions>::default()
        .list(ids)
        .unwrap()
}
