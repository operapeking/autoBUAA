//! Offline recognition of the SSO image captcha with the ddddocr `common_old` model (MIT, see assets/captcha).
//! The converted model, preprocessing and CTC decoding follow UBAA (github.com/BUAASubnet/UBAA).

use std::io::{Cursor, Read};
use std::sync::{Arc, OnceLock};

use image::{DynamicImage, ImageFormat, ImageReader, Limits, Rgb, RgbImage, imageops};
use tract_onnx::prelude::*;

type Model = Arc<TypedRunnableModel>;

const INPUT_WIDTH: u32 = 170;
const INPUT_HEIGHT: u32 = 64;
const CLASS_COUNT: usize = 8210;
const MAX_IMAGE_BYTES: usize = 512 * 1024;
const MAX_SIDE: u32 = 1024;

static MODEL: OnceLock<Option<(Model, Vec<String>)>> = OnceLock::new();

fn load() -> Option<(Model, Vec<String>)> {
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(include_bytes!("../../assets/captcha/common.onnx.gz").as_slice())
        .read_to_end(&mut bytes)
        .ok()?;
    let model = tract_onnx::onnx()
        .model_for_read(&mut Cursor::new(bytes))
        .and_then(|m| m.with_input_fact(0, f32::fact([1, 1, INPUT_HEIGHT as usize, INPUT_WIDTH as usize]).into()))
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .inspect_err(|e| tracing::warn!("captcha model failed to load: {e}"))
        .ok()?;
    let charset: Vec<String> = serde_json::from_slice(include_bytes!("../../assets/captcha/charset.json")).ok()?;
    (charset.len() == CLASS_COUNT).then_some((model, charset))
}

fn decode(bytes: &[u8]) -> Option<RgbImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok().filter(|f| matches!(f, ImageFormat::Jpeg | ImageFormat::Png))?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    Some(reader.decode().ok()?.to_rgb8()).filter(|img| img.width() > 0 && img.height() > 0)
}

/// The six-character lowercase answer, or None when the image or model cannot produce one.
pub fn recognize(bytes: &[u8]) -> Option<String> {
    let source = decode(bytes)?;
    let mut padded = RgbImage::from_pixel(source.width() + 10, source.height(), Rgb([255, 255, 255]));
    imageops::replace(&mut padded, &source, 5, 0);
    let scaled = imageops::resize(&padded, INPUT_WIDTH, INPUT_HEIGHT, imageops::FilterType::Lanczos3);
    let values: Vec<f32> =
        DynamicImage::ImageRgb8(scaled).to_luma8().as_raw().iter().map(|v| f32::from(*v) / 255.0).collect();
    let input = Tensor::from_shape(&[1, 1, INPUT_HEIGHT as usize, INPUT_WIDTH as usize], &values).ok()?;
    let (model, charset) = MODEL.get_or_init(load).as_ref()?;
    let output = model.run(tvec!(input.into())).ok()?;
    let logits = output.first()?.to_plain_array_view::<f32>().ok()?;
    if logits.shape().last().copied()? != CLASS_COUNT {
        return None;
    }
    // Greedy CTC: best class per step, collapse repeats, drop blank (index 0).
    let mut previous = usize::MAX;
    let mut answer = String::new();
    for scores in logits.as_slice()?.as_chunks::<CLASS_COUNT>().0 {
        let index = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?.0;
        if index != previous && index != 0 {
            answer.push_str(charset.get(index)?);
        }
        previous = index;
    }
    let answer = answer.to_ascii_lowercase();
    (answer.len() == 6 && answer.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(answer)
}

/// `recognize` on the blocking pool (model inference is CPU-bound).
pub async fn recognize_async(bytes: Vec<u8>) -> Option<String> {
    tokio::task::spawn_blocking(move || recognize(&bytes)).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_synthetic_captcha() {
        assert_eq!(recognize(include_bytes!("../../assets/captcha/synthetic-a2b3c4.png")).as_deref(), Some("a2b3c4"));
        assert_eq!(recognize(b"not an image"), None);
    }
}
