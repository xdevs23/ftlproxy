// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend_objects::Shares;
use ftlproxy_uapi_xe::DRM_XE_VM_BIND_OP_MAP;
use ftlproxy_wire::session::{ExportId, ObjectId, SessionVm, VmId};
use ftlproxy_wire::{SessionId, ShareId};
use ftlproxy_xe::nr::VM_BIND;

use super::recording_session::RecordedRequest;
use super::setup::{Device, Setup, run};
use super::{PAGE, RAM};

const PAGE_SIZE: usize = ftlproxy_wire::pages::PAGE_SIZE;
use crate::recorded_requests::RecordedRequests;

const SHARE: ShareId = ShareId(8);

struct Sessions {
    exporter: Setup,
    importer: Setup,
    shares: Arc<Shares>,
    released: RecordedRequests<ExportId>,
}

fn sessions() -> Sessions {
    let device = Device::new();
    let released = RecordedRequests::default();
    let record = released.clone();
    let shares = Arc::new(Shares::new(Arc::new(move |export| record.push(export))));
    Sessions {
        exporter: device.session(SessionId(1), shares.clone()),
        importer: device.session(SessionId(2), shares.clone()),
        shares,
        released,
    }
}

/// Binds `object` at `addr` in `vm`, and gives what the executor saw of the bind.
fn bind(setup: &mut Setup, vm: u32, object: u32, addr: u64) -> Vec<RecordedRequest> {
    setup.forget_seen();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, object, addr, 2 * PAGE);
    setup.seen()
}

#[test]
fn an_object_in_guest_ram_is_shared_through_its_pages_alone() {
    let Sessions {
        mut exporter,
        mut importer,
        shares,
        released,
    } = sessions();
    let object = exporter.create(&[run(RAM + PAGE, 1), run(RAM, 1)]);
    exporter.export(object, SHARE).unwrap();
    let imported = importer.import(SHARE).unwrap();
    assert_eq!(imported, u32::MAX, "the importer names the object itself");
    assert_eq!(exporter.seen(), [], "no executor sees the share");
    assert_eq!(importer.seen(), []);

    let bound = |addr| {
        let pages = RecordedRequest::Bind {
            runs: vec![(addr, PAGE_SIZE, PAGE_SIZE), (addr + PAGE, 0, PAGE_SIZE)],
            unmaps: vec![],
            operations: 2,
        };
        [pages, RecordedRequest::Call(VM_BIND)]
    };
    let (exporting_vm, importing_vm) = (exporter.vm(), importer.vm());
    let exporter_bind = bind(&mut exporter, exporting_vm, object, 0x8000);
    assert_eq!(exporter_bind, bound(0x8000));
    let importer_bind = bind(&mut importer, importing_vm, imported, 0x8000);
    assert_eq!(importer_bind, bound(0x8000));
    exporter.close(object);
    assert_eq!(
        exporter.seen(),
        [
            RecordedRequest::DrainBinds,
            RecordedRequest::Unbind(
                SessionVm::Created(VmId::new(exporting_vm).unwrap()),
                0x8000..0xa000
            ),
        ]
    );
    drop(exporter);
    assert_eq!(
        bind(&mut importer, importing_vm, imported, 0x2_0000),
        bound(0x2_0000),
        "the pages stay bound and bindable after the exporter closed"
    );
    assert_eq!(shares.release(SHARE), Ok(()));
    assert_eq!(released.take(), [], "the share held no export");
}

#[test]
fn an_object_on_the_host_is_shared_through_an_export_of_the_executor() {
    let Sessions {
        mut exporter,
        mut importer,
        shares,
        released,
    } = sessions();
    let object = exporter.create_host();
    exporter.forget_seen();
    exporter.export(object, SHARE).unwrap();
    let object_id = ObjectId::new(object).unwrap();
    assert_eq!(exporter.seen(), [RecordedRequest::Export(object_id)]);
    let imported = importer.import(SHARE).unwrap();
    let export = ExportId(object);
    assert_eq!(importer.seen(), [RecordedRequest::Import(export)]);
    drop(exporter);
    let vm = importer.vm();
    importer.forget_seen();
    importer.bind(vm, DRM_XE_VM_BIND_OP_MAP, imported, 0x8000, PAGE);
    let bound = RecordedRequest::Bind {
        runs: vec![],
        unmaps: std::iter::once(0x8000..0x9000).collect(),
        operations: 1,
    };
    assert_eq!(
        importer.seen(),
        [bound, RecordedRequest::Call(VM_BIND)],
        "the imported object binds on the host as an object of the importer"
    );
    assert_eq!(released.take(), []);
    assert_eq!(shares.release(SHARE), Ok(()));
    assert_eq!(released.take(), [export]);
}
