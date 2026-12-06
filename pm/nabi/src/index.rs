//! The language server's view of the package index: the clone
//! `nabi search --offline` reads, never fetched here. A description comes
//! from a cached copy of the package's newest version, when there is one.

use crate::{archive, git, home, registry};
use nabic_nabion::Doc;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a read of the index's names serves.
const FRESH: Duration = Duration::from_secs(60);

/// The default index as cached in `$NABI_HOME`.
pub(crate) struct Cached {
    home: PathBuf,
    url: String,
    names: Option<(Instant, Vec<String>)>,
}

impl Cached {
    pub(crate) fn new() -> Self {
        Self {
            home: home(),
            url: registry::DEFAULT.to_owned(),
            names: None,
        }
    }

    fn cache(&self) -> Option<git::Cache> {
        registry::open(&self.home, &self.url, true, true).ok()
    }
}

impl nabils::Index for Cached {
    fn names(&mut self) -> Vec<String> {
        if let Some((_, names)) = self.names.as_ref().filter(|(at, _)| at.elapsed() < FRESH) {
            return names.clone();
        }
        let names = self
            .cache()
            .and_then(|c| registry::names(&c, &self.url, false).ok())
            .unwrap_or_default();
        self.names = Some((Instant::now(), names.clone()));
        names
    }

    fn package(&mut self, name: &str) -> Option<nabils::Package> {
        let cache = self.cache()?;
        let mut entries = registry::entries(&cache, &self.url, name).ok()?;
        entries.sort_by(|a, b| b.version.cmp(&a.version));
        let first = entries.first()?;
        let latest = entries.iter().find(|e| !e.yanked).unwrap_or(first);
        Some(nabils::Package {
            name: first.name.clone(),
            description: description(&self.home, latest),
            releases: entries
                .iter()
                .map(|e| nabils::Release {
                    version: e.version.to_string(),
                    yanked: e.yanked,
                    features: e.features.iter().map(|(f, _)| f.clone()).collect(),
                })
                .collect(),
        })
    }
}

/// The `description` of `e`'s manifest, from its unpacked archive or git
/// checkout, when either is cached.
fn description(home: &Path, e: &registry::Entry) -> Option<String> {
    let archive = e.archive.as_deref().map(|sum| archive::dir(home, sum));
    let checkout = home.join("cache/git/checkouts").join(&e.rev);
    [archive, Some(checkout)]
        .into_iter()
        .flatten()
        .find_map(|dir| {
            let text = std::fs::read_to_string(dir.join(crate::MANIFEST)).ok()?;
            let doc = Doc::parse(&text, crate::MANIFEST).ok()?;
            let d = doc.root().record("Package").ok()?.opt("description")?;
            d.string().ok()
        })
}
