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
    pub origin: (u32, u32),
    desc: Box<Descriptor>,
    fds: Vec<Arc<OwnedFd>>,
    _lease: Arc<()>,
}
impl DmaFrame {
    pub(super) fn export(
        session: &DecodeSession,
        slot: usize,
        (x, y, w, h): (u32, u32, u32, u32),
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
        for obj in &mut desc.obj {
            obj.fd = -1;
        }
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
        // SAFETY: a successful export transfers ownership of its objects.
        let fds = unsafe { take_objects(&desc) }?;
        let formats = match bits {
            8 => [b"R8  ", b"GR88"],
            10 => [b"R16 ", b"GR32"],
            _ => return None,
        };
        if desc.layers != 2
            || desc.width < x.checked_add(w)?
            || desc.height < y.checked_add(h)?
            || desc.layer[..2].iter().zip(formats).any(|(l, fmt)| {
                l.planes != 1 || l.object[0] >= desc.objects || l.format != u32::from_le_bytes(*fmt)
            })
        {
            return None;
        }
        Some(Self {
            origin: (x, y),
            desc: Box::new(desc),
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

// SAFETY: the caller transfers all valid descriptors exactly once.
unsafe fn take_objects(desc: &Descriptor) -> Option<Vec<Arc<OwnedFd>>> {
    let mut fds = Vec::new();
    for obj in desc.obj.iter().take(desc.objects as usize) {
        if obj.fd < 0 {
            continue;
        }
        if let Some(shared) = fds
            .iter()
            .find(|fd: &&Arc<OwnedFd>| fd.as_raw_fd() == obj.fd)
        {
            fds.push(Arc::clone(shared));
            continue;
        }
        // SAFETY: successful export transfers one fd per object to us.
        fds.push(Arc::new(unsafe { OwnedFd::from_raw_fd(obj.fd) }));
    }
    if desc.objects == 0 || fds.len() != desc.objects as usize {
        return None;
    }
    Some(fds)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_object_keeps_one_owner() {
        use std::os::fd::IntoRawFd;
        let mut desc = Descriptor {
            objects: 2,
            ..Default::default()
        };
        desc.obj[0].fd = tempfile::tempfile().unwrap().into_raw_fd();
        desc.obj[1].fd = desc.obj[0].fd;
        // SAFETY: both entries refer to the one transferred file.
        let fds = unsafe { take_objects(&desc) }.unwrap();
        assert!(Arc::ptr_eq(&fds[0], &fds[1]));
    }
    #[test]
    fn invalid_middle_object_releases_remaining_fds() {
        use std::io::Read;
        use std::os::{fd::IntoRawFd, unix::net::UnixStream};
        let (a, mut peer_a) = UnixStream::pair().unwrap();
        let (b, mut peer_b) = UnixStream::pair().unwrap();
        let mut desc = Descriptor {
            objects: 3,
            ..Default::default()
        };
        desc.obj[0].fd = a.into_raw_fd();
        desc.obj[1].fd = -1;
        desc.obj[2].fd = b.into_raw_fd();
        // SAFETY: both sockets were transferred above.
        assert!(unsafe { take_objects(&desc) }.is_none());
        for peer in [&mut peer_a, &mut peer_b] {
            peer.set_nonblocking(true).unwrap();
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }
}
