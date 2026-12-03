//! Writing paid images: check the destination before buying, never overwrite by accident,
//! and keep the bytes somewhere when the destination fails.

use anyhow::{Context, Result, bail};
use chrono::Utc;
use image::GenericImageView;
use std::path::{Component, Path, PathBuf};

use crate::store::{unique_suffix, write_atomic};

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Absolute and without `.` or `..`, so two spellings of one file compare equal.
pub fn normalize(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    // Resolve symlinked directories as far as they exist.
    if let (Some(parent), Some(name)) = (out.parent(), out.file_name())
        && let Ok(real) = parent.canonicalize()
    {
        return Ok(real.join(name));
    }
    Ok(out)
}

/// Fail now, while it is free, if an image could not be written to `path`.
pub fn check_out_path(path: &Path, overwrite: bool) -> Result<()> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        bail!("output path `{}` has no file name", path.display());
    }
    if !matches!(extension(path).as_str(), "png" | "webp" | "jpg" | "jpeg") {
        bail!(
            "output path {} must end in .png, .webp, .jpg or .jpeg",
            path.display()
        );
    }
    if path.is_dir() {
        bail!("output path {} is a directory", path.display());
    }
    if path.exists() && !overwrite {
        bail!(
            "{} already exists (pass --overwrite to replace it)",
            path.display()
        );
    }
    let abs = std::path::absolute(path)?;
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if d.exists() {
            if !d.is_dir() {
                bail!("{} is not a directory", d.display());
            }
            let probe = d.join(format!(".tender-probe-{}", unique_suffix()));
            std::fs::write(&probe, b"")
                .with_context(|| format!("{} is not writable", d.display()))?;
            let _ = std::fs::remove_file(&probe);
            return Ok(());
        }
        dir = d.parent();
    }
    bail!("no existing directory above {}", path.display())
}

pub struct Written {
    pub path: PathBuf,
    pub dimensions: (u32, u32),
    pub bytes: usize,
}

/// The API returned bytes that are not an image. Trying again would not help.
#[derive(Debug)]
pub struct NotAnImage(pub String);

impl std::fmt::Display for NotAnImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the returned bytes are not a readable image: {}", self.0)
    }
}

impl std::error::Error for NotAnImage {}

/// A free name beside `path`: `lamp.png` becomes `lamp-2.png`.
fn free_sibling(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = extension(path);
    (2..10_000)
        .map(|n| path.with_file_name(format!("{stem}-{n}.{ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.with_file_name(format!("{stem}-{}.{ext}", unique_suffix())))
}

/// Write the image in the format `out` asks for. Without `overwrite`, an existing file is kept
/// and the image goes to a free name beside it.
pub fn write_image(raw: &[u8], out: &Path, overwrite: bool) -> Result<Written> {
    let decoded =
        image::load_from_memory(raw).map_err(|e| anyhow::Error::new(NotAnImage(e.to_string())))?;
    let dimensions = decoded.dimensions();
    let ext = extension(out);
    let encode = |fmt: image::ImageFormat| -> Result<Vec<u8>> {
        let mut buf = std::io::Cursor::new(Vec::new());
        if fmt == image::ImageFormat::Jpeg {
            decoded.to_rgb8().write_to(&mut buf, fmt)
        } else {
            decoded.write_to(&mut buf, fmt)
        }
        .with_context(|| format!("encoding {}", out.display()))?;
        Ok(buf.into_inner())
    };
    let bytes = match ext.as_str() {
        "png" => encode(image::ImageFormat::Png)?,
        "webp" => encode(image::ImageFormat::WebP)?,
        "jpg" | "jpeg" if !raw.starts_with(b"\xff\xd8\xff") => encode(image::ImageFormat::Jpeg)?,
        _ => raw.to_vec(),
    };
    let path = if out.exists() && !overwrite {
        free_sibling(out)
    } else {
        out.to_path_buf()
    };
    write_atomic(&path, &bytes)?;
    Ok(Written {
        path,
        dimensions,
        bytes: bytes.len(),
    })
}

/// Keep paid bytes that could not be written where they belong.
pub fn rescue(dir: &Path, wanted: &Path, raw: &[u8]) -> Result<PathBuf> {
    let ext = match raw {
        r if r.starts_with(b"\x89PNG") => "png",
        r if r.starts_with(b"\xff\xd8\xff") => "jpg",
        r if r.len() >= 12 && &r[8..12] == b"WEBP" => "webp",
        _ => "bin",
    };
    let stem = wanted
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let path = dir.join(format!(
        "{}-{stem}-{}.{ext}",
        Utc::now().format("%Y%m%d-%H%M%S"),
        unique_suffix()
    ));
    write_atomic(&path, raw)?;
    Ok(path)
}

pub fn detect_mime(path: &Path, raw: &[u8]) -> Result<&'static str> {
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("image/png");
    }
    if raw.starts_with(b"\xff\xd8\xff") {
        return Ok("image/jpeg");
    }
    if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    bail!(
        "reference {} is not a PNG, JPEG or WebP image",
        path.display()
    )
}

/// A reference image's bytes and mime type.
pub fn read_ref(path: &Path) -> Result<(Vec<u8>, &'static str)> {
    let raw = std::fs::read(path)
        .with_context(|| format!("reading reference image {}", path.display()))?;
    let mime = detect_mime(path, &raw)?;
    Ok((raw, mime))
}

#[cfg(test)]
pub(crate) fn tiny_png() -> Vec<u8> {
    let img: image::ImageBuffer<image::Rgb<u8>, Vec<u8>> =
        image::ImageBuffer::from_pixel(2, 2, image::Rgb([136, 192, 208]));
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    cursor.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn bad_destinations_are_caught_before_buying() {
        let dir = TempDir::new("out");
        let d = dir.path();
        std::fs::create_dir(d.join("dir.png")).unwrap();
        std::fs::write(d.join("old.png"), b"x").unwrap();
        std::fs::write(d.join("file"), b"x").unwrap();
        for bad in ["dir.png", "old.png", "noext", "x.gif", "file/x.png", ""] {
            assert!(check_out_path(&d.join(bad), false).is_err(), "{bad}");
        }
        for bad in ["/", "", "/proc/x/y.png"] {
            assert!(check_out_path(Path::new(bad), true).is_err(), "{bad}");
        }
        assert!(check_out_path(&d.join("old.png"), true).is_ok());
        assert!(check_out_path(&d.join("new/deep/x.webp"), false).is_ok());
        assert!(!d.join("new").exists(), "the check left something behind");
        assert_eq!(std::fs::read_dir(d).unwrap().count(), 3);
    }

    #[test]
    fn an_existing_file_is_kept_unless_asked() {
        let dir = TempDir::new("keep");
        let out = dir.path().join("lamp.png");
        std::fs::write(&out, b"mine").unwrap();
        let w = write_image(&tiny_png(), &out, false).unwrap();
        assert_eq!(w.path, dir.path().join("lamp-2.png"));
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        let w = write_image(&tiny_png(), &out, true).unwrap();
        assert_eq!((w.path, w.dimensions), (out, (2, 2)));
    }

    #[test]
    fn the_file_holds_the_format_its_name_promises() {
        let dir = TempDir::new("fmt");
        for (name, magic) in [
            ("a.jpg", &b"\xff\xd8\xff"[..]),
            ("a.webp", b"RIFF"),
            ("a.png", b"\x89PNG"),
        ] {
            let out = dir.path().join(name);
            write_image(&tiny_png(), &out, false).unwrap();
            assert!(std::fs::read(&out).unwrap().starts_with(magic), "{name}");
        }
        let err = write_image(b"junk", &dir.path().join("b.png"), false)
            .err()
            .unwrap();
        assert!(err.downcast_ref::<NotAnImage>().is_some());
    }

    #[test]
    fn spellings_of_one_path_compare_equal() {
        let dir = TempDir::new("norm");
        let a = normalize(&dir.path().join("x/../a.png")).unwrap();
        let b = normalize(&dir.path().join("./a.png")).unwrap();
        assert_eq!(a, b);
    }
}
