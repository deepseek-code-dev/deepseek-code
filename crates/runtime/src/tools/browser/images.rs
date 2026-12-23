//! Only dsb's per-command capture bytes are eligible. Neither a script result
//! nor an artifact path authorizes reading a file (even under the task root).
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_IMAGES: usize = 2;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn take(reply: &mut Value, requested: bool) -> Vec<Value> {
    // Never let the inline payload reach text output, errors or spill files,
    // including when an older/misconfigured server ignores the opt-in flag.
    let Some(Value::Array(images)) = reply
        .get_mut("data")
        .and_then(Value::as_object_mut)
        .and_then(|data| data.remove("images"))
    else {
        return Vec::new();
    };
    if !requested || reply["ok"] != true {
        return Vec::new();
    }
    let skip = images.len().saturating_sub(MAX_IMAGES);
    images.into_iter().skip(skip).filter_map(block).collect()
}

fn block(image: Value) -> Option<Value> {
    let mime = image["mimeType"].as_str()?;
    let size = image["size"].as_u64()?;
    let data = image["data"].as_str()?;
    if !matches!(mime, "image/png" | "image/jpeg")
        || !(1..=MAX_BYTES).contains(&size)
        || data.len() as u64 != size.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    if bytes.len() as u64 != size
        || crate::runtime::image_media_type_from_bytes(&bytes) != Some(mime)
        || image["sha256"].as_str()? != format!("{:x}", Sha256::digest(&bytes))
    {
        return None;
    }
    Some(json!({"type":"image","mimeType":mime,"data":data}))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::tools::browser) fn fixture(format: image::ImageFormat) -> Value {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut out, format)
            .unwrap();
        let bytes = out.into_inner();
        json!({"mimeType":format.to_mime_type(),"data":STANDARD.encode(&bytes),
            "size":bytes.len(),"sha256":format!("{:x}",Sha256::digest(&bytes))})
    }

    #[test]
    fn accepts_only_last_two_verified_screenshots_in_capture_order() {
        let png = fixture(image::ImageFormat::Png);
        let jpeg = fixture(image::ImageFormat::Jpeg);
        let mut reply = json!({"ok":true,"data":{"images":[jpeg,png,jpeg]}});
        let blocks = take(&mut reply, true);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["data"], png["data"]);
        assert_eq!(blocks[1]["data"], jpeg["data"]);
        assert!(take(&mut reply, true).is_empty());
        for (key, value) in [
            ("mimeType", json!("image/jpeg")),
            ("sha256", json!("0".repeat(64))),
            ("size", json!(MAX_BYTES + 1)),
            ("size", json!(png["size"].as_u64().unwrap() - 1)),
            (
                "data",
                json!("!".repeat(png["data"].as_str().unwrap().len())),
            ),
        ] {
            let mut bad = png.clone();
            bad[key] = value;
            assert!(block(bad).is_none(), "{key}");
        }
    }

    #[test]
    fn strips_even_malformed_or_unsolicited_attachments_before_spill() {
        for ok in [true, false] {
            let mut reply = json!({"ok":ok,"data":{"result":"a".repeat(5000),
                "images":{"data":"must not spill"}}});
            assert!(take(&mut reply, false).is_empty());
            let tmp = tempfile::tempdir().unwrap();
            let result = super::super::output::render(tmp.path(), 72, &reply);
            assert_eq!(result.is_ok(), ok);
            let dir =
                crate::data_layout::DataLayout::from_root(tmp.path()).cache_dir("tool-outputs");
            let path = std::fs::read_dir(dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let saved = std::fs::read_to_string(path).unwrap();
            assert!(!saved.contains("must not spill"));
        }
    }

    #[test]
    fn never_uses_script_values_or_artifact_paths_even_with_a_matching_digest() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("previous.png");
        let png = fixture(image::ImageFormat::Png);
        let bytes = STANDARD.decode(png["data"].as_str().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        let link = dir.path().join("link.png");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&file, &link).unwrap();
        for path in [file, link, dir.path().join("../other.png")] {
            let receipt = json!({"path":path,"relativePath":"previous.png",
                "size":png["size"],"sha256":png["sha256"]});
            let mut reply = json!({"ok":true,"data":{"artifacts":[receipt],"images":[receipt],
                "result":{"path":path,"images":[png],"__browser_images":[png]},"logs":[png]}});
            assert!(take(&mut reply, true).is_empty());
        }
    }
}
