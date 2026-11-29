// SPDX-License-Identifier: GPL-3.0-only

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
