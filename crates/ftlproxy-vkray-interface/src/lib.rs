// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::fmt;
use std::mem::offset_of;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

pub const NO_HIT: u32 = u32::MAX;

pub const CULL_MASK: u8 = 0xff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Scene = 0,
    Materials = 1,
    Normals = 2,
    Pixels = 3,
}

impl Binding {
    pub const ALL: [Binding; 4] = [
        Binding::Scene,
        Binding::Materials,
        Binding::Normals,
        Binding::Pixels,
    ];

    #[must_use]
    pub const fn number(self) -> u32 {
        self as u32
    }

    fn glsl_name(self) -> &'static str {
        match self {
            Binding::Scene => "SCENE_BINDING",
            Binding::Materials => "MATERIALS_BINDING",
            Binding::Normals => "NORMALS_BINDING",
            Binding::Pixels => "PIXELS_BINDING",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissShader {
    Primary = 0,
    Shadow = 1,
}

impl MissShader {
    pub const ALL: [MissShader; 2] = [MissShader::Primary, MissShader::Shadow];

    #[must_use]
    pub const fn index(self) -> u32 {
        self as u32
    }

    fn glsl_names(self) -> [&'static str; 2] {
        match self {
            MissShader::Primary => ["PRIMARY_MISS", "PRIMARY_PAYLOAD"],
            MissShader::Shadow => ["SHADOW_MISS", "SHADOW_PAYLOAD"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Specialization {
    GroupWidth = 0,
    GroupHeight = 1,
}

impl Specialization {
    pub const ALL: [Specialization; 2] = [Specialization::GroupWidth, Specialization::GroupHeight];

    #[must_use]
    pub const fn id(self) -> u32 {
        self as u32
    }

    fn glsl_name(self) -> &'static str {
        match self {
            Specialization::GroupWidth => "GROUP_WIDTH_ID",
            Specialization::GroupHeight => "GROUP_HEIGHT_ID",
        }
    }
}

trait GlslType {
    const NAME: &'static str;
    const ALIGNMENT: usize;
    const SIZE: usize;
}

impl GlslType for f32 {
    const NAME: &'static str = "float";
    const ALIGNMENT: usize = 4;
    const SIZE: usize = 4;
}

impl GlslType for u32 {
    const NAME: &'static str = "uint";
    const ALIGNMENT: usize = 4;
    const SIZE: usize = 4;
}

impl GlslType for [f32; 3] {
    const NAME: &'static str = "vec3";
    const ALIGNMENT: usize = 16;
    const SIZE: usize = 12;
}

struct Member {
    name: &'static str,
    glsl_type: &'static str,
    alignment: usize,
    size: usize,
    offset: usize,
}

trait GlslStruct {
    const NAME: &'static str;
    const MEMBERS: &'static [Member];
}

macro_rules! glsl_struct {
    (
        $(#[$attribute:meta])*
        $visibility:vis struct $name:ident {
            $($(#[$member_attribute:meta])* $member_visibility:vis $member:ident: $type:ty,)*
        }
    ) => {
        $(#[$attribute])*
        $visibility struct $name {
            $($(#[$member_attribute])* $member_visibility $member: $type,)*
        }

        impl GlslStruct for $name {
            const NAME: &'static str = stringify!($name);
            const MEMBERS: &'static [Member] = &[$(Member {
                name: stringify!($member),
                glsl_type: <$type as GlslType>::NAME,
                alignment: <$type as GlslType>::ALIGNMENT,
                size: <$type as GlslType>::SIZE,
                offset: offset_of!($name, $member),
            },)*];
        }

        const _: () = assert!(
            has_std430_layout(<$name as GlslStruct>::MEMBERS, size_of::<$name>()),
            concat!("the Rust layout of `", stringify!($name), "` is its std430 layout"),
        );
    };
}

const fn has_std430_layout(members: &[Member], size: usize) -> bool {
    let mut end: usize = 0;
    let mut alignment: usize = 1;
    let mut index = 0;
    while index < members.len() {
        let member = &members[index];
        let offset = end.next_multiple_of(member.alignment);
        if member.offset != offset {
            return false;
        }
        end = offset + member.size;
        if member.alignment > alignment {
            alignment = member.alignment;
        }
        index += 1;
    }
    size == end.next_multiple_of(alignment)
}

glsl_struct! {
    #[repr(C)]
    #[derive(Clone, Copy, Debug, IntoBytes, Immutable)]
    pub struct View {
        pub origin: [f32; 3],
        pub ambient: f32,
        pub corner: [f32; 3],
        pub diffuse: f32,
        pub step_x: [f32; 3],
        pub shadow_offset: f32,
        pub step_y: [f32; 3],
        pub max_distance: f32,
        pub light: [f32; 3],
        pub width: u32,
        pub sky: [f32; 3],
        pub height: u32,
    }
}

glsl_struct! {
    #[repr(C)]
    #[derive(Debug, IntoBytes, Immutable)]
    pub struct Material {
        pub albedo: [f32; 3],
        pub first_normal: u32,
    }
}

glsl_struct! {
    #[repr(C, align(16))]
    #[derive(Clone, Copy, Debug, FromBytes, KnownLayout, Immutable)]
    pub struct Pixel {
        pub color: [f32; 3],
        pub instance: u32,
        pub primitive: u32,
        pub shadowed: u32,
    }
}

pub struct GlslDeclarations;

impl fmt::Display for GlslDeclarations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "// The interface between the shaders of ftlproxy-vkray and its Rust code, written by the"
        )?;
        writeln!(
            f,
            "// build script of ftlproxy-vkray from the definitions in ftlproxy-vkray-interface."
        )?;
        writeln!(f)?;
        writeln!(f, "const uint NO_HIT = {NO_HIT}u;")?;
        writeln!(f, "const uint CULL_MASK = {CULL_MASK}u;")?;
        for binding in Binding::ALL {
            writeln!(
                f,
                "const int {} = {};",
                binding.glsl_name(),
                binding.number()
            )?;
        }
        for miss in MissShader::ALL {
            let [index, payload] = miss.glsl_names();
            writeln!(f, "const uint {index} = {}u;", miss.index())?;
            writeln!(f, "const int {payload} = {};", miss.index())?;
        }
        for constant in Specialization::ALL {
            writeln!(f, "const int {} = {};", constant.glsl_name(), constant.id())?;
        }
        writeln!(f)?;
        write_struct::<Material>(f)?;
        writeln!(f)?;
        write_struct::<Pixel>(f)?;
        writeln!(f)?;
        write_push_constants::<View>(f, "view")
    }
}

fn write_struct<T: GlslStruct>(f: &mut fmt::Formatter<'_>) -> fmt::Result {
    writeln!(f, "struct {} {{", T::NAME)?;
    for member in T::MEMBERS {
        writeln!(f, "    {} {};", member.glsl_type, member.name)?;
    }
    writeln!(f, "}};")
}

fn write_push_constants<T: GlslStruct>(f: &mut fmt::Formatter<'_>, instance: &str) -> fmt::Result {
    writeln!(f, "layout(push_constant, std430) uniform {} {{", T::NAME)?;
    for member in T::MEMBERS {
        let Member {
            name,
            glsl_type,
            offset,
            ..
        } = member;
        writeln!(f, "    layout(offset = {offset}) {glsl_type} {name};")?;
    }
    writeln!(f, "}} {instance};")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member<T: GlslType>(offset: usize) -> Member {
        Member {
            name: "member",
            glsl_type: T::NAME,
            alignment: T::ALIGNMENT,
            size: T::SIZE,
            offset,
        }
    }

    #[test]
    fn a_vec3_after_a_scalar_starts_at_the_next_multiple_of_16_bytes() {
        let scalar_first = [member::<u32>(0), member::<[f32; 3]>(16)];
        assert!(has_std430_layout(&scalar_first, 32));
        let packed = [member::<u32>(0), member::<[f32; 3]>(4)];
        assert!(!has_std430_layout(&packed, 16));
        let scalar_after = [member::<[f32; 3]>(0), member::<f32>(12)];
        assert!(has_std430_layout(&scalar_after, 16));
        assert!(!has_std430_layout(&scalar_after, 20));
    }

    glsl_struct! {
        #[repr(C)]
        struct Probe {
            direction: [f32; 3],
            count: u32,
        }
    }

    struct Written(fn(&mut fmt::Formatter<'_>) -> fmt::Result);

    impl fmt::Display for Written {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            (self.0)(f)
        }
    }

    #[test]
    fn a_structure_is_declared_with_its_members_and_push_constants_with_their_offsets() {
        let declared = Written(write_struct::<Probe>).to_string();
        assert_eq!(
            declared,
            "struct Probe {\n    vec3 direction;\n    uint count;\n};\n"
        );
        let pushed = Written(|f| write_push_constants::<Probe>(f, "probe")).to_string();
        assert_eq!(
            pushed,
            "layout(push_constant, std430) uniform Probe {\n    layout(offset = 0) vec3 direction;\n    layout(offset = 12) uint count;\n} probe;\n"
        );
    }
}
