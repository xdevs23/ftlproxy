// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_plan::Plan;
use ftlproxy_residency::ResidencyKind;

use super::{CollectError, Run, RunDir};
use crate::around::AroundCalls;
use crate::guests::Tools;
use crate::relay::BackendProcess;
use crate::sockets::RunSockets;
use crate::transport::{Relay, ServingRelay, Transport};

impl Run {
    pub(super) fn transport<'a>(
        &'a self,
        tools: &'a Tools,
    ) -> Result<Option<Transport<'a>>, CollectError> {
        let (executor, relay) = match (&self.setup.executor, &self.relay_socket) {
            (None, None) => return Ok(None),
            (None, Some(_)) => return Err(CollectError::RelaySocketWithoutExecutor),
            (Some(executor), Some(socket)) => (
                executor,
                Relay::External {
                    socket: socket.clone(),
                },
            ),
            (Some(executor), None) => {
                let backend = (tools.test_relay.clone()).ok_or(CollectError::NoTestRelay)?;
                (executor, Relay::Spawned { backend })
            }
        };
        let probe = (tools.probe.as_deref()).ok_or(CollectError::NoProbe)?;
        Ok(Some(Transport {
            executor,
            probe,
            relay,
        }))
    }
}

pub(super) fn serve(
    transport: &Transport<'_>,
    residency: ResidencyKind,
    plan: &Plan,
    dir: RunDir<'_>,
    sockets: &RunSockets,
) -> Result<(ServingRelay, Option<AroundCalls>), CollectError> {
    let backend = match &transport.relay {
        Relay::Spawned { backend } => backend,
        Relay::External { socket } => return Ok((ServingRelay::External(socket.clone()), None)),
    };
    let delayed: Vec<u32> = plan.around_calls.iter().map(|around| around.call).collect();
    let mut process = BackendProcess::start(
        backend,
        transport.executor,
        residency,
        dir,
        sockets,
        plan.hello,
        &delayed,
    )
    .map_err(CollectError::BackendUnstartable)?;
    let around = if delayed.is_empty() {
        None
    } else {
        let calls = (process.delayed_calls()).map_err(CollectError::DelayedCallsUnconnected)?;
        let monitor = sockets.paths.qemu_listens.socket.path().to_owned();
        let around = AroundCalls::start(calls, monitor, plan.around_calls.clone())
            .map_err(CollectError::AroundCallsUnstartable)?;
        Some(around)
    };
    Ok((ServingRelay::Spawned(process), around))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ftlproxy_qemu::SocketPath;

    use super::super::fixtures::run;
    use super::*;
    use crate::guests::Guests;
    use crate::relay::Backend;

    #[test]
    fn a_run_attaches_its_device_to_the_relay_socket_and_needs_the_test_relay_only_without_one() {
        let tools = |test_relay: Option<Backend>| Tools {
            guests: Guests {
                qemu: "qemu".into(),
                kernels: BTreeMap::new(),
                closures: BTreeMap::new(),
            },
            probe: Some("ftlproxy-probe".into()),
            test_relay,
        };
        let backend = Backend {
            program: "ftlproxy-test-relay".into(),
            args: Vec::new(),
        };
        let socket = SocketPath::new("/run/r.sock".into()).unwrap();
        let mut external = run(Some("snapshot:s.json"), None);
        external.relay_socket = Some(socket.clone());
        let relay = |run: &Run, tools: &Tools| {
            let transport = run.transport(tools).unwrap().unwrap();
            serde_json::to_value(transport.relay).unwrap()
        };
        let given = serde_json::json!({ "kind": "external", "socket": "/run/r.sock" });
        assert_eq!(relay(&external, &tools(None)), given);
        let spawned = run(Some("snapshot:s.json"), None);
        let started = serde_json::json!({ "kind": "spawned", "backend": backend });
        assert_eq!(relay(&spawned, &tools(Some(backend.clone()))), started);
        let without_test_relay = spawned.transport(&tools(None)).err();
        assert!(
            matches!(without_test_relay, Some(CollectError::NoTestRelay)),
            "{without_test_relay:?}"
        );
        let mut without_executor = run(None, None);
        assert!(without_executor.transport(&tools(None)).unwrap().is_none());
        without_executor.relay_socket = Some(socket);
        let socket_alone = without_executor.transport(&tools(None)).err();
        assert!(
            matches!(socket_alone, Some(CollectError::RelaySocketWithoutExecutor)),
            "{socket_alone:?}"
        );
    }
}
