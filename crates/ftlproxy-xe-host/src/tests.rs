// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_host_driver::bind::BindError;
use ftlproxy_wire::session::SessionVm;

use crate::bind::created_vm;

use super::*;

#[test]
fn the_busy_cycles_of_xe_name_each_engine_class_and_keep_any_other_name() {
    let class = |class| CountedEngine::Class(CountedClass::try_from(class).unwrap());
    for (name, engine) in [
        ("rcs", EngineClass::Render),
        ("bcs", EngineClass::Copy),
        ("vcs", EngineClass::VideoDecode),
        ("vecs", EngineClass::VideoEnhance),
        ("ccs", EngineClass::Compute),
    ] {
        assert_eq!(XeHost.counted_engine(name), class(engine), "{name}");
    }
    let other = CountedEngine::Unknown("other".to_owned());
    assert_eq!(XeHost.counted_engine("other"), other);
}

#[test]
fn a_bind_into_an_implicit_vm_of_the_file_is_refused_since_xe_files_have_none() {
    let created = ftlproxy_wire::session::VmId::new(7).unwrap();
    assert_eq!(created_vm(SessionVm::Created(created)), Ok(7));
    let refused = Err(BindError::Refused(Errno::EINVAL));
    assert_eq!(created_vm(SessionVm::OfFile), refused);
}
