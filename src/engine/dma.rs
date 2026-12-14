//! VA DRM PRIME 2 export. VA calls stay on the decoder thread. Only owned
//! descriptors and a surface reuse token cross the presentation queue.
use libloading::Library;
use oxideav_vaapi::session::DecodeSession;
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Arc, OnceLock},
};

#[repr(C)]
#[derive(Default)]
struct Object {
    fd: i32,
    size: u32,
    modifier: u64,
}
#[repr(C)]
#[derive(Default)]
struct Layer {
    format: u32,
    planes: u32,
    object: [u32; 4],
    offset: [u32; 4],
    pitch: [u32; 4],
}
#[repr(C)]
#[derive(Default)]
struct Descriptor {
    fourcc: u32,
    width: u32,
    height: u32,
    objects: u32,
    obj: [Object; 4],
    layers: u32,
    layer: [Layer; 4],
}
type Export = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut Descriptor) -> i32;

pub struct DmaFrame {
    desc: Descriptor,
    fds: Vec<OwnedFd>,
    _lease: Arc<()>,
}
impl DmaFrame {
    pub(super) fn export(
        session: &DecodeSession,
        slot: usize,
        w: u32,
        h: u32,
        bits: u8,
    ) -> Option<Self> {
        static VA: OnceLock<Option<(Library, Export)>> = OnceLock::new();
        let (_, export) = VA
            .get_or_init(|| {
                // SAFETY: libva.so.2 exports this ABI; keep the library loaded.
                unsafe {
                    let lib = Library::new("libva.so.2").ok()?;
                    let func = *lib.get::<Export>(b"vaExportSurfaceHandle\0").ok()?;
                    Some((lib, func))
                }
            })
            .as_ref()?;
        session.sync(slot).ok()?;
        let mut desc = Descriptor::default();
        // SAFETY: live surface on its owning thread, writable PRIME 2 descriptor.
        // READ_ONLY | SEPARATE_LAYERS provides individual Y and UV textures.
        if unsafe {
            export(
                session.display().raw(),
                session.surface(slot),
                0x40000000,
                5,
                &mut desc,
            )
        } != 0
        {
            return None;
        }
        let mut fds = Vec::new();
        for obj in desc.obj.iter().take(desc.objects as usize) {
            if obj.fd < 0 {
                return None;
            }
            // SAFETY: successful export transfers one fd per object to us.
            fds.push(unsafe { OwnedFd::from_raw_fd(obj.fd) });
        }
        let formats = match bits {
            8 => [b"R8  ", b"GR88"],
            10 => [b"R16 ", b"GR32"],
            _ => return None,
        };
        if desc.layers != 2
            || desc.width < w
            || desc.height < h
            || desc.objects > 4
            || desc.layer[..2].iter().zip(formats).any(|(l, fmt)| {
                l.planes != 1 || l.object[0] >= desc.objects || l.format != u32::from_le_bytes(*fmt)
            })
        {
            return None;
        }
        Some(Self {
            desc,
            fds,
            _lease: session.lease(slot),
        })
    }

    /// EGL_EXT_image_dma_buf_import attributes for one single-plane layer.
    pub fn attributes(&self, i: usize, w: u32, h: u32) -> Vec<i32> {
        let l = &self.desc.layer[i];
        let index = l.object[0] as usize;
        let modifier = self.desc.obj[index].modifier;
        let mut attrs = vec![
            0x3057,
            w as i32,
            0x3056,
            h as i32,
            0x3271,
            l.format as i32,
            0x3272,
            self.fds[index].as_raw_fd(),
            0x3273,
            l.offset[0] as i32,
            0x3274,
            l.pitch[0] as i32,
        ];
        if modifier != 0 && modifier != 0x00ff_ffff_ffff_ffff {
            attrs.extend([0x3443, modifier as i32, 0x3444, (modifier >> 32) as i32]);
        }
        attrs.push(0x3038);
        attrs
    }
}
