use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn save(dir: &Path, png: &[u8]) -> io::Result<String> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || !png.ends_with(b"IEND\xaeB\x60\x82") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid PNG"));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    let name = format!("Jcowork-{stamp}.png");
    let path = dir.join(&name);
    let mut file = std::fs::File::create_new(&path)?;
    if let Err(err) = file.write_all(png) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_png_unchanged_and_rejects_incomplete_data() {
        use base64::Engine;
        let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M/wHwAF/gL+XhEzAAAAAElFTkSuQmCC").unwrap();
        let dir = std::env::temp_dir();
        assert!(save(&dir, &png[..20]).is_err());
        let name = save(&dir, &png).unwrap();
        let path = dir.join(name);
        assert_eq!(std::fs::read(&path).unwrap(), png);
        std::fs::remove_file(path).unwrap();
    }
}
