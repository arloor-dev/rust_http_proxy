use std::borrow::Cow;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let mut clipboard = arboard::Clipboard::new().context("无法访问系统剪贴板")?;
    clipboard.set_text(text.to_owned()).context("写入文本到剪贴板失败")
}

pub fn decode_base64_image(raw_base64: &str) -> Result<image::RgbaImage> {
    let cleaned: String = raw_base64.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .context("解码 Base64 图片数据失败")?;
    let dyn_img = image::load_from_memory(&bytes).context("解析图片格式失败")?;
    Ok(dyn_img.to_rgba8())
}

pub fn copy_base64_image_to_clipboard(raw_base64: &str) -> Result<()> {
    let rgba = decode_base64_image(raw_base64)?;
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
