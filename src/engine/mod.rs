mod av1;
mod caption_optimization;
mod captions;
mod decode;
#[cfg(feature = "vaapi")]
mod dma;
mod metadata;
mod pipeline;
#[cfg(feature = "vaapi")]
mod vaapi;
#[cfg(feature = "vaapi")]
pub use dma::DmaFrame;

pub use caption_optimization::OptimizedCaptions;
pub use captions::{
    BitmapFrame, Cue, Sidecar, active_cue, read_sidecar, save_cue_edit, save_srt_copy, srt_block,
};
pub use decode::Picture;
pub(crate) use decode::seconds;
pub use pipeline::*;
mod output;
mod player;
mod stretch;
mod voice;

pub use output::MAX_VOLUME;
pub use player::{Captions, FORWARD_SKIP_LEAD, ForwardSkip, Player, Repeat};

/// DRM render minors; probing capabilities happens only on the decoder thread.
pub fn render_nodes() -> Vec<u16> {
    (128..192)
        .filter(|id| std::path::Path::new(&format!("/dev/dri/renderD{id}")).exists())
        .collect()
}
