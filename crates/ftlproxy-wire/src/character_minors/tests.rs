// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use crate::WireError;

use super::CharacterMinors;

#[test]
fn each_character_device_has_the_minor_at_its_index() {
    let minors = CharacterMinors::from_minors([7, 3]);
    assert!(minors.minors().eq([7, 3]));
    assert_eq!(
        CharacterMinors::new(minors.bytes()).map(|read| read.minors().eq([7, 3])),
        Ok(true)
    );
}

#[test]
fn bytes_that_are_not_a_whole_number_of_minors_are_malformed() {
    assert_eq!(
        CharacterMinors::new(&[0_u8; 5][..]),
        Err(WireError::Malformed)
    );
    assert_eq!(
        CharacterMinors::new(&[][..]).map(|none| none.minors().count()),
        Ok(0)
    );
}
