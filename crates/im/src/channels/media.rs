//! Media metadata shared by Feishu/Lark and DingTalk. Always rewind before upload.
use crate::{ImError, ImResult};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use std::io::{self, SeekFrom};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

// A built-in 320x180 filmstrip avoids a runtime video decoder.
pub(super) fn video_cover() -> ImResult<Vec<u8>> {
    BASE64
        .decode(concat!(
            "iVBORw0KGgoAAAANSUhEUgAAAUAAAAC0AgMAAACYih2CAAAACVBMVEURGyokO1GTsMYiLp25AAAA",
            "dElEQVR42u3boQ0AIAxFQTT7sR+6U5KgsIQK0twf4Fx5itbsfT1ipkrAX8GRMODH4F4KeA4IvAPd",
            "MhCoKd5DoKYAgUBNAWoKEAjUFKCmuGUgUFOAQE0BAjXFewjUFCAQqClATQECgZoC1BS3XBr0x6c4",
            "aK9bPV3Lsrkq7KkAAAAASUVORK5CYII="
        ))
        .map_err(|e| ImError::Protocol(format!("invalid video cover: {e}")))
}

pub(super) async fn milliseconds(file: &mut File, kind: &str, len: u64) -> io::Result<Option<u32>> {
    let ms = match kind {
        "opus" | "ogg" => ogg(file, len, kind == "ogg").await,
        "mp4" => mp4(file, len).await,
        _ => return Ok(None),
    };
    // Missing or unsupported metadata must not prevent delivery.
    file.rewind().await?;
    Ok(ms.filter(|v| (1..=i32::MAX as u32).contains(v)))
}

async fn ogg(file: &mut File, len: u64, allow_vorbis: bool) -> Option<u32> {
    // The last granule counts PCM samples. Opus always uses a 48 kHz
    // clock including pre-skip; Vorbis stores the rate in its first packet.
    let mut header = [0; 27];
    file.read_exact(&mut header).await.ok()?;
    if !header.starts_with(b"OggS\0\x02") || header[26] == 0 {
        return None;
    }
    file.seek(SeekFrom::Current(header[26].into())).await.ok()?;
    let mut head = [0; 16];
    file.read_exact(&mut head).await.ok()?;
    let (rate, skip) = if head.starts_with(b"OpusHead") {
        (48_000, u16::from_le_bytes([head[10], head[11]]))
    } else if allow_vorbis && head.starts_with(b"\x01vorbis") {
        (u32::from_le_bytes(head[12..16].try_into().ok()?), 0)
    } else {
        return None;
    };
    // At most 255 segments, each with a lacing byte and up to 255 data bytes.
    let mut tail = vec![0; len.min(27 + 255 * 256) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64))).await.ok()?;
    file.read_exact(&mut tail).await.ok()?;
    let index = tail.windows(27).rposition(|page| {
        page.starts_with(b"OggS\0") && page[5] & 4 != 0 && page[14..18] == header[14..18]
    })?;
    let page = &tail[index..];
    let lacing = page.get(27..27 + usize::from(page[26]))?;
    if page.len() != 27 + lacing.len() + lacing.iter().map(|&n| n as usize).sum::<usize>() {
        return None;
    }
    let end = u64::from_le_bytes(page[6..14].try_into().ok()?);
    let samples = end.checked_sub(skip.into())?;
    u32::try_from(samples.checked_mul(1000)?.checked_div(rate.into())?).ok()
}

async fn mp4(file: &mut File, len: u64) -> Option<u32> {
    // Skip media data by box size, including files with moov after mdat.
    let (start, end) = find_box(file, 0, len, b"moov").await?;
    let (start, end) = find_box(file, start, end, b"mvhd").await?;
    let version = file.read_u8().await.ok()?;
    let offset = match version {
        0 if end - start >= 20 => 12,
        1 if end - start >= 32 => 20,
        _ => return None,
    };
    file.seek(SeekFrom::Start(start + offset)).await.ok()?;
    let scale = file.read_u32().await.ok()?;
    let ticks = if version == 1 {
        file.read_u64().await.ok()?
    } else {
        let ticks = file.read_u32().await.ok()?;
        if ticks == u32::MAX {
            return None;
        }
        ticks.into()
    };
    u32::try_from(ticks.checked_mul(1000)?.checked_div(scale.into())?).ok()
}

async fn find_box(file: &mut File, mut pos: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    // Bound work even on a malformed file with millions of tiny boxes.
    for _ in 0..64 {
        if end - pos < 8 {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).await.ok()?;
        let size = file.read_u32().await.ok()?;
        let mut tag = [0; 4];
        file.read_exact(&mut tag).await.ok()?;
        let (size, header) = match size {
            0 => (end - pos, 8),
            1 => (file.read_u64().await.ok()?, 16),
            n => (n.into(), 8),
        };
        if size < header || size > end - pos {
            return None;
        }
        if &tag == kind {
            return Some((pos + header, pos + size));
        }
        pos += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_cover_is_a_widescreen_png() {
        let png = video_cover().unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &320u32.to_be_bytes());
        assert_eq!(&png[20..24], &180u32.to_be_bytes());
        assert!(png.ends_with(b"IEND\xaeB`\x82"));
    }

    async fn probe(kind: &str, bytes: &[u8]) -> Option<u32> {
        let mut tmp = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut tmp, bytes).unwrap();
        let mut file = File::from_std(tmp);
        file.rewind().await.unwrap();
        let value = milliseconds(&mut file, kind, bytes.len() as u64)
            .await
            .unwrap();
        let mut sent = Vec::new();
        file.read_to_end(&mut sent).await.unwrap();
        assert_eq!(sent, bytes);
        value
    }

    #[tokio::test]
    async fn opus_preskip_and_incomplete_page() {
        let mut data = b"OggS\0\x02".to_vec();
        data.resize(26, 0);
        data.extend_from_slice(b"\x01\x13OpusHead\x01\x01\x38\x01");
        data.resize(47, 0);
        data.extend_from_slice(b"OggS\0\x04");
        data.extend_from_slice(&(48_000u64 + 312).to_le_bytes());
        data.resize(47 + 26, 0);
        data.extend_from_slice(&[1, 1, 0]);
        assert_eq!(probe("opus", &data).await, Some(1000));
        assert_eq!(probe("ogg", &data).await, Some(1000));
        data[28..35].copy_from_slice(b"\x01vorbis");
        data[40..44].copy_from_slice(&44_100u32.to_le_bytes());
        data[53..61].copy_from_slice(&88_200u64.to_le_bytes());
        assert_eq!(probe("ogg", &data).await, Some(2000));
        assert_eq!(probe("opus", &data).await, None);
        data.pop();
        assert_eq!(probe("ogg", &data).await, None);
    }

    #[tokio::test]
    async fn mp4_movie_header_versions_and_invalid_sizes() {
        for (version, offset, len) in [(0, 12, 20), (1, 20, 32)] {
            let mut data = b"\0\0\0\x08mdat\0\0\0\x01moov".to_vec();
            data.extend_from_slice(&(24 + len as u64).to_be_bytes());
            data.extend_from_slice(b"\0\0\0\0mvhd");
            data.push(version);
            data.resize(32 + offset, 0);
            data.extend_from_slice(&600u32.to_be_bytes());
            data.resize(32 + len - 4, 0);
            data.extend_from_slice(&900u32.to_be_bytes());
            assert_eq!(probe("mp4", &data).await, Some(1500));
            data[32 + offset..36 + offset].fill(0);
            assert_eq!(probe("mp4", &data).await, None);
            data.pop();
            assert_eq!(probe("mp4", &data).await, None);
        }
    }
}
