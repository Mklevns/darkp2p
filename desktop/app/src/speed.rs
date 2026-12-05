//! Transfer speed over the last few seconds and the progress line, as the
//! page shows them: "1.2 MB of 5.0 MB • 800.0 KB/s • 5 s left".

use std::collections::VecDeque;

/// The window speed is measured over.
pub const WINDOW_MS: u64 = 3000;
/// Samples kept at most.
pub const MAX_SAMPLES: usize = 256;

#[derive(Debug, Default, Clone)]
pub struct RateMeter {
    /// `(time ms, total bytes)`, oldest first.
    samples: VecDeque<(u64, u64)>,
}

impl RateMeter {
    pub fn add(&mut self, now_ms: u64, total: u64) {
        self.samples.push_back((now_ms, total));
        while self.samples.len() > 2 && now_ms.saturating_sub(self.samples[1].0) >= WINDOW_MS {
            self.samples.pop_front();
        }
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
    }

    /// Bytes per second, or None until there is enough to say.
    pub fn rate(&self) -> Option<f64> {
        let (&(t0, b0), &(t1, b1)) = (self.samples.front()?, self.samples.back()?);
        if self.samples.len() < 2 || t1.saturating_sub(t0) < 250 {
            return None;
        }
        Some(b1.saturating_sub(b0) as f64 * 1000.0 / (t1 - t0) as f64)
    }
}

pub fn format_bytes(n: f64) -> String {
    if !n.is_finite() || n < 0.0 {
        return "?".to_owned();
    }
    if n < 1024.0 {
        return format!("{} B", n.round());
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut v = n / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", units[i])
    } else {
        format!("{v:.1} {}", units[i])
    }
}

pub fn format_duration(ms: f64) -> String {
    let s = (ms / 1000.0).round().max(1.0) as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

/// Seconds left at `rate`, once the rate is known and the transfer is not done.
pub fn eta_ms(done: u64, total: u64, rate: Option<f64>) -> Option<f64> {
    match rate {
        Some(r) if r > 0.0 && done < total => Some((total - done) as f64 / r * 1000.0),
        _ => None,
    }
}

pub fn stats_text(done: u64, total: u64, rate: Option<f64>) -> String {
    let mut parts = vec![format!(
        "{} of {}",
        format_bytes(done as f64),
        format_bytes(total as f64)
    )];
    if let Some(r) = rate.filter(|r| *r > 0.0) {
        parts.push(format!("{}/s", format_bytes(r)));
        if let Some(ms) = eta_ms(done, total, rate) {
            parts.push(format!("{} left", format_duration(ms)));
        }
    }
    parts.join(" • ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_over_the_window() {
        let mut m = RateMeter::default();
        assert_eq!(m.rate(), None);
        m.add(0, 0);
        m.add(100, 1000);
        assert_eq!(m.rate(), None); // under 250 ms
        m.add(1000, 10_000);
        assert_eq!(m.rate(), Some(10_000.0));
        // Old samples leave the window: the rate follows the recent speed.
        for t in 1..=10u64 {
            m.add(1000 + t * 1000, 10_000 + t * 1000);
        }
        let r = m.rate().unwrap();
        assert!((r - 1000.0).abs() < 1.0, "{r}");
        for t in 0..1000u64 {
            m.add(20_000 + t, t);
        }
        assert!(m.samples.len() <= MAX_SAMPLES);
    }

    #[test]
    fn text_as_the_page() {
        assert_eq!(format_bytes(512.0), "512 B");
        assert_eq!(format_bytes(1536.0), "1.5 KB");
        assert_eq!(format_bytes(150.0 * 1024.0 * 1024.0), "150 MB");
        assert_eq!(format_bytes(5.0 * 1024f64.powi(4) * 2000.0), "10000 TB");
        assert_eq!(format_bytes(-1.0), "?");
        assert_eq!(format_duration(400.0), "1 s");
        assert_eq!(format_duration(61_000.0), "1 min 1 s");
        assert_eq!(format_duration(3_723_000.0), "1 h 2 min");
        assert_eq!(stats_text(0, 2048, None), "0 B of 2.0 KB");
        assert_eq!(
            stats_text(1024 * 1024, 5 * 1024 * 1024, Some(819_200.0)),
            "1.0 MB of 5.0 MB • 800 KB/s • 5 s left"
        );
        assert_eq!(stats_text(10, 10, Some(5.0)), "10 B of 10 B • 5 B/s");
    }
}
