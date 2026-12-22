use sha1::{Digest, Sha1};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageFormat {
    Gif,
    Png,
    Jpeg,
    Webp,
    Unknown,
}

impl ImageFormat {
    pub fn as_ext(&self) -> &'static str {
        match self {
            ImageFormat::Gif => "gif",
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
            ImageFormat::Unknown => "bin",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ImageFormat::Gif => "GIF",
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Webp => "WEBP",
            ImageFormat::Unknown => "IMAGE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedImage {
    pub bytes: Vec<u8>,
    pub format: ImageFormat,
    pub sha1_hex: String,
    pub gif_trailer_patched: bool,
}

/// Detect image format from magic bytes.
pub fn detect_format(bytes: &[u8]) -> ImageFormat {
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        ImageFormat::Gif
    } else if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        ImageFormat::Png
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        ImageFormat::Jpeg
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else {
        ImageFormat::Unknown
    }
}

/// Prepare image bytes in memory for Steam long-image showcase upload.
///
/// For GIF files whose final byte is the standard GIF trailer `0x3B`,
/// flips the last byte to `0x21` so Steam preserves the full custom height
/// instead of downscaling to a thumbnail. The original file on disk is never modified.
pub fn prepare_for_showcase(raw: &[u8], patch_gif_trailer: bool) -> PreparedImage {
    let format = detect_format(raw);
    let mut bytes = raw.to_vec();
    let mut gif_trailer_patched = false;

    if patch_gif_trailer && format == ImageFormat::Gif {
        if let Some(last) = bytes.last_mut() {
            if *last == 0x3B {
                *last = 0x21;
                gif_trailer_patched = true;
            }
        }
    }

    let mut hasher = Sha1::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let sha1_hex = digest.iter().map(|b| format!("{:02x}", b)).collect();

    PreparedImage {
        bytes,
        format,
        sha1_hex,
        gif_trailer_patched,
    }
}

/// Generate the classic invisible title accepted by Steam showcase forms.
pub fn blank_showcase_title() -> String {
    let mut s = String::with_capacity(130);
    s.push_str(" \n");
    for _ in 0..126 {
        s.push('\t');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_gif_and_patches_trailer() {
        let mut gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec();
        gif.push(0x3B);

        let prepared = prepare_for_showcase(&gif, true);
        assert_eq!(prepared.format, ImageFormat::Gif);
        assert!(prepared.gif_trailer_patched);
        assert_eq!(*prepared.bytes.last().unwrap(), 0x21);
        assert_eq!(prepared.sha1_hex.len(), 40);
    }

    #[test]
    fn skips_patch_for_png() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x3B";
        let prepared = prepare_for_showcase(png, true);
        assert_eq!(prepared.format, ImageFormat::Png);
        assert!(!prepared.gif_trailer_patched);
        assert_eq!(*prepared.bytes.last().unwrap(), 0x3B);
    }

    #[test]
    fn skips_patch_when_gif_already_patched() {
        let gif = b"GIF89a\x01\x00\x01\x00\x21";
        let prepared = prepare_for_showcase(gif, true);
        assert_eq!(prepared.format, ImageFormat::Gif);
        assert!(!prepared.gif_trailer_patched);
        assert_eq!(*prepared.bytes.last().unwrap(), 0x21);
    }

    #[test]
    fn generates_blank_title() {
        let title = blank_showcase_title();
        assert!(title.starts_with(" \n"));
        assert_eq!(title.len(), 128);
    }
}
