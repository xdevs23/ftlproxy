// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use super::*;

#[test]
fn every_session_file_survives_the_wire() {
    for file in [
        SessionFile::Render,
        SessionFile::Character(0),
        SessionFile::Character(u8::MAX),
    ] {
        assert_eq!(SessionFile::try_from(SessionFileBody::from(file)), Ok(file));
    }
}

#[test]
fn an_index_beyond_the_character_devices_that_a_vendor_can_have_is_malformed() {
    let body = SessionFileBody {
        file: u32::from(u8::MAX) + 2,
    };
    assert_eq!(SessionFile::try_from(body), Err(WireError::Malformed));
}
