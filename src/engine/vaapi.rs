use anyhow::{Context, Result, bail, ensure};
use oxideav_core::{CodecParameters, ColorSignal, Packet, PixelFormat, VideoFrame, VideoPlane};
use oxideav_h264::{
    avcc::AvcDecoderConfigurationRecord,
    nal::{AnnexBSplitter, AvccSplitter},
};
use oxideav_vaapi::{
    Display,
    av1::Av1Decoder,
    h264::H264Decoder,
    hevc::HevcDecoder,
    session::{DecodeError, Planes},
    vp9::Vp9Decoder,
};

use super::{av1::config_obus, decode::Picture};

enum Codec {
    H264(Box<H264Decoder>),
    Hevc(Box<HevcDecoder>),
    Vp9(Box<Vp9Decoder>),
    Av1(Box<Av1Decoder>),
}

pub(super) fn prefer_hardware(params: &CodecParameters, options: super::Options) -> bool {
    use super::DecodeMode::*;
    let codec = params.codec_id.as_str();
    if !matches!(codec, "h264" | "h265" | "hevc" | "av1" | "vp9") {
        return false;
    }
    match options.mode {
        Software => false,
        Vaapi | Eco => true,
        Auto => {
            // Avoid the GPU round trip for small streams and fast SIMD AV1.
            let pixels = u64::from(params.width.unwrap_or_default())
                * u64::from(params.height.unwrap_or_default());
            options.device.is_some()
                || (pixels >= 1280 * 720
                    && (matches!(codec, "hevc" | "h265")
                        || options.direct && (codec != "av1" || pixels > 1920 * 1080)
                        || super::decode::decode_threads() < 4))
        }
    }
}

pub struct VaDecoder {
    pub device: u16,
    direct: bool,
    codec: Codec,
    length_size: u8,
    color: ColorSignal,
    reorder: Vec<Picture>,
}

impl VaDecoder {
    pub fn open(params: &CodecParameters, options: super::Options) -> Result<Self> {
        let id = params.codec_id.as_str();
        let family = if id == "h265" { "hevc" } else { id };
        let started = std::time::Instant::now();
        let mut nodes = super::render_nodes();
        if let Some(device) = options.device {
            nodes.retain(|&id| id == device);
        } else if options.mode == super::DecodeMode::Eco {
            // Prefer a UMA adapter, then the boot display on hybrid machines.
            nodes.sort_by_key(|id| {
                let path = format!("/sys/class/drm/renderD{id}/device");
                let boot = std::fs::read_to_string(format!("{path}/boot_vga"))
                    .is_ok_and(|s| s.trim() == "1");
                let integrated = std::fs::read_to_string(format!("{path}/mem_info_vram_total"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .is_some_and(|n| n <= 4 << 30);
                (!integrated, !boot)
            });
        }
        if options.direct && options.mode != super::DecodeMode::Eco {
            nodes.sort_by_key(|&id| Some(id) != options.render_node);
        }
        let (device, mut display) = nodes
            .into_iter()
            .find_map(|id| {
                let path = format!("/dev/dri/renderD{id}");
                let candidate = Display::open_drm(std::path::Path::new(&path)).ok()?;
                let matrix = candidate.entrypoint_matrix().ok()?;
                oxideav_vaapi::codec_decode_supported(&matrix, family).then_some((id, candidate))
            })
            .context("No selected VA-API device exposes this codec")?;
        let direct = options.direct && options.render_node.is_none_or(|id| id == device);
        log::debug!(
            "VA-API renderD{device} opened for {family} in {:.1?} (DMA-BUF {direct})",
            started.elapsed()
        );
        if direct {
            display.reserve_presentation(if matches!(family, "av1" | "vp9") {
                10
            } else {
                16
            });
        }
        let extra = &params.extradata;
        let mut length_size = 0;
        let codec = match id {
            "h264" => {
                let mut codec = H264Decoder::new(display);
                if extra.first() == Some(&1) {
                    let config = AvcDecoderConfigurationRecord::parse(extra)
                        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                    length_size = config.length_size;
                    codec.decode(config.sps.iter().chain(&config.pps).map(Vec::as_slice))?;
                    codec.prepare()?;
                }
                Codec::H264(Box::new(codec))
            }
            "hevc" | "h265" => {
                let mut codec = HevcDecoder::new(display);
                if extra.first() == Some(&1) {
                    let (size, nals) = hevc_config(extra)?;
                    length_size = size;
                    codec.decode(nals)?;
                    codec.prepare()?;
                }
                Codec::Hevc(Box::new(codec))
            }
            "vp9" => Codec::Vp9(Box::new(Vp9Decoder::new(display))),
            "av1" => {
                let mut codec = Av1Decoder::new(display);
                if let Some(obus) = config_obus(extra) {
                    codec.decode(obus)?;
                }
                Codec::Av1(Box::new(codec))
            }
            _ => bail!("No VA-API adapter for {id}"),
        };
        Ok(Self {
            device,
            direct,
            codec,
            length_size,
            color: params.color_signal,
            reorder: Vec::new(),
        })
    }

    pub fn decode(&mut self, packet: Option<&Packet>) -> Result<Vec<Picture>> {
        let Some(packet) = packet else {
            self.reorder.sort_by_key(|frame| frame.timestamp);
            return Ok(std::mem::take(&mut self.reorder));
        };
        let pts = packet.pts.or(packet.dts);
        let color = self.color;
        match &mut self.codec {
            Codec::Vp9(decoder) => {
                let Some(p) = decoder.decode(&packet.data)? else {
                    return Ok(Vec::new());
                };
                if self.direct
                    && let Some(picture) = export(
                        decoder.session(),
                        p.slot,
                        (0, 0, p.width, p.height),
                        p.bit_depth,
                        pts,
                        color,
                    )
                {
                    return Ok(vec![picture]);
                }
                return Ok(vec![read(
                    p.width,
                    p.height,
                    p.bit_depth,
                    pts,
                    color,
                    |out| decoder.read(&p, out),
                )?]);
            }
            Codec::Av1(decoder) => {
                let Some(p) = decoder.decode(&packet.data)? else {
                    return Ok(Vec::new());
                };
                if self.direct
                    && let Some(picture) = export(
                        decoder.session(),
                        p.slot,
                        (0, 0, p.width, p.height),
                        p.bit_depth,
                        pts,
                        color,
                    )
                {
                    return Ok(vec![picture]);
                }
                return Ok(vec![read(
                    p.width,
                    p.height,
                    p.bit_depth,
                    pts,
                    color,
                    |out| decoder.read(&p, out),
                )?]);
            }
            Codec::H264(decoder) => {
                let mut pictures = decoder.decode(sample_nals(&packet.data, self.length_size)?)?;
                pictures.extend(decoder.flush()?);
                for p in pictures {
                    let (x, y, w, h) = p.crop;
                    if self.direct
                        && let Some(picture) = export(
                            decoder.session(),
                            p.slot,
                            (x, y, w, h),
                            p.bit_depth,
                            pts,
                            color,
                        )
                    {
                        self.reorder.push(picture);
                        continue;
                    }
                    self.reorder
                        .push(read(w, h, p.bit_depth, pts, color, |out| {
                            decoder.read(&p, out)
                        })?);
                }
            }
            Codec::Hevc(decoder) => {
                let mut pictures = decoder.decode(sample_nals(&packet.data, self.length_size)?)?;
                pictures.extend(decoder.flush()?);
                for p in pictures.into_iter().filter(|p| p.output) {
                    let (x, y, w, h) = p.crop;
                    if self.direct
                        && let Some(picture) = export(
                            decoder.session(),
                            p.slot,
                            (x, y, w, h),
                            p.bit_depth,
                            pts,
                            color,
                        )
                    {
                        self.reorder.push(picture);
                        continue;
                    }
                    self.reorder
                        .push(read(w, h, p.bit_depth, pts, color, |out| {
                            decoder.read(&p, out)
                        })?);
                }
            }
        }

        self.reorder.sort_by_key(|p| p.timestamp);
        // MP4 supplies a decode timeline. Matroska can omit DTS, so keep
        // a bounded presentation queue for those streams.
        let ready = packet
            .dts
            .filter(|dts| Some(*dts) != packet.pts)
            .map_or(0, |dts| {
                self.reorder
                    .partition_point(|p| p.timestamp.is_none_or(|pts| pts <= dts))
            });
        let count = ready.max(self.reorder.len().saturating_sub(6));
        Ok(self.reorder.drain(..count).collect())
    }
}

fn sample_nals(data: &[u8], length_size: u8) -> Result<Vec<&[u8]>> {
    if length_size == 0 {
        return Ok(AnnexBSplitter::new(data).collect());
    }
    AvccSplitter::new(data, length_size)
        .and_then(Iterator::collect)
        .map_err(|e| anyhow::anyhow!("Invalid NAL sample: {e:?}"))
}

fn hevc_config(data: &[u8]) -> Result<(u8, Vec<&[u8]>)> {
    let header = data.get(..23).context("Truncated hvcC header")?;
    let mut remaining = &data[23..];
    let mut nals = Vec::new();
    for _ in 0..header[22] {
        let (array, rest) = remaining
            .split_at_checked(3)
            .context("Truncated hvcC array")?;
        remaining = rest;
        let count = u16::from_be_bytes([array[1], array[2]]);
        for _ in 0..count {
            let (size, rest) = remaining
                .split_at_checked(2)
                .context("Truncated hvcC NAL length")?;
            let (nal, rest) = rest
                .split_at_checked(usize::from(u16::from_be_bytes([size[0], size[1]])))
                .context("Truncated hvcC NAL")?;
            nals.push(nal);
            remaining = rest;
        }
    }
    Ok(((header[21] & 3) + 1, nals))
}

fn export(
    session: Option<&oxideav_vaapi::session::DecodeSession>,
    slot: usize,
    crop: (u32, u32, u32, u32),
    bits: u8,
    pts: Option<i64>,
    color: ColorSignal,
) -> Option<Picture> {
    let (_, _, width, height) = crop;
    let dma = super::DmaFrame::export(session?, slot, crop, bits)?;
    Some(Picture {
        width,
        height,
        color,
        timestamp: pts,
        p010: bits == 10,
        format: PixelFormat::Nv12,
        frame: VideoFrame {
            pts,
            planes: Vec::new(),
        },
        dma: Some(dma),
    })
}

fn read(
    width: u32,
    height: u32,
    bits: u8,
    pts: Option<i64>,
    color: ColorSignal,
    copy: impl FnOnce(&mut Planes<'_>) -> std::result::Result<(), DecodeError>,
) -> Result<Picture> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 8192 * 4320,
        "VA-API frame exceeds size limit"
    );
    ensure!(
        matches!(bits, 8 | 10),
        "Unsupported VA-API bit depth {bits}"
    );
    let bytes = if bits == 8 { 1 } else { 2 };
    let y_stride = width as usize * bytes;
    let uv_stride = width.div_ceil(2) as usize * bytes * 2;
    let plane = |bytes| {
        let mut data = super::decode::plane_buffer(bytes);
        data.resize(bytes, 0);
        data
    };
    let mut y = plane(y_stride * height as usize);
    let mut uv = plane(uv_stride * height.div_ceil(2) as usize);
    copy(&mut Planes::new(&mut y, y_stride, &mut uv, uv_stride))?;
    let planes = vec![
        VideoPlane {
            stride: y_stride,
            data: y,
        },
        VideoPlane {
            stride: uv_stride,
            data: uv,
        },
    ];
    Ok(Picture {
        dma: None,
        timestamp: pts,
        width,
        height,
        format: PixelFormat::Nv12,
        p010: bits == 10,
        color,
        frame: VideoFrame { pts, planes },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p010_keeps_msb_aligned_samples_and_interleaved_uv() -> Result<()> {
        let luma = (300u16 << 6).to_le_bytes();
        let u = (400u16 << 6).to_le_bytes();
        let v = (600u16 << 6).to_le_bytes();
        let picture = read(3, 3, 10, None, ColorSignal::default(), |out| {
            assert_eq!(out.luma_stride, 6);
            assert_eq!(out.chroma_stride, 8);
            out.luma[..2].copy_from_slice(&luma);
            out.chroma[..4].copy_from_slice(&[u, v].concat());
            Ok(())
        })?;
        let planes = picture.frame.image_planes();
        assert!(picture.p010);
        assert_eq!(planes.len(), 2);
        assert_eq!(planes[0].data.len(), 18);
        assert_eq!(planes[1].data.len(), 16);
        assert_eq!(&planes[0].data[..2], &luma);
        assert_eq!(&planes[1].data[..4], &[u, v].concat());
        Ok(())
    }
}
