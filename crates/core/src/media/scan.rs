//! One local decode. Each pixel in the area-scaled plane is the mean luma
//! of a region, not a point sample (which aliases badly on scrolling text).
use super::*;
use std::collections::VecDeque;
use tokio::{io::AsyncReadExt, sync::mpsc};

const CELLS: usize = 32 * 18;
type Plane = [u8; CELLS];
const LIMIT: usize = 8;

#[derive(Serialize, Deserialize)]
struct Event {
    before: f64,
    at: f64,
    after: f64,
    kind: String,
    strength: u32,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Report {
    frames: usize,
    events: Vec<Event>,
    omitted: usize,
}

impl Report {
    pub fn times(&self) -> Vec<f64> {
        self.events
            .iter()
            .take(2)
            .flat_map(|e| [e.before, e.at, e.after])
            .collect()
    }

    pub fn summary(&self) -> String {
        let mut text = format!("Local scan: {} frames checked; abrupt changes: {} shown, {} omitted. Strength = mean luma change (0–255) in affected regions.", self.frames, self.events.len(), self.omitted);
        for e in &self.events {
            text.push_str(&format!(
                "\n{:.3}s for {:.3}s: {} (strength {}).",
                e.at,
                e.after - e.at,
                e.kind,
                e.strength
            ));
        }
        if !self.events.is_empty() {
            text.push_str("\nPreviews in list order: before, during, after. For small text repeat this scan with resolution=original.");
        }
        text
    }
}

// Keep only abrupt edges. A window appearing and then disappearing reverses
// the *same* tiles, even if the rest of the desktop continues changing.
struct Edge {
    before: f64,
    at: f64,
    old: Plane,
    new: Plane,
    count: u32,
    strength: u32,
}

fn changed(a: u8, b: u8) -> bool {
    let delta = a.abs_diff(b);
    delta >= 30 || (delta >= 12 && (a.min(b) <= 6 || a.max(b) >= 252))
}

impl Edge {
    fn reversed(&self, prior: &Plane, now: &Plane) -> bool {
        let mut restored = 0;
        for i in 0..CELLS {
            let (a, b) = (self.old[i], self.new[i]);
            if changed(a, b)
                && now[i].abs_diff(a) <= a.abs_diff(b) / 3
                && prior[i].abs_diff(b) <= a.abs_diff(b) / 3
            {
                restored += 1;
            }
        }
        restored * 10 >= self.count * 7
    }

    fn kind(&self) -> &'static str {
        let mut dark = 0;
        let mut bright = 0;
        for (&a, &b) in self.old.iter().zip(&self.new) {
            if changed(a, b) {
                dark += u32::from(b <= 40);
                bright += u32::from(b >= 220);
            }
        }
        if self.new.iter().all(|&v| v < 10) {
            "black screen"
        } else if self.new.iter().all(|&v| v > 245) {
            "white flash"
        } else if dark * 2 >= self.count {
            "black/dark window or flash"
        } else if bright * 2 >= self.count {
            "bright window or flash"
        } else {
            "brief change / possible dialog"
        }
    }
}

#[derive(Default)]
struct Detector {
    prior: Option<(f64, Plane)>,
    pending: VecDeque<Edge>,
    events: Vec<Event>,
    frames: usize,
    motion: f64,
}

impl Detector {
    fn push(&mut self, at: f64, frame: Plane) {
        self.frames += 1;
        let Some((before, old)) = self.prior.replace((at, frame)) else {
            return;
        };
        if at <= before {
            return;
        }
        if let Some(cut) = self
            .events
            .last_mut()
            .filter(|e| e.at == before && e.kind == "cut")
        {
            cut.after = at;
        }
        let (mut count, mut total) = (0u32, 0u32);
        for (&a, &b) in old.iter().zip(&frame) {
            if changed(a, b) {
                count += 1;
                total += u32::from(a.abs_diff(b));
            }
        }
        // A screen recorder can hold a frame for seconds. Don't carry the
        // previous burst's motion threshold across an idle gap.
        let baseline = self.motion * 0.9_f64.powf(((at - before) * 20. - 1.).max(0.));
        self.motion = 0.9 * baseline + 0.1 * total as f64;
        if count < 6 {
            return;
        }
        while self.pending.front().is_some_and(|e| at - e.at > 3.) {
            self.pending.pop_front();
        }
        if let Some(i) = self.pending.iter().rposition(|e| e.reversed(&old, &frame)) {
            let edge = self.pending.remove(i).unwrap();
            self.events.push(Event {
                before: edge.before,
                at: edge.at,
                after: at,
                kind: edge.kind().into(),
                strength: edge.strength,
            });
            return;
        }
        // Reject sustained motion; a hard cut is useful even without a return
        // edge, but ranks below a transient and is labelled as a transition.
        if (total as f64) < baseline * 3. {
            return;
        }
        let strength = total / count;
        if count as usize >= CELLS / 3 && strength >= 50 {
            self.events.push(Event {
                before,
                at,
                after: at,
                kind: "cut".into(),
                strength,
            });
        }
        if self.pending.len() == 64 {
            self.pending.pop_front();
        }
        self.pending.push_back(Edge {
            before,
            at,
            old,
            new: frame,
            count,
            strength,
        });
    }

    fn finish(mut self) -> Report {
        // A full-screen flash can also have qualified as a cut on entry.
        // Group nearby edges before ranking so one burst takes one slot.
        self.events.sort_by(|a, b| a.at.total_cmp(&b.at));
        let rank = |e: &Event| (e.kind != "cut", e.strength);
        let mut events: Vec<Event> = vec![];
        let mut last = -1.;
        for e in self.events {
            let gap = e.at - last;
            last = e.at;
            if let Some(prev) = events.last_mut().filter(|_| gap < 0.25) {
                if rank(&e) > rank(prev) {
                    *prev = e;
                }
            } else {
                events.push(e);
            }
        }
        events.sort_by_key(|e| std::cmp::Reverse(rank(e)));
        let omitted = events.len().saturating_sub(LIMIT);
        events.truncate(LIMIT);
        Report {
            frames: self.frames,
            events,
            omitted,
        }
    }
}

async fn decode(path: &Path, mime: &str, start: f64, end: f64) -> Result<Report> {
    let filter = format!(
        "trim=end={:.6},scale=32:18:flags=area,format=gray",
        end - start
    );
    let mut child = sample::video(path, mime, start, &filter)
        .args(["-f", "rawvideo", "-flush_packets", "1", "pipe:1"])
        .spawn()
        .context(source::DECODE_ERROR)?;
    let mut pixels = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    // Drain both pipes concurrently. Bound skew as well as total work; never
    // accumulate decoded frames or arbitrary diagnostic lines from ffmpeg.
    let (tx, mut rx) = mpsc::channel(256);
    let stamps = async move {
        sample::timestamps(stderr, start, |t| {
            tx.try_send(t).context("Frame timing out of sync")
        })
        .await
    };
    let mut detector = Box::<Detector>::default();
    let pictures = async {
        let mut next = 10;
        let mut frame = [0; CELLS];
        while let Some(t) = rx.recv().await {
            ensure!(
                detector.frames < 200_000,
                "Scan exceeds 200000 frames; select a shorter range"
            );
            pixels
                .read_exact(&mut frame)
                .await
                .context(source::DECODE_ERROR)?;
            detector.push(t, frame);
            let percent = (100. * (t - start) / (end - start)) as i32;
            if percent >= next {
                turn::progress(format!("Scanning video: {percent}% ({t:.1}s)"));
                next = percent + 10;
            }
        }
        ensure!(
            pixels.read(&mut frame).await? == 0,
            "Missing frame timestamps"
        );
        Ok(())
    };
    tokio::try_join!(stamps, pictures)?;
    ensure!(
        child.wait().await?.success() && detector.frames > 0,
        "{}",
        source::DECODE_ERROR
    );
    Ok(detector.finish())
}

pub(super) async fn run(
    dir: &Path,
    path: &Path,
    snapshot: &Snapshot,
    start: f64,
    end: f64,
) -> Result<Report> {
    let key = serde_json::to_vec(&(&snapshot.name, snapshot.size, snapshot.modified, start, end))?;
    let name = format!("scan-v1-{:x}.json", Sha256::digest(key));
    let cache = dir.join(&name);
    if fs::metadata(&cache).is_ok_and(|m| m.len() < 16384) {
        if let Ok(report) = serde_json::from_slice::<Report>(&fs::read(cache)?) {
            turn::progress("Video scan: cached result.".into());
            return Ok(report);
        }
    }
    turn::progress(format!("Scanning video locally: {start:.1}–{end:.1}s"));
    let report = decode(path, &snapshot.mime, start, end).await?;
    ensure!(
        snapshot.unchanged(path),
        "Original media is gone or changed; reattach it"
    );
    save(dir, &name, &serde_json::to_vec(&report)?)?;
    turn::progress(format!("Video scan complete: {} frames.", report.frames));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_neighbours_ranks_transients_and_counts_omissions() {
        let mut detector = Detector::default();
        let normal = [150; CELLS];
        detector.push(0., normal);
        for i in 1..=12 {
            let t = i as f64;
            detector.push(t, [if i == 9 { 0 } else { 235 }; CELLS]);
            detector.push(t + 0.05, normal);
            detector.push(t + 0.10, [235; CELLS]);
            detector.push(t + 0.15, normal);
        }
        let report = detector.finish();
        assert_eq!(report.events.len(), LIMIT);
        assert_eq!(report.omitted, 4);
        assert_eq!(report.events[0].at, 9.);
        assert_eq!(report.times().len(), 6);
    }
}
