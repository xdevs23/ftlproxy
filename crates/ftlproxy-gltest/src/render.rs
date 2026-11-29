// SPDX-License-Identifier: GPL-3.0-only

use glow::HasContext;

use crate::egl::CurrentGl;
use crate::error::GlTestError;
use crate::report::{Gl, Step};
use crate::scene::{self, BACKGROUND, HEIGHT, Image, PALETTE_SIZE, QUADS, Shading, WIDTH};

struct Shader {
    kind: u32,
    file: &'static str,
    source: &'static str,
}

macro_rules! shader {
    ($kind:ident, $file:literal) => {
        Shader {
            kind: glow::$kind,
            file: $file,
            source: include_str!(concat!("../shaders/", $file)),
        }
    };
}

const VERTEX: Shader = shader!(VERTEX_SHADER, "scene.vert");
const FLAT: Shader = shader!(FRAGMENT_SHADER, "flat.frag");
const TEXTURE: Shader = shader!(FRAGMENT_SHADER, "texture.frag");
const GRADIENT: Shader = shader!(FRAGMENT_SHADER, "gradient.frag");

const PALETTE_UNIT: u8 = 0;

const RGBA8: i32 = glow::RGBA8.cast_signed();
const NEAREST: i32 = glow::NEAREST.cast_signed();

fn failed(step: Step) -> impl FnOnce(String) -> GlTestError {
    move |message| GlTestError::GlCall { step, message }
}

fn check_error(gl: &CurrentGl<'_>, step: Step) -> Result<(), GlTestError> {
    // SAFETY: glow offers the call only as unsafe. The context is current, as `CurrentGl`
    // guarantees.
    match unsafe { gl.get_error() } {
        glow::NO_ERROR => Ok(()),
        code => Err(GlTestError::Gl { step, code }),
    }
}

#[must_use]
pub fn describe(gl: &CurrentGl<'_>) -> Gl {
    // SAFETY: glow offers the call only as unsafe. The context is current, and a current context
    // has a renderer string, so glow does not panic on a null string.
    let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
    // SAFETY: glow offers the call only as unsafe, and the conditions are as for the renderer, with
    // the version string.
    let version = unsafe { gl.get_parameter_string(glow::VERSION) };
    Gl { renderer, version }
}

/// # Errors
///
/// Fails when the framebuffer is incomplete, a program does not build, or OpenGL raises an error.
pub fn render(gl: &CurrentGl<'_>) -> Result<Image, GlTestError> {
    create_target(gl)?;
    let programs = Programs::build(gl)?;
    upload_palette(gl)?;
    draw(gl, &programs)?;
    read_back(gl)
}

fn create_target(gl: &CurrentGl<'_>) -> Result<(), GlTestError> {
    let (width, height) = (i32::from(WIDTH), i32::from(HEIGHT));
    // SAFETY: glow offers the call only as unsafe. The context is current.
    let framebuffer = unsafe { gl.create_framebuffer() }.map_err(failed(Step::Target))?;
    // SAFETY: glow offers the call only as unsafe. The context is current, and the framebuffer was
    // created in it.
    unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer)) };
    for (format, attachment) in [
        (glow::RGBA8, glow::COLOR_ATTACHMENT0),
        (glow::DEPTH_COMPONENT24, glow::DEPTH_ATTACHMENT),
    ] {
        // SAFETY: glow offers the call only as unsafe. The context is current.
        let renderbuffer = unsafe { gl.create_renderbuffer() }.map_err(failed(Step::Target))?;
        // SAFETY: glow offers the call only as unsafe. The context is current, and the renderbuffer
        // was created in it.
        unsafe { gl.bind_renderbuffer(glow::RENDERBUFFER, Some(renderbuffer)) };
        // SAFETY: glow offers the call only as unsafe. The context is current, and the renderbuffer
        // is bound.
        unsafe { gl.renderbuffer_storage(glow::RENDERBUFFER, format, width, height) };
        // SAFETY: glow offers the call only as unsafe. The context is current, and the framebuffer
        // and the renderbuffer are bound.
        unsafe {
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                attachment,
                glow::RENDERBUFFER,
                Some(renderbuffer),
            );
        }
    }
    // SAFETY: glow offers the call only as unsafe. The context is current, and the framebuffer is
    // bound.
    let status = unsafe { gl.check_framebuffer_status(glow::FRAMEBUFFER) };
    if status != glow::FRAMEBUFFER_COMPLETE {
        return Err(GlTestError::Incomplete { status });
    }
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.viewport(0, 0, width, height) };
    check_error(gl, Step::Target)
}

struct Program {
    handle: glow::Program,
    rect: glow::UniformLocation,
    depth: glow::UniformLocation,
    target_size: glow::UniformLocation,
}

impl Program {
    fn link(gl: &CurrentGl<'_>, fragment: &Shader) -> Result<Program, GlTestError> {
        // SAFETY: glow offers the call only as unsafe. The context is current.
        let handle = unsafe { gl.create_program() }.map_err(failed(Step::Program))?;
        for shader in [&VERTEX, fragment] {
            let compiled = compile(gl, shader)?;
            // SAFETY: glow offers the call only as unsafe. The context is current, and the program
            // and the shader were created in it.
            unsafe { gl.attach_shader(handle, compiled) };
            // SAFETY: glow offers the call only as unsafe, and the conditions are as for the
            // attach. OpenGL deletes an attached shader only with its program.
            unsafe { gl.delete_shader(compiled) };
        }
        // SAFETY: glow offers the call only as unsafe. The context is current, and the program was
        // created in it.
        unsafe { gl.link_program(handle) };
        // SAFETY: glow offers the call only as unsafe, and the conditions are as for the link.
        if !unsafe { gl.get_program_link_status(handle) } {
            // SAFETY: glow offers the call only as unsafe, and the conditions are as for the link.
            let log = unsafe { gl.get_program_info_log(handle) };
            return Err(GlTestError::Link {
                fragment: fragment.file,
                log,
            });
        }
        Ok(Program {
            handle,
            rect: locate(gl, handle, "rect_left_bottom_right_top")?,
            depth: locate(gl, handle, "depth_zero_near_one_far")?,
            target_size: locate(gl, handle, "target_size")?,
        })
    }
}

fn compile(gl: &CurrentGl<'_>, shader: &Shader) -> Result<glow::Shader, GlTestError> {
    // SAFETY: glow offers the call only as unsafe. The context is current.
    let compiled = unsafe { gl.create_shader(shader.kind) }.map_err(failed(Step::Program))?;
    // SAFETY: glow offers the call only as unsafe. The context is current, the shader was created
    // in it, and glow passes the length of the source, which therefore does not need a zero at its
    // end.
    unsafe { gl.shader_source(compiled, shader.source) };
    // SAFETY: glow offers the call only as unsafe. The context is current, and the shader was
    // created in it.
    unsafe { gl.compile_shader(compiled) };
    // SAFETY: glow offers the call only as unsafe, and the conditions are as for the compile.
    if !unsafe { gl.get_shader_compile_status(compiled) } {
        // SAFETY: glow offers the call only as unsafe, and the conditions are as for the compile.
        let log = unsafe { gl.get_shader_info_log(compiled) };
        return Err(GlTestError::Compile {
            shader: shader.file,
            log,
        });
    }
    Ok(compiled)
}

fn locate(
    gl: &CurrentGl<'_>,
    program: glow::Program,
    name: &'static str,
) -> Result<glow::UniformLocation, GlTestError> {
    // SAFETY: glow offers the call only as unsafe. The context is current, and the program is
    // linked in it.
    unsafe { gl.get_uniform_location(program, name) }.ok_or(GlTestError::MissingUniform(name))
}

struct Programs {
    flat: Program,
    flat_color: glow::UniformLocation,
    texture: Program,
    gradient: Program,
}

impl Programs {
    fn build(gl: &CurrentGl<'_>) -> Result<Programs, GlTestError> {
        let flat = Program::link(gl, &FLAT)?;
        let flat_color = locate(gl, flat.handle, "flat_color")?;
        let texture = Program::link(gl, &TEXTURE)?;
        let palette = locate(gl, texture.handle, "palette")?;
        // SAFETY: glow offers the call only as unsafe. The context is current, and the location is
        // that of a sampler in the program.
        unsafe {
            gl.program_uniform_1_i32(texture.handle, Some(&palette), i32::from(PALETTE_UNIT));
        }
        Ok(Programs {
            flat,
            flat_color,
            texture,
            gradient: Program::link(gl, &GRADIENT)?,
        })
    }

    fn of(&self, shading: Shading) -> &Program {
        match shading {
            Shading::Flat(_) => &self.flat,
            Shading::Texture => &self.texture,
            Shading::Gradient => &self.gradient,
        }
    }
}

fn upload_palette(gl: &CurrentGl<'_>) -> Result<(), GlTestError> {
    let size = i32::from(PALETTE_SIZE);
    let texels = scene::palette();
    // SAFETY: glow offers the call only as unsafe. The context is current.
    let texture = unsafe { gl.create_texture() }.map_err(failed(Step::Palette))?;
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.active_texture(glow::TEXTURE0 + u32::from(PALETTE_UNIT)) };
    // SAFETY: glow offers the call only as unsafe. The context is current, and the texture was
    // created in it.
    unsafe { gl.bind_texture(glow::TEXTURE_2D, Some(texture)) };
    // SAFETY: glow offers the call only as unsafe. The context is current, a texture is bound, and
    // the texels are `size` rows of `size` RGBA texels, as `palette` builds them. A row of 16 bytes
    // is a multiple of the unpack alignment of 4.
    unsafe {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            RGBA8,
            size,
            size,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(texels.as_flattened())),
        );
    }
    for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
        // SAFETY: glow offers the call only as unsafe. The context is current, and a texture is
        // bound.
        unsafe { gl.tex_parameter_i32(glow::TEXTURE_2D, filter, NEAREST) };
    }
    check_error(gl, Step::Palette)
}

fn normalized(channel: u8) -> f32 {
    f32::from(channel) / 255.0
}

fn bind_empty_vertex_array(gl: &CurrentGl<'_>) -> Result<(), GlTestError> {
    // SAFETY: glow offers the call only as unsafe. The context is current.
    let empty_vertex_array = unsafe { gl.create_vertex_array() }.map_err(failed(Step::Draw))?;
    // SAFETY: glow offers the call only as unsafe. The context is current, and the vertex array was
    // created in it.
    unsafe { gl.bind_vertex_array(Some(empty_vertex_array)) };
    Ok(())
}

fn draw(gl: &CurrentGl<'_>, programs: &Programs) -> Result<(), GlTestError> {
    let [red, green, blue, alpha] = BACKGROUND.map(normalized);
    bind_empty_vertex_array(gl)?;
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.disable(glow::DITHER) };
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.enable(glow::DEPTH_TEST) };
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.depth_func(glow::LESS) };
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.clear_color(red, green, blue, alpha) };
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.clear_depth_f32(1.0) };
    // SAFETY: glow offers the call only as unsafe. The context is current, and the framebuffer is
    // bound.
    unsafe { gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT) };
    for quad in &QUADS {
        let program = programs.of(quad.shading);
        // SAFETY: glow offers the call only as unsafe. The context is current, and the program is
        // linked in it.
        unsafe { gl.use_program(Some(program.handle)) };
        if let Shading::Flat(color) = quad.shading {
            // SAFETY: glow offers the call only as unsafe. The context is current, and the location
            // is that of a vec4 of the program in use, which is `programs.flat`.
            unsafe { gl.uniform_4_f32_slice(Some(&programs.flat_color), &color.map(normalized)) };
        }
        // SAFETY: glow offers the call only as unsafe. The context is current, and the location is
        // that of a vec2 of the program in use.
        unsafe {
            gl.uniform_2_f32(
                Some(&program.target_size),
                f32::from(WIDTH),
                f32::from(HEIGHT),
            );
        }
        // SAFETY: glow offers the call only as unsafe. The context is current, and the location is
        // that of a vec4 of the program in use.
        unsafe {
            gl.uniform_4_f32(
                Some(&program.rect),
                f32::from(quad.left),
                f32::from(quad.bottom),
                f32::from(quad.right),
                f32::from(quad.top),
            );
        }
        // SAFETY: glow offers the call only as unsafe. The context is current, and the location is
        // that of a float of the program in use.
        unsafe { gl.uniform_1_f32(Some(&program.depth), quad.depth) };
        // SAFETY: glow offers the call only as unsafe. The context is current, a program and the
        // empty vertex array are bound, and the draw does not read a buffer.
        unsafe { gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4) };
    }
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.finish() };
    check_error(gl, Step::Draw)
}

fn read_back(gl: &CurrentGl<'_>) -> Result<Image, GlTestError> {
    let mut image = Image::filled([0; 4]);
    // SAFETY: glow offers the call only as unsafe. The context is current.
    unsafe { gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1) };
    // SAFETY: glow offers the call only as unsafe. The context is current, and the image has 4
    // bytes for each of the WIDTH by HEIGHT pixels written by the read as RGBA bytes, row after row
    // with the alignment of 1 set above.
    unsafe {
        gl.read_pixels(
            0,
            0,
            i32::from(WIDTH),
            i32::from(HEIGHT),
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(image.bytes_mut())),
        );
    }
    check_error(gl, Step::Read)?;
    Ok(image)
}
