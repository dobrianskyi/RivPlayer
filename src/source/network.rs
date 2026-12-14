use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt},
        },
    },
    path::Path,
    sync::{Arc, Mutex},
};

// Reuse hot index/header ranges across independent preview, transcript and
// playback readers. A slow SMB request never holds the cache lock.
const BLOCK: usize = 256 * 1024;
type Key = (u64, u64, u64, i64, i64);
struct Block {
    key: Key,
    offset: u64,
    bytes: Arc<[u8]>,
}
static HOT: Mutex<VecDeque<Block>> = Mutex::new(VecDeque::new());

pub(super) struct Remote {
    file: File,
    key: Key,
    pos: u64,
    current: Option<Block>,
}
impl Remote {
    pub fn new(file: File) -> io::Result<Self> {
        let m = file.metadata()?;
        Ok(Self {
            file,
            key: (m.dev(), m.ino(), m.size(), m.mtime(), m.mtime_nsec()),
            pos: 0,
            current: None,
        })
    }
    fn block(&self, offset: u64) -> io::Result<Block> {
        {
            let mut cache = HOT
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(i) = cache
                .iter()
                .position(|b| b.key == self.key && b.offset == offset)
            {
                let b = cache.remove(i).unwrap();
                cache.push_front(Block {
                    key: self.key,
                    offset,
                    bytes: b.bytes.clone(),
                });
                return Ok(b);
            }
        }
        let size = self.key.2.saturating_sub(offset).min(BLOCK as u64) as usize;
        let mut bytes = vec![0; size];
        self.file.read_exact_at(&mut bytes, offset)?;
        let bytes: Arc<[u8]> = bytes.into();
        let mut cache = HOT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.truncate(63);
        cache.push_front(Block {
            key: self.key,
            offset,
            bytes: bytes.clone(),
        });
        Ok(Block {
            key: self.key,
            offset,
            bytes,
        })
    }
}
impl Read for Remote {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.key.2 || out.is_empty() {
            return Ok(0);
        }
        let offset = self.pos / BLOCK as u64 * BLOCK as u64;
        if self.current.as_ref().is_none_or(|b| b.offset != offset) {
            let sequential = self
                .current
                .as_ref()
                .is_some_and(|b| b.offset + BLOCK as u64 == offset);
            self.current = Some(self.block(offset)?);
            if sequential {
                // SAFETY: advisory only, the file remains open throughout.
                unsafe {
                    libc::posix_fadvise(
                        self.file.as_raw_fd(),
                        (offset + BLOCK as u64) as i64,
                        BLOCK as i64,
                        libc::POSIX_FADV_WILLNEED,
                    );
                }
            }
        }
        let mut data = &self.current.as_ref().unwrap().bytes[(self.pos - offset) as usize..];
        let n = data.read(out)?;
        self.pos += n as u64;
        Ok(n)
    }
}
impl Seek for Remote {
    fn seek(&mut self, where_: SeekFrom) -> io::Result<u64> {
        self.pos = match where_ {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.key.2.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

pub fn background_io() {
    // SAFETY: Linux pid 0 targets the calling worker thread only.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
}
// KDE gives each KIO-FUSE mount a session-specific directory and inode.
pub fn kio_smb_path(file: &Path) -> Option<&Path> {
    let mut parts = file.strip_prefix("/run/user").ok()?.components();
    parts.next()?;
    let mount = parts.next()?.as_os_str().as_encoded_bytes();
    if !mount.starts_with(b"kio-fuse-") {
        return None;
    }
    parts.as_path().strip_prefix("smb").ok()
}

pub fn is_network_file(file: &Path) -> bool {
    // Mountinfo is local even when the server is asleep. Match the deepest
    // mount so local files nested beneath a network mount keep local behavior.
    let Ok(mounts) = fs::read("/proc/self/mountinfo") else {
        return kio_smb_path(file).is_some();
    };
    let mut escaped = Vec::new();
    for &byte in file.as_os_str().as_encoded_bytes() {
        match byte {
            b' ' => escaped.extend_from_slice(br"\040"),
            b'\t' => escaped.extend_from_slice(br"\011"),
            b'\n' => escaped.extend_from_slice(br"\012"),
            b'\\' => escaped.extend_from_slice(br"\134"),
            _ => escaped.push(byte),
        }
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&escaped));
    mounts
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&b| b == b' ');
            let mount = Path::new(std::ffi::OsStr::from_bytes(fields.nth(4)?));
            let relative = path.strip_prefix(mount).ok()?;
            fields.find(|&field| field == b"-")?;
            let remote = match fields.next()? {
                b"cifs" | b"smb3" | b"smbfs" | b"nfs" | b"nfs4" | b"ceph" | b"fuse.sshfs"
                | b"fuse.rclone" | b"fuse.davfs" => true,
                b"fuse.kio-fuse" => !relative.starts_with("file"),
                b"fuse.gvfsd-fuse" => relative.components().next().is_some_and(|c| {
                    let name = c.as_os_str().as_encoded_bytes();
                    [
                        b"smb-share:".as_slice(),
                        b"sftp:",
                        b"ftp:",
                        b"dav:",
                        b"davs:",
                        b"afp-volume:",
                        b"nfs:",
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                }),
                _ => false,
            };
            Some((mount.as_os_str().len(), remote))
        })
        .max_by_key(|&(depth, _)| depth)
        .is_some_and(|(_, remote)| remote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn read_across_ranges_and_reopen_after_replacement() -> io::Result<()> {
        let mut f = tempfile::NamedTempFile::new()?;
        let data: Vec<_> = (0..BLOCK * 2 + 37).map(|i| (i % 251) as u8).collect();
        f.write_all(&data)?;
        let mut remote = Remote::new(f.reopen()?)?;
        let mut buf = [0; 45];
        for pos in [BLOCK - 12, BLOCK * 2 - 8, 0, BLOCK - 30] {
            remote.seek(SeekFrom::Start(pos as u64))?;
            remote.read_exact(&mut buf)?;
            assert_eq!(buf, data[pos..pos + 45]);
        }
        remote.seek(SeekFrom::End(-2))?;
        assert_eq!(remote.read(&mut buf)?, 2);
        assert!(
            remote
                .seek(SeekFrom::End(-((data.len() + 1) as i64)))
                .is_err()
        );
        f.as_file().set_len(0)?;
        f.as_file_mut().rewind()?;
        f.write_all(b"new content")?;
        let mut next = Remote::new(f.reopen()?)?;
        let mut bytes = Vec::new();
        next.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"new content");
        Ok(())
    }
}
