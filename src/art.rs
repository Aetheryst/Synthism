use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use eframe::egui::ColorImage;
use lofty::file::TaggedFileExt;

pub struct ArtRequest {
    pub key: String,
    pub path: PathBuf,
}

pub struct ArtResult {
    pub key: String,
    pub image: Option<ColorImage>,
}

/// Decodes embedded cover art off the UI thread. Requests are keyed by a stable
/// string (the track path) so the UI can cache textures.
pub fn spawn_worker() -> (Sender<ArtRequest>, Receiver<ArtResult>) {
    let (request_tx, request_rx) = std::sync::mpsc::channel::<ArtRequest>();
    let (result_tx, result_rx) = std::sync::mpsc::channel::<ArtResult>();

    std::thread::Builder::new()
        .name("synthism-art".into())
        .spawn(move || {
            while let Ok(request) = request_rx.recv() {
                let image = load_cover(&request.path);
                if result_tx
                    .send(ArtResult {
                        key: request.key,
                        image,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .ok();

    (request_tx, result_rx)
}

fn load_cover(path: &Path) -> Option<ColorImage> {
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let picture = tag.pictures().first()?;

    let decoded = image::load_from_memory(picture.data()).ok()?;
    let (w, h) = (decoded.width(), decoded.height());
    let square = if w != h {
        let side = w.min(h);
        let x = (w - side) / 2;
        let y = (h - side) / 2;
        decoded.crop_imm(x, y, side, side)
    } else {
        decoded
    };
    let thumbnail = square.thumbnail(420, 420);
    let rgba = thumbnail.to_rgba8();
    let (width, height) = rgba.dimensions();

    Some(ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        rgba.as_raw(),
    ))
}
