//! Bounded HTTP fetches and PNG decoding.
use super::*;

/// Download and decode the largest thumbnail up to `max_width` that Moonraker knows for a file.
pub(super) async fn fetch_thumb(
    base: &str,
    path: &str,
    meta: &Value,
    max_width: u64,
    display_size: u32,
) -> Option<Thumb> {
    let list = meta.get("thumbnails")?.as_array()?;
    let width = |t: &Value| t.get("width").and_then(Value::as_u64).unwrap_or(0);
    let best = list
        .iter()
        .filter(|t| width(t) <= max_width)
        .max_by_key(|t| width(t))
        .or_else(|| list.iter().min_by_key(|t| width(t)))?;
    let rel = best.get("relative_path")?.as_str()?;
    let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let full = if dir.is_empty() { rel.to_string() } else { format!("{dir}/{rel}") };
    let url = format!("{base}/server/files/gcodes/{}", encode_path(&full));
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let permit = SLOTS.acquire().await.ok()?;
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Thumb> {
        let _permit = permit;
        let bytes = ureq::get(&url)
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .call()?
            .body_mut()
            .read_to_vec()?;
        Ok(decode_png(&bytes)?.shrink(display_size))
    })
    .await
    .ok()?;
    match res {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("thumbnail for {path}: {e:#}");
            None
        }
    }
}

pub fn decode_png(bytes: &[u8]) -> anyhow::Result<Thumb> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    anyhow::ensure!(reader.info().width <= 2048 && reader.info().height <= 2048, "oversize thumbnail");
    let mut buf = vec![0; reader.output_buffer_size().context("png too large")?];
    let info = reader.next_frame(&mut buf)?;
    let px = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => px.to_vec(),
        png::ColorType::Rgb => px.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => px.as_chunks::<2>().0.iter().flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => px.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        other => bail!("unsupported png color type {other:?}"),
    };
    Ok(Thumb { width: info.width, height: info.height, rgba })
}

/// Percent-encode each path segment (spaces, Cyrillic, ...), keeping '/'.
fn encode_path(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
