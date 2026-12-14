use std::{mem::MaybeUninit, ptr::NonNull};

use anyhow::{Result, bail, ensure};
use oxideav_core::{
    ColorPrimaries, ColorRange, ColorSignal, MatrixCoefficients, Packet, PixelFormat,
    TransferCharacteristics, VideoFrame, VideoPlane,
};
use rav1d::{
    Dav1dResult,
    include::dav1d::{
        data::Dav1dData,
        dav1d::{Dav1dContext, Dav1dSettings},
        headers::*,
        picture::Dav1dPicture,
    },
    src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    },
};

use super::decode::Picture;

// Never send the raw context to another thread. Only persistent playback
// workers enable the one-entry cache; CLI checks and previews close normally.
#[derive(Default)]
struct Idle {
    enabled: bool,
    threads: usize,
    context: Option<Dav1dContext>,
}
impl Drop for Idle {
    fn drop(&mut self) {
        if self.context.is_some() {
            // SAFETY: the thread-local slot exclusively owns this idle context.
            unsafe { dav1d_close(Some(NonNull::from(&mut self.context))) };
        }
    }
}
thread_local! {static IDLE:std::cell::RefCell<Idle>=Default::default();}
pub(super) fn enable_reuse() {
    IDLE.with_borrow_mut(|idle| idle.enabled = true);
}

pub struct Av1 {
    threads: usize,
    context: Option<Dav1dContext>,
    preroll: Option<(oxideav_core::TimeBase, f64)>,
    prior: Option<RawPicture>,
}

impl Av1 {
    pub fn open(config: &[u8], threads: usize) -> Result<Self> {
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: rav1d initializes the entire settings struct.
        let mut settings = unsafe {
            dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
            settings.assume_init()
        };
        settings.n_threads = threads as i32;
        settings.max_frame_delay = 4;
        settings.frame_size_limit = 8192 * 4320;
        settings.all_layers = 0;
        let mut decoder = Self {
            threads,
            context: IDLE.with_borrow_mut(|idle| {
                if idle.threads == threads {
                    idle.context.take()
                } else {
                    None
                }
            }),
            preroll: None,
            prior: None,
        };
        if decoder.context.is_none() {
            // SAFETY: both storage locations are valid and settings are initialized.
            check(unsafe {
                dav1d_open(
                    Some(NonNull::from(&mut decoder.context)),
                    Some(NonNull::from(&mut settings)),
                )
            })?;
        }
        if let Some(obus) = config_obus(config) {
            decoder.send(obus, None, &mut Vec::new())?;
        }
        Ok(decoder)
    }

    pub fn seek_to(&mut self, base: oxideav_core::TimeBase, target: f64) {
        self.preroll = Some((base, target));
    }

    pub fn decode(&mut self, packet: Option<&Packet>) -> Result<Vec<Picture>> {
        let mut out = Vec::new();
        if let Some(packet) = packet {
            self.send(&packet.data, packet.pts, &mut out)?;
        } else {
            while let Some(picture) = self.receive()? {
                self.collect(picture, &mut out)?;
            }
            if let Some(last) = self.prior.take() {
                out.push(last.copy()?);
            }
        }
        Ok(out)
    }

    fn send(&mut self, bytes: &[u8], pts: Option<i64>, out: &mut Vec<Picture>) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut data = Input(Dav1dData::default());
        // SAFETY: rav1d owns this allocation until it consumes data or Input drops it.
        let dst = unsafe { dav1d_data_create(Some(NonNull::from(&mut data.0)), bytes.len()) };
        ensure!(!dst.is_null(), "rav1d packet allocation failed");
        // SAFETY: dst has bytes.len() writable bytes and does not alias bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
        data.0.m.timestamp = pts.unwrap_or(i64::MIN);
        loop {
            // SAFETY: the context remains open and data is initialized.
            let status = unsafe { dav1d_send_data(self.context, Some(NonNull::from(&mut data.0))) };
            if status.0 != -libc::EAGAIN {
                check(status)?;
                break;
            }
            // EAGAIN from send_data can mean an unfinished temporal unit.
            // If no frame is ready, a second get_picture drains the workers.
            // Only drain on backpressure, not after every successful send.
            let picture = match self.receive()? {
                Some(frame) => Some(frame),
                None => self.receive()?,
            }
            .ok_or_else(|| anyhow::anyhow!("rav1d did not accept input or return a frame"))?;
            self.collect(picture, out)?;
        }
        // A second get_picture without new input drains rav1d’s frame workers.
        // Leave them running until the next packet; decode(None) drains at EOF.
        if let Some(picture) = self.receive()? {
            self.collect(picture, out)?;
        }
        Ok(())
    }

    fn collect(&mut self, raw: RawPicture, out: &mut Vec<Picture>) -> Result<()> {
        // Keep only the last preceding frame in rav1d storage. The pipeline
        // needs it for seeks between frames, missing timestamps and EOF.
        if let Some((base, target)) = self.preroll {
            let pts = raw.0.m.timestamp;
            if pts != i64::MIN && super::decode::seconds(pts, base) + 0.001 < target {
                self.prior = Some(raw);
                return Ok(());
            }
            self.preroll = None;
            if let Some(prior) = self.prior.take() {
                out.push(prior.copy()?);
            }
        }
        out.push(raw.copy()?);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<RawPicture>> {
        let mut raw = RawPicture(Dav1dPicture::default());
        // SAFETY: the context remains open and raw is valid output storage.
        let status = unsafe { dav1d_get_picture(self.context, Some(NonNull::from(&mut raw.0))) };
        if status.0 == -libc::EAGAIN {
            return Ok(None);
        }
        check(status)?;
        Ok(Some(raw))
    }
}

pub fn config_obus(config: &[u8]) -> Option<&[u8]> {
    (config.first() == Some(&0x81))
        .then(|| config.get(4..))
        .flatten()
        .filter(|obus| !obus.is_empty())
}

fn check(result: Dav1dResult) -> Result<()> {
    ensure!(result.0 == 0, "rav1d returned {}", result.0);
    Ok(())
}

impl Drop for Av1 {
    fn drop(&mut self) {
        self.prior = None;
        if !std::thread::panicking()
            && let Some(ctx) = self.context
        {
            IDLE.with_borrow_mut(|idle| {
                if idle.enabled && idle.context.is_none() {
                    // SAFETY: no callers or outstanding frame handles remain.
                    unsafe { dav1d_flush(ctx) };
                    idle.threads = self.threads;
                    idle.context = self.context.take();
                }
            });
        }
        if self.context.is_none() {
            return;
        }
        // SAFETY: this is the unique owning context slot and close clears it.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.context))) };
    }
}

struct Input(Dav1dData);
impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: this struct is initialized and dav1d leaves consumed packets empty.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut self.0))) };
    }
}

struct RawPicture(Dav1dPicture);
impl Drop for RawPicture {
    fn drop(&mut self) {
        // SAFETY: this initialized picture has not previously been unreferenced.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.0))) };
    }
}

impl RawPicture {
    fn copy(&self) -> Result<Picture> {
        let picture = &self.0;
        let width = u32::try_from(picture.p.w)?;
        let height = u32::try_from(picture.p.h)?;
        let format = match (picture.p.layout, picture.p.bpc) {
            (DAV1D_PIXEL_LAYOUT_I400, 8) => PixelFormat::Gray8,
            (DAV1D_PIXEL_LAYOUT_I400, 10) => PixelFormat::Gray10Le,
            (DAV1D_PIXEL_LAYOUT_I400, 12) => PixelFormat::Gray12Le,
            (DAV1D_PIXEL_LAYOUT_I420, 8) => PixelFormat::Yuv420P,
            (DAV1D_PIXEL_LAYOUT_I422, 8) => PixelFormat::Yuv422P,
            (DAV1D_PIXEL_LAYOUT_I444, 8) => PixelFormat::Yuv444P,
            (DAV1D_PIXEL_LAYOUT_I420, 10) => PixelFormat::Yuv420P10Le,
            (DAV1D_PIXEL_LAYOUT_I422, 10) => PixelFormat::Yuv422P10Le,
            (DAV1D_PIXEL_LAYOUT_I444, 10) => PixelFormat::Yuv444P10Le,
            (DAV1D_PIXEL_LAYOUT_I420, 12) => PixelFormat::Yuv420P12Le,
            (DAV1D_PIXEL_LAYOUT_I422, 12) => PixelFormat::Yuv422P12Le,
            (DAV1D_PIXEL_LAYOUT_I444, 12) => PixelFormat::Yuv444P12Le,
            _ => bail!("Unsupported AV1 pixel layout"),
        };
        let color = picture.seq_hdr.map_or_else(ColorSignal::default, |header| {
            // SAFETY: the picture retains the sequence header until unref.
            let header = unsafe { header.as_ref() };
            ColorSignal::new(
                ColorRange::from_full_range_flag(header.color_range != 0),
                ColorPrimaries(header.pri as u8),
                TransferCharacteristics(header.trc as u8),
                MatrixCoefficients(header.mtrx as u8),
            )
        });
        let timestamp = (picture.m.timestamp != i64::MIN).then_some(picture.m.timestamp);
        let mut planes = Vec::with_capacity(format.plane_count());
        for plane in 0..format.plane_count() {
            let (_, rows) = format.plane_dimensions(plane, width, height).unwrap();
            let row_bytes = format.plane_row_bytes(plane, width).unwrap();
            let stride = picture.stride[usize::from(plane != 0)];
            ensure!(stride.unsigned_abs() >= row_bytes, "Invalid AV1 stride");
            let src = picture.data[plane]
                .ok_or_else(|| anyhow::anyhow!("Missing AV1 plane"))?
                .cast::<u8>();
            let mut data = super::decode::plane_buffer(row_bytes * rows as usize);
            for y in 0..rows as isize {
                // SAFETY: rav1d supplies one readable row at each signed stride.
                let row = unsafe {
                    std::slice::from_raw_parts(src.as_ptr().offset(y * stride), row_bytes)
                };
                data.extend_from_slice(row);
            }
            planes.push(VideoPlane {
                stride: row_bytes,
                data,
            });
        }
        Ok(Picture {
            #[cfg(feature = "vaapi")]
            dma: None,
            timestamp,
            width,
            height,
            format,
            p010: false,
            color,
            frame: VideoFrame {
                pts: timestamp,
                planes,
            },
        })
    }
}
