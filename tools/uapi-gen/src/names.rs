// SPDX-License-Identifier: GPL-3.0-only

use bindgen::callbacks::{FieldInfo, ItemInfo, ItemKind, ParseCallbacks};

/// Names the types in upper camel case and the fields in snake case, as Rust names them.
#[derive(Debug)]
pub(crate) struct RustNames;

impl ParseCallbacks for RustNames {
    fn item_name(&self, item: ItemInfo) -> Option<String> {
        (item.kind == ItemKind::Type).then(|| upper_camel_case(item.name))
    }

    fn field_name(&self, field: FieldInfo) -> Option<String> {
        Some(snake_case(field.field_name))
    }
}

pub(crate) fn alias_name(command: &str) -> String {
    upper_camel_case(command)
}

pub(crate) fn upper_camel_case(name: &str) -> String {
    name.split('_')
        .filter_map(|part| {
            let mut characters = part.chars();
            let first = characters.next()?;
            Some(
                first
                    .to_uppercase()
                    .chain(characters.flat_map(char::to_lowercase)),
            )
        })
        .flatten()
        .collect()
}

pub(crate) fn snake_case(name: &str) -> String {
    let characters: Vec<char> = name.chars().collect();
    let mut snake = String::with_capacity(name.len());
    for (index, &character) in characters.iter().enumerate() {
        let previous = index
            .checked_sub(1)
            .and_then(|before| characters.get(before));
        let next = characters.get(index + 1);
        let plural_of_run = next == Some(&'s')
            && characters
                .get(index + 2)
                .is_none_or(|after| !after.is_lowercase());
        let starts_word = character.is_uppercase()
            && previous.is_some_and(|previous| {
                previous.is_lowercase()
                    || previous.is_ascii_digit()
                    || (previous.is_uppercase()
                        && next.is_some_and(|next| next.is_lowercase())
                        && !plural_of_run)
            });
        if starts_word {
            snake.push('_');
        }
        snake.extend(character.to_lowercase());
    }
    snake
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_struct_name_has_each_part_capitalized() {
        assert_eq!(upper_camel_case("drm_xe_gem_create"), "DrmXeGemCreate");
    }

    #[test]
    fn a_command_name_has_each_part_in_lower_case_after_its_first_letter() {
        assert_eq!(upper_camel_case("DRM_IOCTL_XE_VM_BIND"), "DrmIoctlXeVmBind");
    }

    #[test]
    fn underscores_around_a_part_do_not_remain() {
        assert_eq!(upper_camel_case("__u32"), "U32");
        assert_eq!(
            upper_camel_case("drm_xe_vm_bind__bindgen_ty_1"),
            "DrmXeVmBindBindgenTy1"
        );
    }

    #[test]
    fn a_lower_camel_case_name_has_an_underscore_before_each_upper_case_letter() {
        assert_eq!(
            snake_case("zeDevicePciGetPropertiesExt"),
            "ze_device_pci_get_properties_ext"
        );
        assert_eq!(snake_case("groupCountX"), "group_count_x");
    }

    #[test]
    fn a_run_of_upper_case_letters_is_one_word() {
        assert_eq!(snake_case("UUID"), "uuid");
        assert_eq!(snake_case("pUUID"), "p_uuid");
    }

    #[test]
    fn the_last_upper_case_letter_of_a_run_before_a_lower_case_one_starts_a_word() {
        assert_eq!(snake_case("physicalEUSimdWidth"), "physical_eu_simd_width");
        assert_eq!(snake_case("pUUIDValue"), "p_uuid_value");
    }

    #[test]
    fn the_plural_s_of_a_run_of_upper_case_letters_stays_in_its_word() {
        assert_eq!(snake_case("numEUsPerSubslice"), "num_eus_per_subslice");
        assert_eq!(snake_case("numEUs"), "num_eus");
        assert_eq!(snake_case("pUUIDsValid"), "p_uuids_valid");
    }
}
