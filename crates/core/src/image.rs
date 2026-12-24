//! Images for a prompt.

use std::io::{self, Read as _};
use std::path::Path;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;

use crate::model::Image;

/// Servers refuse larger ones.
const LARGEST: usize = 10 * 1024 * 1024;

impl Image {
    /// # Errors
    /// If the bytes are no image, or too many. The text says which.
    pub fn new(bytes: &[u8]) -> io::Result<Self> {
        // What the file is called does not matter.
        let media = match bytes {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => "image/png",
            [0xff, 0xd8, 0xff, ..] => "image/jpeg",
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
            _ => return Err(io::Error::other("this is not a PNG, JPEG, GIF or WebP image")),
        };
        if bytes.len() > LARGEST {
            return Err(io::Error::other("the image is larger than 10 MiB"));
        }
        Ok(Self { media: media.into(), data: BASE64_STANDARD.encode(bytes) })
    }

    /// # Errors
    /// If the file cannot be read, or is no image that can be sent.
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        // A pipe or a device might never end.
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("this is not a file"));
        }
        let mut bytes = Vec::new();
        file.take(LARGEST as u64 + 1).read_to_end(&mut bytes)?;
        Self::new(&bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_content_decides_what_an_image_is() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("a.txt");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nrest").unwrap();
        let image = Image::load(&path).unwrap();
        assert_eq!((image.media.as_str(), image.data.as_str()), ("image/png", "iVBORw0KGgpyZXN0"));
        assert!(Image::new(b"PNG").is_err() && Image::load(home.path()).is_err());
        let mut large = vec![0; LARGEST + 1];
        large[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        assert!(Image::new(&large).is_err());
    }
}
