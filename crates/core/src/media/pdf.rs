use super::{
    delivery::{decide, Delivery, Inputs, Part, Route},
    *,
};
use crate::ocr::pdf;

/// Keep raw Read diagnostics for the host. Only the send path knows which
/// pages actually fit, and this may change on replay with a different model.
pub(crate) fn defer_missing_ocr(content: &str, fields: &mut serde_json::Map<String, Value>) {
    if !content.starts_with(PREFIX)
        || fields.get("ocr_unavailable").and_then(Value::as_str) != Some(pdf::MISSING_PACKAGE)
    {
        return;
    }
    fields.remove("partial");
    fields.remove("failed_ocr_pages");
    fields.remove("ocr_unavailable");
}

pub(super) fn missing_text(value: &Value) -> bool {
    value["partial"] == true
        || value["deferred_ocr_pages"].is_array()
        || value["content"].as_str().is_none_or(|text| {
            text.trim().is_empty() || text.contains("no text detected on this scanned page")
        })
}

impl Snapshot {
    pub(super) async fn pdf(
        &self,
        dir: &Path,
        input: Inputs,
        route: Route,
        budget: usize,
    ) -> Result<Vec<Part>> {
        let bytes = load_blob(dir, &self.digest, MAX_PDF_BYTES).await?;
        let mut mode = decide(input, route, &self.mime, false);
        let mut parts = vec![Part::Text(self.description())];
        let mut remaining = budget.saturating_sub(parts[0].cost());
        let mut doc = pdf::load_structure(&bytes)
            .context("Cannot inspect PDF; use Read with pages")?
            .document;
        let total = doc.get_pages().len();
        ensure!(total > 0, "PDF has no pages");
        let (first, last) = pdf::selected_pages(self.pages.as_deref(), total)?;
        if mode == Delivery::Original {
            let name = Path::new(&self.name)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| s.to_lowercase().ends_with(".pdf"))
                .unwrap_or("document.pdf");
            let selected = if first == 1 && last == total {
                None
            } else {
                let excluded: Vec<_> = (1..=total)
                    .filter(|n| !(first..=last).contains(n))
                    .map(|n| n as u32)
                    .collect();
                doc.delete_pages(&excluded);
                doc.prune_objects();
                let mut selected = vec![];
                doc.save_to(&mut selected)?;
                Some(selected)
            };
            let size = selected.as_ref().map_or(bytes.len(), Vec::len);
            if 4 * size.div_ceil(3) + 256 <= remaining {
                parts.push(Part::data(
                    "application/pdf",
                    name,
                    selected.unwrap_or(bytes),
                ));
                return Ok(parts);
            }
            mode = decide(
                Inputs {
                    pdf: Some(false),
                    ..input
                },
                route,
                &self.mime,
                false,
            );
            let note = Part::Notice(
                "Original PDF not sent: request budget reached; using selected pages.".into(),
            );
            remaining = remaining.saturating_sub(note.cost());
            parts.push(note);
            if selected.is_some() {
                doc = pdf::load_structure(&bytes)
                    .context("Cannot reopen PDF")?
                    .document;
            }
        }
        let mut need_ocr = mode == Delivery::Text;
        let mut missing_pages = self.missing_ocr_pages.clone();
        let mut text = String::new();
        // When Read already completed local OCR for a scanned PDF with no
        // missing pages, prefer the extracted OCR text over redundantly
        // rendering and attaching every page image.
        let skip_images_for_ocr = self.read && self.ocr_complete;
        if mode == Delivery::Pages && !skip_images_for_ocr {
            let path = dir.join(&self.digest);
            for page in first..=last {
                if !self.read && text.len() < 256 * 1024 {
                    let extracted = pdf::extract_page(&doc, page as u32);
                    if !extracted.text.trim().is_empty() {
                        text.push_str(&format!("\nPage {page}: {}", extracted.text));
                    }
                }
                let image = sample::page(&path, &self.digest, page).await;
                let label = Part::Text(format!("Page {page}:"));
                match image {
                    Ok(bytes) => {
                        let image = Part::data("image/png", "page.png", bytes);
                        let cost = label.cost() + image.cost();
                        if cost + text.len() + 256 <= remaining {
                            remaining -= cost;
                            missing_pages.retain(|&p| p as usize != page);
                            parts.extend([label, image]);
                            continue;
                        }
                        parts.push(Part::Notice(format!(
                            "Page {page} image not sent: request budget reached."
                        )));
                        need_ocr = true;
                    }
                    Err(err) => {
                        let notice = if page < last {
                            format!("Pages {page}-{last} images not sent: page renderer unavailable or failed.")
                        } else {
                            format!(
                                "Page {page} image not sent: page renderer unavailable or failed."
                            )
                        };
                        tracing::debug!(
                            page,
                            last,
                            error = %err,
                            "PDF page renderer unavailable or failed; short-circuiting remaining pages"
                        );
                        parts.push(Part::Notice(notice));
                        need_ocr = true;
                        break;
                    }
                }
            }
        }
        drop(doc);
        // Read already appended the OCR/text result for this exact page range.
        let mut missing = self.missing_text;
        if !self.read && need_ocr {
            let (sender, _) = tokio::sync::mpsc::channel(1);
            let value = pdf::read_pdf(pdf::PdfReadRequest {
                display_path: PathBuf::from(&self.name),
                bytes,
                pages: self.pages.as_deref(),
                use_layout: true,
                use_seal: None,
                use_table: None,
                use_formula: None,
                service: crate::ocr::service().map(|s| s.as_ref()),
                sender,
                digest: Some(self.digest.clone()),
                #[cfg(test)]
                exchange: None,
                #[cfg(test)]
                admission: None,
            })
            .await?;
            text = value["content"]
                .as_str()
                .context("No extractable PDF text")?
                .into();
            missing = missing_text(&value);
        }
        if !missing_pages.is_empty() {
            parts.push(Part::Notice(format!(
                "PDF partial: true. Pages {missing_pages:?} have no text layer or image; local OCR failed: {}.",
                pdf::MISSING_PACKAGE
            )));
        } else if need_ocr && missing && self.missing_ocr_pages.is_empty() {
            parts.push(Part::Notice(
                "Some page text not sent: no text layer and OCR unavailable, empty or deferred."
                    .into(),
            ));
        }
        if !text.is_empty() {
            if text.len() > 256 * 1024 {
                text.truncate(text.floor_char_boundary(256 * 1024));
                parts.push(Part::Notice(
                    "PDF text truncated at 256 KiB; use Read with pages.".into(),
                ));
            }
            parts.insert(1, Part::Text(text));
        }
        Ok(parts)
    }
}
