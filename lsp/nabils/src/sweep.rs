//! Package-wide diagnostics: a check of the package roots reports the
//! files no buffer is open for. One such sweep runs at a time, only
//! when no buffer check is due or running and the edits have settled
//! (`SWEEP_SETTLE`), so typing never waits for one.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Quiet time after an edit before a package check starts.
pub(crate) const SWEEP_SETTLE: Duration = Duration::from_millis(400);

/// A finished sweep: the package directory and its roots' checks.
pub(crate) type Swept = (PathBuf, Vec<Analysis>);

impl<W: Write> Server<W> {
    /// Check `path`'s package again once edits settle.
    pub(crate) fn sweep_later(&mut self, path: &Path) {
        if !self.settings.package {
            return;
        }
        let Some(pkg) = nabic_interface::discover(path)
            .ok()
            .filter(|p| !p.anonymous)
        else {
            return;
        };
        let dir = std::path::absolute(&pkg.dir).unwrap_or(pkg.dir);
        if !self.sweeps.contains(&dir) {
            self.sweeps.push(dir);
        }
    }

    /// How long until a sweep is due; `None` while any check runs or a
    /// buffer check is due.
    pub(crate) fn sweep_due(&self) -> Option<Duration> {
        if self.sweeps.is_empty()
            || self.sweeping.is_some()
            || self.running.is_some()
            || self.docs.values().any(|d| self.ready(d))
        {
            return None;
        }
        Some(
            self.edited
                .map_or(Duration::ZERO, |t| SWEEP_SETTLE.saturating_sub(t.elapsed())),
        )
    }

    /// Check the first waiting package in the background; `swept`
    /// takes the result.
    pub(crate) fn start_sweep(&mut self) {
        while !self.sweeps.is_empty() {
            let dir = self.sweeps.remove(0);
            let Some(jobs) = self.package_checks(&dir) else {
                continue;
            };
            if self.mode == Mode::Embedded {
                let found: Vec<Analysis> = jobs.into_iter().map(|j| j()).collect();
                self.report_sweep(&dir, &found);
                return;
            }
            let (done, result) = mpsc::channel();
            self.sweeping = Some(result);
            let events = self.events.clone();
            std::thread::spawn(move || {
                let found = jobs.into_iter().map(|j| j()).collect();
                let _ = done.send((dir, found));
                let _ = events.send(Event::Swept);
            });
            return;
        }
    }

    /// The checks covering every file of the package at `dir`: its
    /// library, then its executable (which mounts the library).
    fn package_checks(&mut self, dir: &Path) -> Option<Vec<Job>> {
        let root = nabic_interface::root_file(dir)?;
        let pkg = nabic_interface::discover(&root)
            .ok()
            .filter(|p| !p.anonymous)?;
        self.ensure_deps(&root);
        let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let main = abs(&pkg.root);
        let mut roots = Vec::new();
        if let Some(lib) = pkg.library.as_deref().map(abs).filter(|l| *l != main) {
            let text = self.text_of(&lib);
            roots.push(self.root(&lib, &lib, &text, None));
        }
        let library = pkg.library.as_deref().map(|l| (pkg.name.as_str(), abs(l)));
        let text = self.text_of(&main);
        roots.push(self.root(&main, &main, &text, library));
        let levels = self.check_levels();
        Some(
            roots
                .into_iter()
                .map(|r| {
                    let levels = levels.clone();
                    Box::new(move || r.check(&levels)) as Job
                })
                .collect(),
        )
    }

    /// `path` as open, else as on disk.
    fn text_of(&self, path: &Path) -> String {
        self.docs
            .iter()
            .find(|(uri, _)| uri_path(uri) == path)
            .map(|(_, d)| d.text.clone())
            .or_else(|| std::fs::read_to_string(path).ok())
            .unwrap_or_default()
    }

    /// Take the finished sweep, if it is: report each closed file of the
    /// package, clearing those it reported before that are clean now.
    pub(crate) fn swept(&mut self) {
        let Some(Ok((dir, found))) = self.sweeping.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        self.sweeping = None;
        self.report_sweep(&dir, &found);
    }

    /// Report sweep `found` of the package at `dir`.
    fn report_sweep(&mut self, dir: &Path, found: &[Analysis]) {
        if !self.settings.package {
            return;
        }
        let open: Vec<PathBuf> = self.docs.keys().map(|u| uri_path(u)).collect();
        let mut files: Vec<(PathBuf, Vec<Json>)> = Vec::new();
        for a in found {
            for d in &a.diags {
                let Some(p) = a.diag_path(d) else {
                    continue;
                };
                let path = PathBuf::from(&p);
                if !path.starts_with(dir) || open.contains(&path) {
                    continue;
                }
                let j = diag_json(d, &path_uri(&path), a.text_of(&p).unwrap_or(""));
                match files.iter_mut().find(|(f, _)| *f == path) {
                    Some((_, js)) if js.contains(&j) => {}
                    Some((_, js)) => js.push(j),
                    None => files.push((path, vec![j])),
                }
            }
        }
        for p in self.swept.remove(dir).unwrap_or_default() {
            if !open.contains(&p) && !files.iter().any(|(f, _)| *f == p) {
                self.publish_wide(&p, Vec::new());
            }
        }
        let now = files.iter().map(|(p, _)| p.clone()).collect();
        for (p, js) in files {
            self.publish_wide(&p, js);
        }
        self.swept.insert(dir.to_path_buf(), now);
    }

    /// Report a closed file's diagnostics when they changed.
    fn publish_wide(&mut self, path: &Path, items: Vec<Json>) {
        let known = self.reports.get(path);
        if known.is_some_and(|r| r.items == items) || (known.is_none() && items.is_empty()) {
            return;
        }
        self.publish(&path_uri(path), items);
    }

    /// `packageDiagnostics` turned off: clear every closed file a sweep
    /// reported.
    pub(crate) fn clear_package(&mut self) {
        self.sweeps.clear();
        let open: Vec<PathBuf> = self.docs.keys().map(|u| uri_path(u)).collect();
        let files: Vec<PathBuf> = self.swept.drain().flat_map(|(_, fs)| fs).collect();
        for p in files {
            if !open.contains(&p) {
                self.publish_wide(&p, Vec::new());
            }
        }
    }
}
