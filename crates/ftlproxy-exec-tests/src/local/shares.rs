// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_exec_local::Exports;
use ftlproxy_executor::Session;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{ExportId, ObjectId};
use ftlproxy_wire::{Errno, SessionId};

use super::bytes::{read, write};
use super::{LocalSession, SIZE, call, create, create_vm, no_extensions, session_sharing_exports};
use crate::fake::FakeNode;

struct Sharing {
    node: Arc<FakeNode>,
    exports: Arc<Exports>,
    exporter: LocalSession,
    importer: LocalSession,
}

/// Two sessions on two files of one device, with the exports of one executor.
fn sharing() -> Sharing {
    let node = Arc::new(FakeNode::without_queries());
    let other_file = Arc::new(node.sibling());
    let exports = Arc::new(Exports::default());
    let (exporter, _) = session_sharing_exports(&node, SessionId(1), exports.clone());
    let (importer, _) = session_sharing_exports(&other_file, SessionId(2), exports.clone());
    Sharing {
        node,
        exports,
        exporter,
        importer,
    }
}

fn id(object: u32) -> ObjectId {
    ObjectId::new(object).unwrap()
}

fn export(session: &mut LocalSession, object: u32) -> Result<ExportId, Errno> {
    session.export(id(object)).map_err(|error| error.errno())
}

fn import(session: &mut LocalSession, export: ExportId) -> Result<u32, Errno> {
    session
        .import(export)
        .map(ObjectId::get)
        .map_err(|error| error.errno())
}

fn close(session: &mut LocalSession, object: u32) {
    let close = GemCloseArgs {
        handle: object,
        pad: 0,
    };
    let _closed = call(session, DRM_IOCTL_GEM_CLOSE, &close, &[]).unwrap();
}

#[test]
fn an_import_holds_the_bytes_and_size_of_an_object_whose_exporting_session_closed() {
    let Sharing {
        mut exporter,
        mut importer,
        ..
    } = sharing();
    let object = create(&mut exporter);
    let end = u64::from(SIZE) - 3;
    write(&mut exporter, object, end, &[1, 2, 3]).unwrap();
    let shared = export(&mut exporter, object).unwrap();
    close(&mut exporter, object);
    drop(exporter);
    let imported = import(&mut importer, shared).unwrap();
    assert_eq!(read(&mut importer, imported, end, 3), Ok(vec![1, 2, 3]));
    assert_eq!(
        read(&mut importer, imported, end, 4),
        Err(Errno::EINVAL),
        "the import ends where the object ends"
    );
}

#[test]
fn a_session_that_holds_the_object_already_refuses_its_import_and_keeps_its_handle() {
    let Sharing {
        node,
        mut exporter,
        mut importer,
        ..
    } = sharing();
    let object = create(&mut exporter);
    let shared = export(&mut exporter, object).unwrap();
    assert_eq!(import(&mut exporter, shared), Err(Errno::EEXIST));
    let imported = import(&mut importer, shared).unwrap();
    assert_eq!(import(&mut importer, shared), Err(Errno::EEXIST));
    assert_eq!(node.state().closed, [0_u32; 0]);
    write(&mut exporter, object, 0, &[9]).unwrap();
    assert_eq!(read(&mut importer, imported, 0, 1), Ok(vec![9]));
}

#[test]
fn a_released_export_imports_nowhere() {
    let Sharing {
        exports,
        mut exporter,
        mut importer,
        ..
    } = sharing();
    let object = create(&mut exporter);
    let shared = export(&mut exporter, object).unwrap();
    assert_eq!(exports.release(shared), Ok(()));
    assert_eq!(import(&mut importer, shared), Err(Errno::ENOENT));
    assert_eq!(exports.release(shared), Err(Errno::ENOENT));
}

#[test]
fn an_object_private_to_a_vm_exports_nowhere() {
    let Sharing {
        node, mut exporter, ..
    } = sharing();
    let vm = create_vm(&mut exporter, 0);
    let private = DrmXeGemCreate {
        size: SIZE.into(),
        placement: 1,
        cpu_caching: 1,
        vm_id: vm,
        ..Default::default()
    };
    let private = call(
        &mut exporter,
        DRM_IOCTL_XE_GEM_CREATE,
        &private,
        &no_extensions(),
    )
    .unwrap()
    .handle;
    assert_eq!(export(&mut exporter, private), Err(Errno::EPERM));
    assert_eq!(node.state().exported, [0_u32; 0]);
    let object = create(&mut exporter);
    let _shared = export(&mut exporter, object).unwrap();
    assert_eq!(node.state().exported.len(), 1);
}
