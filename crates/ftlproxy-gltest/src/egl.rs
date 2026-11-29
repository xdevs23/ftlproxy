// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::{CStr, OsStr, c_char, c_void};
use std::marker::PhantomData;
use std::mem;
use std::ops::Deref;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use khronos_egl as egl;

use crate::error::GlTestError;
use crate::report::Step;

// The tokens of extensions that khronos-egl does not define, each from the section "New Tokens" of
// the extension in the Khronos registry, checked on 2026-10-27, and with the same values in
// eglext.h of Mesa, generated from the registry at revision 20231215.

/// `EGL_PLATFORM_SURFACELESS_MESA` of
/// <https://registry.khronos.org/EGL/extensions/MESA/EGL_MESA_platform_surfaceless.txt>.
const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
/// `EGL_DEVICE_EXT` of <https://registry.khronos.org/EGL/extensions/EXT/EGL_EXT_device_query.txt>.
const DEVICE_EXT: egl::Int = 0x322C;
/// `EGL_DRM_RENDER_NODE_FILE_EXT` of
/// <https://registry.khronos.org/EGL/extensions/EXT/EGL_EXT_device_drm_render_node.txt>.
const DRM_RENDER_NODE_FILE_EXT: egl::Int = 0x3377;

type QueryDisplayAttrib =
    unsafe extern "system" fn(egl::EGLDisplay, egl::Int, *mut egl::Attrib) -> egl::Boolean;
type QueryDeviceString = unsafe extern "system" fn(*mut c_void, egl::Int) -> *const c_char;

pub struct Display {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    handle: egl::Display,
    terminated: bool,
}

impl Display {
    /// # Errors
    ///
    /// Fails when EGL cannot be loaded, lacks the surfaceless platform, or cannot initialize.
    pub fn open() -> Result<Display, GlTestError> {
        // SAFETY: khronos-egl loads a library only through this unsafe function, and the tool
        // does not link EGL at build time. The library is libEGL.so.1, the EGL of libglvnd in the
        // closure of the guest, which has every EGL 1.5 function that the instance requires.
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
            .map_err(GlTestError::LoadEgl)?;
        // SAFETY: khronos-egl offers this call only as unsafe. EGL_MESA_platform_surfaceless
        // requires EGL_DEFAULT_DISPLAY as the native display, and the attribute list is empty.
        let display = unsafe {
            egl.get_platform_display(
                PLATFORM_SURFACELESS_MESA,
                egl::DEFAULT_DISPLAY,
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(egl_call(Step::Display))?;
        let _version_that_loading_egl_1_5_already_required = egl
            .initialize(display)
            .map_err(egl_call(Step::Initialize))?;
        Ok(Display {
            egl,
            handle: display,
            terminated: false,
        })
    }

    /// # Errors
    ///
    /// Fails when EGL lacks the device queries or a render node.
    pub fn render_node(&self) -> Result<PathBuf, GlTestError> {
        let query_attrib = self.function("eglQueryDisplayAttribEXT")?;
        // SAFETY: EGL returns every function untyped, and a call needs its type.
        // EGL_EXT_device_query defines the function of this name with the parameters and the
        // result of `QueryDisplayAttrib`, as eglext.h of Mesa declares it.
        let query_attrib =
            unsafe { mem::transmute::<extern "system" fn(), QueryDisplayAttrib>(query_attrib) };
        let query_string = self.function("eglQueryDeviceStringEXT")?;
        // SAFETY: as for `query_attrib`, with the type `QueryDeviceString`.
        let query_string =
            unsafe { mem::transmute::<extern "system" fn(), QueryDeviceString>(query_string) };

        let mut device: egl::Attrib = 0;
        // SAFETY: an extension function is only callable through its pointer. The display is
        // initialized while `self` exists, and `device` is a place for one attribute.
        let found = unsafe { query_attrib(self.handle.as_ptr(), DEVICE_EXT, &raw mut device) };
        if found != egl::TRUE {
            return Err(self
                .egl
                .get_error()
                .map_or(GlTestError::MissingRenderNode, egl_call(Step::Device)));
        }
        let device = ptr::with_exposed_provenance_mut(device);
        // SAFETY: as for `query_attrib`. The device of an initialized display is valid until the
        // display is terminated, which only `terminate` does, and
        // EGL_EXT_device_drm_render_node defines the name.
        let node = unsafe { query_string(device, DRM_RENDER_NODE_FILE_EXT) };
        if node.is_null() {
            return Err(GlTestError::MissingRenderNode);
        }
        // SAFETY: EGL_EXT_device_query defines the result as a static string that ends with a
        // zero, and the pointer is not null.
        let node = unsafe { CStr::from_ptr(node) };
        Ok(PathBuf::from(OsStr::from_bytes(node.to_bytes())))
    }

    fn function(&self, name: &'static str) -> Result<extern "system" fn(), GlTestError> {
        (self.egl.get_proc_address(name)).ok_or(GlTestError::MissingFunction(name))
    }

    /// # Errors
    ///
    /// Fails when EGL has no config that renders OpenGL, or a call fails.
    pub fn create_context(self) -> Result<Surfaceless, GlTestError> {
        self.egl
            .bind_api(egl::OPENGL_API)
            .map_err(egl_call(Step::BindApi))?;
        let config = self
            .egl
            .choose_first_config(
                self.handle,
                &[
                    egl::SURFACE_TYPE,
                    egl::PBUFFER_BIT,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_BIT,
                    egl::NONE,
                ],
            )
            .map_err(egl_call(Step::Config))?
            .ok_or(GlTestError::MissingConfig)?;
        let context = self
            .egl
            .create_context(
                self.handle,
                config,
                None,
                &[
                    egl::CONTEXT_MAJOR_VERSION,
                    4,
                    egl::CONTEXT_MINOR_VERSION,
                    6,
                    egl::CONTEXT_OPENGL_PROFILE_MASK,
                    egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                    egl::NONE,
                ],
            )
            .map_err(egl_call(Step::Context))?;
        let surfaceless = Surfaceless {
            display: self,
            context: Some(context),
        };
        let display = &surfaceless.display;
        (display.egl)
            .make_current(display.handle, None, None, Some(context))
            .map_err(egl_call(Step::MakeCurrent))?;
        Ok(surfaceless)
    }

    fn terminate(&mut self) -> Result<(), GlTestError> {
        if mem::replace(&mut self.terminated, true) {
            return Ok(());
        }
        (self.egl.terminate(self.handle)).map_err(egl_call(Step::Teardown))
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        if let Err(error) = self.terminate() {
            eprintln!("ftlproxy-gltest: {error:?}");
        }
    }
}

pub struct Surfaceless {
    display: Display,
    context: Option<egl::Context>,
}

impl Surfaceless {
    #[must_use]
    pub fn load_gl(&self) -> CurrentGl<'_> {
        let loader = |name: &str| {
            (self.display.egl.get_proc_address(name))
                .map_or(ptr::null(), |function| function as *const c_void)
        };
        // SAFETY: glow creates its functions only through this unsafe call. The context is
        // current on this thread, as `Display::create_context` makes it, and the loader returns
        // the address of each function as EGL has it, or null.
        let gl = unsafe { glow::Context::from_loader_function(loader) };
        CurrentGl {
            gl,
            _surfaceless: PhantomData,
        }
    }

    /// # Errors
    ///
    /// Fails when one of the EGL calls fails.
    pub fn close(mut self) -> Result<(), GlTestError> {
        self.release()?;
        self.display.terminate()
    }

    fn release(&mut self) -> Result<(), GlTestError> {
        let Some(context) = self.context.take() else {
            return Ok(());
        };
        let Display { egl, handle, .. } = &self.display;
        egl.make_current(*handle, None, None, None)
            .map_err(egl_call(Step::Teardown))?;
        egl.destroy_context(*handle, context)
            .map_err(egl_call(Step::Teardown))
    }
}

impl Drop for Surfaceless {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!("ftlproxy-gltest: {error:?}");
        }
    }
}

pub struct CurrentGl<'s> {
    gl: glow::Context,
    _surfaceless: PhantomData<&'s Surfaceless>,
}

impl Deref for CurrentGl<'_> {
    type Target = glow::Context;

    fn deref(&self) -> &glow::Context {
        &self.gl
    }
}

fn egl_call(step: Step) -> impl FnOnce(egl::Error) -> GlTestError {
    move |source| GlTestError::Egl { step, source }
}
