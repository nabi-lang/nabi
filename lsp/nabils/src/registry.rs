//! The package index as the server sees it: what `nabi` has cached, read
//! on demand and never fetched (`Host::index`).

/// A package index read from the cache.
pub trait Index: Send {
    /// Every package name it holds.
    fn names(&mut self) -> Vec<String>;
    /// What it holds of package `name`; `None` when it lacks it.
    fn package(&mut self, name: &str) -> Option<Package>;
}

/// One package of an index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    /// Its description, where a cached copy of the package says.
    pub description: Option<String>,
    /// Its versions, newest first.
    pub releases: Vec<Release>,
}

/// One version of a package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub yanked: bool,
    /// Its feature names.
    pub features: Vec<String>,
}

impl Package {
    /// The newest version not yanked.
    pub fn latest(&self) -> Option<&Release> {
        self.releases.iter().find(|r| !r.yanked)
    }
}

/// What `nabi` gives the server beyond the compiler.
#[derive(Default)]
pub struct Host {
    /// Each package's dependencies (see `Deps`).
    pub deps: Option<crate::Deps>,
    /// The cached index, for `nabi.nabion` completion and hover.
    pub index: Option<Box<dyn Index>>,
}
