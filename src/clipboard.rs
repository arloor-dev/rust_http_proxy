use std::borrow::Cow;
use std::io::Cursor;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use image::{DynamicImage, ImageDecoder as _, ImageReader, Limits};

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let mut clipboard = arboard::Clipboard::new().context("无法访问系统剪贴板")?;
    clipboard.set_text(text.to_owned()).context("写入文本到剪贴板失败")
}

pub fn decode_base64_image(raw_base64: &str) -> Result<DynamicImage> {
    let is_whitespace = |byte| matches!(byte, b'\t'..=b'\r' | b' ');
    let cleaned = if raw_base64.bytes().any(is_whitespace) {
        Cow::Owned(raw_base64.bytes().filter(|&byte| !is_whitespace(byte)).collect())
    } else {
        Cow::Borrowed(raw_base64.as_bytes())
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_ref())
        .context("解码 Base64 图片数据失败")?;
    let mut decoder = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .context("识别图片格式失败")?
        .into_decoder()
        .context("解析图片格式失败")?;
    // Preserve ImageReader::decode's allocation limit when reading metadata ourselves.
    let mut limits = Limits::default();
    limits.reserve(decoder.total_bytes()).context("图片解码超出内存限制")?;
    decoder.set_limits(limits).context("设置图片解码限制失败")?;
    let orientation = decoder.orientation().context("读取图片方向失败")?;
    let mut decoded = DynamicImage::from_decoder(decoder).context("解码图片失败")?;
    decoded.apply_orientation(orientation);
    Ok(decoded)
}

pub fn copy_base64_image_to_clipboard(raw_base64: &str) -> Result<()> {
    let rgba = decode_base64_image(raw_base64)?.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut clipboard = arboard::Clipboard::new().context("无法访问系统剪贴板")?;
    clipboard
        .set_image(arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(rgba.into_raw()),
        })
        .map_err(|err| anyhow!("写入图片到剪贴板失败: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageEncoder as _, Rgba, codecs::png::PngEncoder};

    #[test]
    fn decodes_base64_with_and_without_ascii_whitespace() {
        let mut png = Vec::new();
        let expected = Rgba([11, 22, 33, 44]);
        PngEncoder::new(&mut png)
            .write_image(&expected.0, 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let base64 = base64::engine::general_purpose::STANDARD.encode(png);
        let with_whitespace = format!(" \t{}\r\n\x0b\x0c{} ", &base64[..8], &base64[8..]);

        for raw in [&base64, &with_whitespace] {
            let image = decode_base64_image(raw).unwrap().into_rgba8();
            assert_eq!(image.dimensions(), (1, 1));
            assert_eq!(*image.get_pixel(0, 0), expected);
        }
    }
}
