//! Import the two DRM PRIME layers into the current EGL context. No EGL
//! handles cross threads. Texture siblings keep images alive after destroy.
use eframe::glow::{self, HasContext};
use libloading::Library;
use rivplayer::engine::DmaFrame;
use std::ffi::{CStr, c_void};

type Handle = *mut c_void;
type Current = unsafe extern "C" fn() -> Handle;
type Create = unsafe extern "C" fn(Handle, Handle, u32, Handle, *const i32) -> Handle;
type Destroy = unsafe extern "C" fn(Handle, Handle) -> u32;
type Bind = unsafe extern "C" fn(u32, Handle);
pub(super) struct Importer {
    pub node: Option<u16>,
    _lib: Library,
    current: Current,
    create: Create,
    destroy: Destroy,
    bind: Bind,
}
impl Importer {
    pub fn new(gl: &glow::Context) -> Option<Self> {
        if !gl.supported_extensions().contains("GL_OES_EGL_image") {
            return None;
        }
        // SAFETY: resolve the EGL ABI on the current rendering thread. GLX,
        // software drivers and unsupported extension sets retain CPU upload.
        unsafe {
            let lib = Library::new("libEGL.so.1").ok()?;
            let current = *lib.get::<Current>(b"eglGetCurrentDisplay\0").ok()?;
            let display = current();
            if display.is_null() {
                return None;
            }
            let query = lib
                .get::<unsafe extern "C" fn(Handle, i32) -> *const libc::c_char>(
                    b"eglQueryString\0",
                )
                .ok()?;
            let extensions = query(display, 0x3055);
            if extensions.is_null()
                || !CStr::from_ptr(extensions)
                    .to_bytes()
                    .split(|b| *b == b' ')
                    .any(|e| e == b"EGL_EXT_image_dma_buf_import")
            {
                return None;
            }
            let proc = lib
                .get::<unsafe extern "C" fn(*const libc::c_char) -> Handle>(b"eglGetProcAddress\0")
                .ok()?;
            let create = proc(c"eglCreateImageKHR".as_ptr());
            let destroy = proc(c"eglDestroyImageKHR".as_ptr());
            let bind = proc(c"glEGLImageTargetTexture2DOES".as_ptr());
            if create.is_null() || destroy.is_null() || bind.is_null() {
                return None;
            }
            // A GPU-specific tiling modifier cannot in general be imported
            // by another GPU, even if both use the same Mesa driver.
            let node = (|| {
                let query_device = proc(c"eglQueryDisplayAttribEXT".as_ptr());
                let query_string = proc(c"eglQueryDeviceStringEXT".as_ptr());
                if query_device.is_null() || query_string.is_null() {
                    return None;
                }
                let device = std::mem::transmute::<
                    Handle,
                    unsafe extern "C" fn(Handle, i32, *mut isize) -> u32,
                >(query_device);
                let name = std::mem::transmute::<
                    Handle,
                    unsafe extern "C" fn(Handle, i32) -> *const libc::c_char,
                >(query_string);
                let mut id = 0;
                if device(display, 0x322c, &mut id) == 0 || id == 0 {
                    return None;
                }
                let path = name(id as Handle, 0x3377);
                if path.is_null() {
                    return None;
                }
                CStr::from_ptr(path)
                    .to_str()
                    .ok()?
                    .strip_prefix("/dev/dri/renderD")?
                    .parse()
                    .ok()
            })();
            // With Mesa PRIME offload EGL may identify the display GPU,
            // not the render GPU. Honor the selected alternate render node.
            let node = match std::env::var("DRI_PRIME").as_deref() {
                Ok("1") if rivplayer::engine::render_nodes().len() == 2 => {
                    let nodes = rivplayer::engine::render_nodes();
                    nodes
                        .into_iter()
                        .find(|id| {
                            std::fs::read_to_string(format!(
                                "/sys/class/drm/renderD{id}/device/boot_vga"
                            ))
                            .is_ok_and(|s| s.trim() == "0")
                        })
                        .or(node)
                }
                _ => node,
            };
            Some(Self {
                node,
                current,
                create: std::mem::transmute::<Handle, Create>(create),
                destroy: std::mem::transmute::<Handle, Destroy>(destroy),
                bind: std::mem::transmute::<Handle, Bind>(bind),
                _lib: lib,
            })
        }
    }

    pub fn attach(
        &self,
        gl: &glow::Context,
        texture: glow::Texture,
        layer: usize,
        frame: &DmaFrame,
        width: u32,
        height: u32,
    ) -> bool {
        let attrs = frame.attributes(layer, width, height);
        // SAFETY: the decoder synchronized the exported surface, frame owns
        // all fds and attrs is terminated with EGL_NONE.
        unsafe {
            let display = (self.current)();
            if display.is_null() {
                return false;
            }
            let image = (self.create)(
                display,
                std::ptr::null_mut(),
                0x3270,
                std::ptr::null_mut(),
                attrs.as_ptr(),
            );
            if image.is_null() {
                return false;
            }
            gl.active_texture(glow::TEXTURE0 + layer as u32);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            (self.bind)(glow::TEXTURE_2D, image);
            (self.destroy)(display, image);
            gl.get_error() == glow::NO_ERROR
        }
    }
}
