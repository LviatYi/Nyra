use super::types::{CaptureTarget, Region};

#[cfg(target_os = "windows")]
use {
    super::{Capture, ImageSearch, capture_target, validate_region, validate_target},
    windows::{
        Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Security::Cryptography::CryptographicBuffer,
    },
};

pub(crate) struct TextReader {
    #[cfg(target_os = "windows")]
    engine: OcrEngine,
    #[cfg(target_os = "windows")]
    target: CaptureTarget,
    #[cfg(target_os = "windows")]
    search: Option<ImageSearch>,
}

#[cfg(target_os = "windows")]
impl TextReader {
    pub(crate) fn prepare(target: &CaptureTarget, region: Region) -> Result<Self, String> {
        validate_target(target)?;
        validate_region(region, u32::MAX, u32::MAX)?;
        Ok(Self {
            engine: engine(region.width, region.height)?,
            target: target.clone(),
            search: Some(ImageSearch::Region { region }),
        })
    }

    pub(crate) fn read(&self) -> Result<Option<String>, String> {
        match capture_target(&self.target, &self.search, None)? {
            Capture::Unavailable | Capture::NoCandidates => Ok(None),
            Capture::Frame(frame, _) => {
                let (width, height) = frame.dimensions();
                recognize(&self.engine, frame.into_raw(), width, height).map(Some)
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
impl TextReader {
    pub(crate) fn prepare(_: &CaptureTarget, _: Region) -> Result<Self, String> {
        Err("Text observation requires Windows".into())
    }

    pub(crate) fn read(&self) -> Result<Option<String>, String> {
        Err("Text observation requires Windows".into())
    }
}

#[cfg(target_os = "windows")]
pub(super) fn preview(pixels: Vec<u8>, width: u32, height: u32) -> Result<String, String> {
    recognize(&engine(width, height)?, pixels, width, height)
}

#[cfg(target_os = "windows")]
fn engine(width: u32, height: u32) -> Result<OcrEngine, String> {
    let max =
        OcrEngine::MaxImageDimension().map_err(|e| format!("Windows OCR unavailable: {e}"))?;
    if width > max || height > max {
        return Err(format!(
            "OCR region exceeds the Windows limit of {max} pixels per side"
        ));
    }
    OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
        format!("Windows OCR could not load a user language. Check installed OCR languages: {e}")
    })
}

#[cfg(target_os = "windows")]
fn recognize(
    engine: &OcrEngine,
    mut pixels: Vec<u8>,
    width: u32,
    height: u32,
) -> Result<String, String> {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = CryptographicBuffer::CreateFromByteArray(&pixels).map_err(|e| e.to_string())?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Ignore,
    )
    .map_err(|e| e.to_string())?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|task| task.join())
        .and_then(|result| result.Text());
    let _ = bitmap.Close();
    let text = result
        .map_err(|e| format!("Windows OCR failed: {e}"))?
        .to_string();
    let text = text.trim();
    if serde_json::to_vec(text).map_err(|e| e.to_string())?.len() > 12 * 1024 {
        return Err(
            "OCR result too large for the strategy channel. Select a smaller region".into(),
        );
    }
    Ok(text.to_owned())
}
