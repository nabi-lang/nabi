//! Saved benchmark results: `nabi bench --save-baseline NAME` writes
//! them, `--baseline NAME` compares a run with them.
//!
//! A baseline is a text file under the harness's output directory
//! (`<target>/<profile>/baselines/NAME`): a header line, then one line
//! per benchmark of its harness unit, name, median and MAD in
//! nanoseconds, tab-separated. Saving merges, so a filtered run keeps
//! the other benchmarks' results.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const HEADER: &str = "# nabi bench baseline 1";

/// The default `--noise-threshold`, in percent.
pub const NOISE: f64 = 2.0;

/// A benchmark's statistics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub median_ns: f64,
    pub mad_ns: f64,
}

/// Results by (harness unit, benchmark name).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Baseline {
    pub stats: BTreeMap<(String, String), Stats>,
}

/// Whether `name`, given to option `flag`, may name a baseline: a file
/// name with nothing a path or a shell would read otherwise.
///
/// # Errors
/// Why it may not.
pub fn check_name(flag: &str, name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{flag}` takes a name of letters, digits, `-`, `_` and `.` (not first), not \
             `{name}`: `{flag}=main`"
        ))
    }
}

/// Where baseline `name` lives under output directory `dir`.
#[must_use]
pub fn path(dir: &Path, name: &str) -> PathBuf {
    dir.join("baselines").join(name)
}

impl Baseline {
    /// Read the baseline at `path`.
    ///
    /// # Errors
    /// It cannot be read or is not a baseline.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).ok_or_else(|| {
            format!(
                "{} is not a saved baseline; save it again with `nabi bench --save-baseline`",
                path.display()
            )
        })
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let mut b = Self::default();
        for line in lines.filter(|l| !l.is_empty()) {
            let mut f = line.split('\t');
            let (unit, name) = (f.next()?, f.next()?);
            let median_ns = f.next()?.parse().ok()?;
            let mad_ns = f.next()?.parse().ok()?;
            b.stats.insert(
                (unit.to_owned(), name.to_owned()),
                Stats { median_ns, mad_ns },
            );
        }
        Some(b)
    }

    /// Write it at `path`, over what the file held for the same
    /// benchmarks and keeping the others.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut all = Self::load(path).unwrap_or_default();
        all.stats
            .extend(self.stats.iter().map(|(k, v)| (k.clone(), *v)));
        let mut text = format!("{HEADER}\n");
        for ((unit, name), s) in &all.stats {
            text.push_str(&format!(
                "{unit}\t{name}\t{:.3}\t{:.3}\n",
                s.median_ns, s.mad_ns
            ));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// How a result compares with its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// No result in the baseline.
    New,
    /// Within the noise: under the threshold, or under the two MADs.
    Same(f64),
    Regressed(f64),
    Improved(f64),
}

/// `now` against `then`: the change in median, in percent, counts when it
/// passes `noise` percent and the two results' MADs together.
///
/// A median under the clock's tick is saved as 0; the percent is then taken
/// against 1 ns.
#[must_use]
pub fn compare(now: Stats, then: Option<Stats>, noise: f64) -> Change {
    let Some(then) = then else {
        return Change::New;
    };
    let delta = now.median_ns - then.median_ns;
    let pct = delta / then.median_ns.max(1.0) * 100.0;
    if pct.abs() <= noise || delta.abs() <= now.mad_ns + then.mad_ns {
        Change::Same(pct)
    } else if delta > 0.0 {
        Change::Regressed(pct)
    } else {
        Change::Improved(pct)
    }
}

impl Change {
    /// The JSON `change` word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Same(_) => "none",
            Self::Regressed(_) => "regressed",
            Self::Improved(_) => "improved",
        }
    }

    #[must_use]
    pub const fn pct(self) -> Option<f64> {
        match self {
            Self::New => None,
            Self::Same(p) | Self::Regressed(p) | Self::Improved(p) => Some(p),
        }
    }

    /// As the human line ends: `+3.10% regressed`.
    #[must_use]
    pub fn shown(self) -> String {
        match self {
            Self::New => "new, not in the baseline".to_owned(),
            Self::Same(p) => format!("{p:+.2}% within noise"),
            Self::Regressed(p) => format!("{p:+.2}% regressed"),
            Self::Improved(p) => format!("{p:+.2}% improved"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Baseline, Change, NOISE, Stats, check_name, compare};

    const fn s(median_ns: f64, mad_ns: f64) -> Stats {
        Stats { median_ns, mad_ns }
    }

    #[test]
    fn zero_baseline_is_compared() {
        assert_eq!(
            compare(s(7.0, 7.0), Some(s(0.0, 0.0)), 50.0),
            Change::Same(700.0)
        );
        assert_eq!(
            compare(s(90.0, 1.0), Some(s(0.0, 0.0)), 50.0),
            Change::Regressed(9000.0)
        );
    }

    #[test]
    fn changes() {
        assert_eq!(compare(s(100.0, 1.0), None, NOISE), Change::New);
        assert_eq!(
            compare(s(101.0, 0.1), Some(s(100.0, 0.1)), NOISE),
            Change::Same(1.0)
        );
        assert_eq!(
            compare(s(110.0, 1.0), Some(s(100.0, 1.0)), NOISE),
            Change::Regressed(10.0)
        );
        assert_eq!(
            compare(s(90.0, 1.0), Some(s(100.0, 1.0)), NOISE),
            Change::Improved(-10.0)
        );
        // Past the threshold, but no further than the spread.
        assert_eq!(
            compare(s(110.0, 6.0), Some(s(100.0, 5.0)), NOISE),
            Change::Same(10.0)
        );
        assert_eq!(Change::Regressed(3.1).shown(), "+3.10% regressed");
    }

    #[test]
    fn names() {
        assert!(check_name("--baseline", "main").is_ok());
        assert!(check_name("--baseline", "v0.1-rc_2").is_ok());
        for bad in ["", ".x", "a/b", "a\\b", "a b", ".."] {
            assert!(check_name("--baseline", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn save_merges() {
        let dir = std::env::temp_dir().join(format!("nabi-baseline-{}", std::process::id()));
        let path = super::path(&dir, "main");
        let key = |n: &str| ("u-bench".to_owned(), n.to_owned());
        let mut a = Baseline::default();
        a.stats.insert(key("x"), s(1.0, 0.5));
        a.stats.insert(key("y"), s(2.0, 0.5));
        a.save(&path).unwrap();
        let mut b = Baseline::default();
        b.stats.insert(key("y"), s(3.0, 0.25));
        b.save(&path).unwrap();
        let got = Baseline::load(&path).unwrap();
        assert_eq!(got.stats[&key("x")], s(1.0, 0.5));
        assert_eq!(got.stats[&key("y")], s(3.0, 0.25));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
