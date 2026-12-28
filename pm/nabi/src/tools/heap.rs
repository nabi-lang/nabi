//! `nabi inspect` of a heap profile (`bare::gc::heap_profile`,
//! `NABIR_HEAP_PROFILE`): what uses the memory, what keeps it alive and
//! where it was allocated. `nabir_gc::profile` has the format.

use nabic_core::HashMap;
use std::fmt::Write as _;

/// A profile's first bytes; its version follows.
pub(crate) const MAGIC: &[u8] = b"NABIHEAP";
const VERSION: u8 = 1;

/// Types and paths listed; the rest is a line of its own.
const ROWS: usize = 12;
/// Types whose paths are shown.
const PATHS: usize = 5;

/// The runtime's own type ids.
const PLAIN: u32 = 1;
const WORDS: u32 = 2;
const WEAK: u32 = 3;

#[derive(Default)]
struct Profile {
    sampled: bool,
    ms: u64,
    types: HashMap<u32, Type>,
    /// Kind and name, and the address it holds.
    roots: Vec<(u64, String, u64)>,
    /// Sorted by address.
    objects: Vec<Object>,
    /// `(offset, address)`, each object's at `Object::refs`.
    refs: Vec<(u32, u64)>,
    /// Object, bytes and return addresses.
    samples: Vec<(u64, u64, Vec<u64>)>,
    calls: HashMap<u64, Call>,
}

struct Type {
    name: String,
    /// A buffer's element size, else 0.
    stride: u32,
    fields: Vec<(u32, String)>,
}

struct Object {
    at: u64,
    ty: u32,
    size: u64,
    refs: std::ops::Range<usize>,
}

#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Call {
    name: String,
    path: String,
    line: u64,
}

impl Call {
    fn library(&self) -> bool {
        nabic_core::in_toolchain(&self.name)
    }

    fn text(&self) -> String {
        if self.path.is_empty() {
            return self.name.clone();
        }
        format!("{} at {}:{}", self.name, self.path, self.line)
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.at)?;
        self.at += 1;
        Some(b)
    }

    fn num(&mut self) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f).checked_shl(shift)?;
            shift += 7;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
    }

    fn text(&mut self) -> Option<String> {
        let n = usize::try_from(self.num()?).ok()?;
        let b = self.buf.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(String::from_utf8_lossy(b).into_owned())
    }

    /// Every record up to the end one; `None` when it is cut short.
    fn profile(&mut self) -> Option<Profile> {
        let mut p = Profile::default();
        loop {
            match self.byte()? {
                b'H' => (p.sampled, p.ms) = (self.num()? != 0, self.num()?),
                b'T' => {
                    let id = u32::try_from(self.num()?).ok()?;
                    let stride = u32::try_from(self.num()?).ok()?;
                    let text = self.text()?;
                    let mut lines = text.lines();
                    let name = lines.next().unwrap_or_default().to_owned();
                    let fields = lines
                        .filter_map(|l| l.split_once(' '))
                        .filter_map(|(o, f)| Some((o.parse().ok()?, f.to_owned())))
                        .collect();
                    p.types.insert(
                        id,
                        Type {
                            name,
                            stride,
                            fields,
                        },
                    );
                }
                b'R' => {
                    let (kind, at) = (self.num()?, self.num()?);
                    p.roots.push((kind, self.text()?, at));
                }
                b'O' => {
                    let (at, ty, size) = (self.num()?, self.num()?, self.num()?);
                    let from = p.refs.len();
                    for _ in 0..self.num()? {
                        let off = u32::try_from(self.num()?).unwrap_or(u32::MAX);
                        p.refs.push((off, self.num()?));
                    }
                    p.objects.push(Object {
                        at,
                        ty: u32::try_from(ty).ok()?,
                        size,
                        refs: from..p.refs.len(),
                    });
                }
                b'F' => {
                    let pc = self.num()?;
                    let (name, path) = (self.text()?, self.text()?);
                    let line = self.num()?;
                    p.calls.insert(pc, Call { name, path, line });
                }
                b'A' => {
                    let (at, weight) = (self.num()?, self.num()?);
                    let pcs = (0..self.num()?)
                        .map(|_| self.num())
                        .collect::<Option<_>>()?;
                    p.samples.push((at, weight, pcs));
                }
                b'E' => {
                    p.objects.sort_by_key(|o| o.at);
                    return Some(p);
                }
                _ => return None,
            }
        }
    }
}

/// The report on the profile `bytes`.
pub(crate) fn report(bytes: &[u8]) -> Result<String, String> {
    match bytes.get(MAGIC.len()) {
        Some(&VERSION) => {}
        Some(v) => {
            return Err(format!(
                "a heap profile of format {v}, and this toolchain reads format {VERSION}: use the \
                 `nabi` that built the program"
            ));
        }
        None => return Err("a heap profile cut short: run the program again".to_owned()),
    }
    let mut r = Reader {
        buf: bytes,
        at: MAGIC.len() + 1,
    };
    let p = r
        .profile()
        .ok_or("a heap profile cut short: run the program again")?;
    Ok(Graph::new(&p).report())
}

/// Who holds a root: the statics, a function's locals, ...
type Owner<'a> = (u64, &'a str);

fn owner_text((kind, name): Owner<'_>) -> String {
    match (kind, name) {
        (0, "") => "local variables".to_owned(),
        (0, f) => format!("local variables of {f}"),
        (1, "") => "a static".to_owned(),
        (1, s) => format!("static {s}"),
        (2, _) => "pinned (gc::pin)".to_owned(),
        _ => "a thread's closure".to_owned(),
    }
}

/// Whether what `o` holds stays when functions return and threads end.
const fn lasting(o: Owner<'_>) -> bool {
    matches!(o.0, 1 | 2)
}

/// The profile as a graph: node 0 stands for the program, then the
/// owners, then the objects.
struct Graph<'a> {
    p: &'a Profile,
    owners: Vec<Owner<'a>>,
    /// Successors and the offset each was found at.
    next: Vec<Vec<(u32, usize)>>,
    total: u64,
}

impl<'a> Graph<'a> {
    fn new(p: &'a Profile) -> Self {
        let find = |at: u64| p.objects.binary_search_by_key(&at, |o| o.at).ok();
        let mut owners: Vec<Owner<'_>> = p.roots.iter().map(|(k, n, _)| (*k, n.as_str())).collect();
        owners.sort_unstable();
        owners.dedup();
        let first = 1 + owners.len();
        let mut next = vec![Vec::new(); first + p.objects.len()];
        for (k, n, at) in &p.roots {
            let i = owners.iter().position(|&o| o == (*k, n.as_str()));
            if let (Some(i), Some(o)) = (i, find(*at)) {
                next[1 + i].push((0, first + o));
            }
        }
        for (i, o) in p.objects.iter().enumerate() {
            next[first + i] = p.refs[o.refs.clone()]
                .iter()
                .filter_map(|&(off, to)| Some((off, first + find(to)?)))
                .collect();
        }
        Self {
            p,
            owners,
            next,
            total: p.objects.iter().map(|o| o.size).sum(),
        }
    }

    const fn first(&self) -> usize {
        1 + self.owners.len()
    }

    /// The object at node `n` (past the owners).
    fn object(&self, n: usize) -> &'a Object {
        &self.p.objects[n - self.first()]
    }

    fn type_name(&self, ty: u32) -> String {
        if let Some(t) = self.p.types.get(&ty) {
            return t.name.clone();
        }
        match ty {
            PLAIN if self.p.types.is_empty() => "str and lists of plain values".to_owned(),
            PLAIN => "str".to_owned(),
            WORDS => "the runtime's (tasks, locks)".to_owned(),
            WEAK => "weak reference".to_owned(),
            _ => format!("type {ty:#x} (no name)"),
        }
    }

    /// The field of a `ty` object at `off`, `""` when unknown.
    fn field(&self, ty: u32, off: u32) -> &'a str {
        /// An object's header.
        const HEADER: u32 = 16;
        let Some(t) = self.p.types.get(&ty) else {
            return "";
        };
        let off = match t.stride {
            0 => off,
            n => off.saturating_sub(HEADER) % n,
        };
        let f = t.fields.iter().find(|(o, _)| *o == off);
        f.map_or("", |(_, f)| f)
    }

    fn report(&self) -> String {
        let mut s = String::new();
        let n = self.p.objects.len();
        let _ = writeln!(
            s,
            "heap after {}.{:03} s{}: {} in {} objects",
            self.p.ms / 1000,
            self.p.ms % 1000,
            if self.p.sampled {
                ", near its largest"
            } else {
                ""
            },
            size(self.total),
            count(n as u64)
        );
        self.by_type(&mut s);
        self.by_owner(&mut s);
        self.paths(&mut s);
        self.sites(&mut s);
        if self.p.types.is_empty() {
            s.push_str(
                "\nnote: the program was built without its types' names: build it with `nabi build \
                 --heap-profile`\n",
            );
        }
        s
    }

    /// `(bytes, objects, type)`, most bytes first.
    fn types(&self) -> Vec<(u64, u64, u32)> {
        let mut by: HashMap<u32, (u64, u64)> = HashMap::default();
        for o in &self.p.objects {
            let e = by.entry(o.ty).or_default();
            e.0 += o.size;
            e.1 += 1;
        }
        let mut v: Vec<_> = by.into_iter().map(|(t, (b, n))| (b, n, t)).collect();
        v.sort_unstable_by_key(|&(b, n, t)| (std::cmp::Reverse((b, n)), t));
        v
    }

    fn by_type(&self, s: &mut String) {
        s.push_str("\nwhat uses the memory\n       bytes      %     objects  type\n");
        let types = self.types();
        for &(b, n, t) in types.iter().take(ROWS) {
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  {:>10}  {}",
                size(b),
                self.pct(b),
                count(n),
                self.type_name(t)
            );
        }
        if let Some(rest) = types.get(ROWS..).filter(|r| !r.is_empty()) {
            let (b, n) = rest.iter().fold((0, 0), |(b, n), t| (b + t.0, n + t.1));
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  {:>10}  {} more types",
                size(b),
                self.pct(b),
                count(n),
                rest.len()
            );
        }
    }

    /// What each owner alone keeps alive. What a static reaches is the
    /// statics', though a function may be at work on it.
    fn by_owner(&self, s: &mut String) {
        let mut taken = vec![false; self.next.len()];
        let mut kept = vec![0; self.first()];
        for last in [true, false] {
            let from: Vec<usize> = (1..self.first())
                .filter(|&i| lasting(self.owners[i - 1]) == last)
                .collect();
            let bytes = self.retained(&from, &mut taken);
            for i in from {
                kept[i] = bytes[i];
            }
        }
        let mut rows: Vec<(u64, String)> = self
            .owners
            .iter()
            .zip(&kept[1..])
            .map(|(&o, &b)| (b, owner_text(o)))
            .filter(|r| r.0 > 0)
            .collect();
        rows.sort_by_key(|(b, n)| (std::cmp::Reverse(*b), n.clone()));
        s.push_str("\nwhat keeps it alive (freed if this let go)\n       bytes      %  owner\n");
        for (b, name) in rows.iter().take(ROWS) {
            let _ = writeln!(s, "  {:>10}  {:>5}  {name}", size(*b), self.pct(*b));
        }
        if let Some(rest) = rows.get(ROWS..).filter(|r| !r.is_empty()) {
            let b = rest.iter().map(|r| r.0).sum();
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  {} more owners",
                size(b),
                self.pct(b),
                rest.len()
            );
        }
        let shared = self.total - rows.iter().map(|r| r.0).sum::<u64>().min(self.total);
        if shared > 0 {
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  held by more than one of them",
                size(shared),
                self.pct(shared)
            );
        }
    }

    /// Bytes each node alone keeps alive among what the owners `from`
    /// reach past the `taken` nodes, which it adds to: the sums over the
    /// subtrees of the dominator tree (Cooper, Harvey and Kennedy).
    fn retained(&self, from: &[usize], taken: &mut [bool]) -> Vec<u64> {
        const NONE: usize = usize::MAX;
        let n = self.next.len();
        let (mut post, mut order) = (vec![NONE; n], Vec::new());
        let root: Vec<(u32, usize)> = from.iter().map(|&i| (0, i)).collect();
        let next = |i: usize| if i == 0 { &root } else { &self.next[i] };
        let mut stack = vec![(0, 0)];
        while let Some(top) = stack.last_mut() {
            if let Some(&(_, to)) = next(top.0).get(top.1) {
                top.1 += 1;
                if !taken[to] {
                    taken[to] = true;
                    stack.push((to, 0));
                }
                continue;
            }
            post[top.0] = order.len();
            order.push(top.0);
            stack.pop();
        }
        let mut before = vec![Vec::new(); n];
        for &i in &order {
            for &(_, to) in next(i).iter().filter(|t| post[t.1] != NONE) {
                before[to].push(i);
            }
        }
        let mut idom = vec![NONE; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &i in order.iter().rev().skip(1) {
                let mut new = NONE;
                for &b in before[i].iter().filter(|&&b| idom[b] != NONE) {
                    if new == NONE {
                        new = b;
                        continue;
                    }
                    let mut a = b;
                    while a != new {
                        while post[a] < post[new] {
                            a = idom[a];
                        }
                        while post[new] < post[a] {
                            new = idom[new];
                        }
                    }
                }
                if idom[i] != new {
                    idom[i] = new;
                    changed = true;
                }
            }
        }
        let mut kept = vec![0; n];
        // Children come before their dominator in postorder.
        for &i in &order {
            if i >= self.first() {
                kept[i] += self.object(i).size;
            }
            if i != 0 {
                kept[idom[i]] += kept[i];
            }
        }
        kept
    }

    /// The shortest path to the objects of the largest types, through a
    /// static if one reaches them.
    fn paths(&self, s: &mut String) {
        let mut paths = Paths::default();
        let n = self.next.len();
        let mut path = vec![usize::MAX; n];
        let mut queue = std::collections::VecDeque::new();
        for last in [true, false] {
            for i in (1..self.first()).filter(|&i| lasting(self.owners[i - 1]) == last) {
                path[i] = paths.add(None, 0, i as u64);
                queue.push_back(i);
            }
            while let Some(i) = queue.pop_front() {
                for &(off, to) in &self.next[i] {
                    if path[to] != usize::MAX {
                        continue;
                    }
                    let from = if i < self.first() {
                        ""
                    } else {
                        self.field(self.object(i).ty, off)
                    };
                    let field = paths.field(from);
                    let ty = u64::from(self.object(to).ty);
                    path[to] = paths.step(path[i], field, ty);
                    queue.push_back(to);
                }
            }
        }
        s.push_str("\nhow the largest types are reached\n");
        let mut again = false;
        for (bytes, _, ty) in self.types().into_iter().take(PATHS) {
            let mut by: HashMap<usize, u64> = HashMap::default();
            for (i, o) in self
                .p
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.ty == ty)
            {
                *by.entry(path[self.first() + i]).or_default() += o.size;
            }
            let mut by: Vec<_> = by.into_iter().filter(|b| b.0 != usize::MAX).collect();
            by.sort_unstable_by_key(|&(p, b)| (std::cmp::Reverse(b), p));
            let _ = writeln!(s, "  {}, {}", self.type_name(ty), size(bytes));
            for &(p, b) in by.iter().take(3) {
                let _ = writeln!(s, "  {:>10}  {}", size(b), self.path_text(&paths, p));
                again |= paths.nodes[p].again;
            }
        }
        if again {
            s.push_str("  (...: the same types again and again, as in a linked list)\n");
        }
    }

    fn path_text(&self, paths: &Paths, p: usize) -> String {
        let mut steps = Vec::new();
        let mut at = Some(p);
        while let Some(i) = at {
            steps.push(i);
            at = paths.nodes[i].from;
        }
        let mut s = String::new();
        for (k, &i) in steps.iter().rev().enumerate() {
            let n = &paths.nodes[i];
            if k == 0 {
                s = owner_text(self.owners[n.what as usize - 1]);
                continue;
            }
            let field = &paths.fields[n.field];
            if !field.is_empty() {
                let _ = write!(s, " .{field}");
            }
            let _ = write!(s, " -> {}", self.type_name(n.what as u32));
        }
        if paths.nodes[p].again {
            s.push_str(" ...");
        }
        s
    }

    /// The program's lines that allocated what lives, by sampled bytes.
    fn sites(&self, s: &mut String) {
        if !self.p.sampled {
            s.push_str(
                "\nnote: where it was allocated is recorded by `nabi run --heap-profile` and under\n\
                 NABIR_HEAP_PROFILE=<file> only\n",
            );
            return;
        }
        let mut sites: HashMap<Call, (u64, HashMap<Vec<Call>, u64>)> = HashMap::default();
        let mut unknown = 0;
        let live = self.p.samples.iter().filter(|(at, ..)| {
            let found = self.p.objects.binary_search_by_key(at, |o| o.at);
            found.is_ok()
        });
        for (_, weight, pcs) in live {
            let mut calls: Vec<Call> = pcs
                .iter()
                .filter_map(|pc| self.p.calls.get(pc).cloned())
                .collect();
            // A function value's thunk repeats its function, the C entry `main`.
            calls.dedup_by(|b, a| b == a || b.name == a.name && b.path.is_empty());
            let Some(i) = calls.iter().position(|c| !c.library()) else {
                unknown += weight;
                continue;
            };
            let e = sites.entry(calls[i].clone()).or_default();
            e.0 += weight;
            let callers = calls[i + 1..]
                .iter()
                .filter(|c| !c.library())
                .take(3)
                .cloned();
            *e.1.entry(callers.collect()).or_default() += weight;
        }
        let mut rows: Vec<_> = sites.into_iter().collect();
        rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
        s.push_str("\nwhere it was allocated (about, from samples)\n");
        if rows.is_empty() {
            s.push_str("  nothing sampled: too little memory, or this target has no stack walk\n");
            return;
        }
        for (site, (bytes, callers)) in rows.iter().take(ROWS) {
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  {}",
                size(*bytes),
                self.pct(*bytes),
                site.text()
            );
            let most = callers
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)));
            for c in most.map_or(&[][..], |(c, _)| c) {
                let _ = writeln!(s, "  {:>19}  called by {}", "", c.text());
            }
        }
        let more: u64 = rows.iter().skip(ROWS).map(|r| r.1.0).sum::<u64>() + unknown;
        if more > 0 {
            let _ = writeln!(s, "  {:>10}  {:>5}  elsewhere", size(more), self.pct(more));
        }
    }

    fn pct(&self, b: u64) -> String {
        format!(
            "{:.1}%",
            (b as f64 * 100.0 / self.total.max(1) as f64).min(100.0)
        )
    }
}

/// Paths from the owners, one per sequence of fields and types; a type
/// that comes again through the same field is the path it first was on.
#[derive(Default)]
struct Paths {
    nodes: Vec<Step>,
    known: HashMap<(usize, usize, u64), usize>,
    fields: Vec<String>,
}

struct Step {
    from: Option<usize>,
    /// Of the step before it (`Paths::fields`).
    field: usize,
    /// An owner's node, or a type id.
    what: u64,
    /// Objects farther along were folded into this.
    again: bool,
}

impl Paths {
    fn field(&mut self, name: &str) -> usize {
        if let Some(i) = self.fields.iter().position(|f| f == name) {
            return i;
        }
        self.fields.push(name.to_owned());
        self.fields.len() - 1
    }

    fn add(&mut self, from: Option<usize>, field: usize, what: u64) -> usize {
        if self.fields.is_empty() {
            self.fields.push(String::new());
        }
        self.nodes.push(Step {
            from,
            field,
            what,
            again: false,
        });
        self.nodes.len() - 1
    }

    /// The path `from` and on through `field` to a `ty` object.
    fn step(&mut self, from: usize, field: usize, ty: u64) -> usize {
        if let Some(&i) = self.known.get(&(from, field, ty)) {
            return i;
        }
        let mut at = Some(from);
        let mut found = None;
        while let Some(i) = at {
            let n = &self.nodes[i];
            if n.from.is_some() && (n.field, n.what) == (field, ty) {
                found = Some(i);
                break;
            }
            at = n.from;
        }
        let i = match found {
            Some(i) => {
                self.nodes[i].again = true;
                i
            }
            None => self.add(Some(from), field, ty),
        };
        self.known.insert((from, field, ty), i);
        i
    }
}

/// `n` bytes in the unit that suits it.
fn size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let (mut v, mut u) = (n as f64 / 1024.0, 0);
    while v >= 1023.95 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

/// `n` with a comma every three digits.
fn count(n: u64) -> String {
    let d = n.to_string();
    let mut s = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(out: &mut Vec<u8>, mut v: u64) {
        while v > 0x7f {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn rec(out: &mut Vec<u8>, tag: u8, nums: &[u64], text: Option<&str>) {
        out.push(tag);
        for &n in nums {
            num(out, n);
        }
        if let Some(t) = text {
            num(out, t.len() as u64);
            out.extend(t.as_bytes());
        }
    }

    /// A static list of ten nodes, the last one another static's too and
    /// the first a local's, and a string only the local's function has.
    fn sample() -> Vec<u8> {
        let mut b = [MAGIC, &[VERSION]].concat();
        rec(&mut b, b'H', &[1, 1500], None);
        rec(&mut b, b'T', &[70, 0], Some("Node\n24 next\n32 name"));
        rec(&mut b, b'T', &[71, 16], Some("[Node]\n8 node"));
        rec(&mut b, b'R', &[1, 0x1000], Some("app::HEAD"));
        rec(&mut b, b'R', &[1, 0x1000 + 32 * 9], Some("app::TAIL"));
        rec(&mut b, b'R', &[0, 0x1000], Some("app::walk"));
        rec(&mut b, b'R', &[0, 0x9000], Some("app::walk"));
        for i in 0..10u64 {
            let at = 0x1000 + 32 * i;
            if i < 9 {
                rec(&mut b, b'O', &[at, 70, 1024, 1, 24, at + 32], None);
            } else {
                rec(&mut b, b'O', &[at, 70, 1024, 0], None);
            }
        }
        rec(&mut b, b'O', &[0x9000, 1, 2048, 0], None);
        rec(
            &mut b,
            b'F',
            &[7],
            Some("core::collections::list::List::push"),
        );
        rec(&mut b, b'0', &[], None);
        b.pop();
        // The path and line of the call above, then the program's own.
        num(&mut b, 1);
        b.push(b'l');
        num(&mut b, 3);
        for (pc, name, line) in [(8, "app::fill", 12), (9, "main", 20)] {
            rec(&mut b, b'F', &[pc], Some(name));
            num(&mut b, 1);
            b.push(b'm');
            num(&mut b, line);
        }
        rec(&mut b, b'A', &[0x1000, 8192, 3, 7, 8, 9], None);
        // A dead sample.
        rec(&mut b, b'A', &[0x7777, 99999, 1, 9], None);
        b.push(b'E');
        b
    }

    #[test]
    fn reports_types_owners_paths_and_sites() {
        let r = report(&sample()).unwrap();
        for want in [
            "heap after 1.500 s, near its largest: 12.0 KiB in 11 objects\n",
            "    10.0 KiB  83.3%          10  Node\n",
            "     2.0 KiB  16.7%           1  str\n",
            // The last node is both statics'.
            "     9.0 KiB  75.0%  static app::HEAD\n",
            "     2.0 KiB  16.7%  local variables of app::walk\n",
            "     1.0 KiB   8.3%  held by more than one of them\n",
            "static app::HEAD -> Node .next -> Node ...\n",
            "local variables of app::walk -> str\n",
            "     8.0 KiB  66.7%  app::fill at m:12\n",
            "called by main at m:20\n",
        ] {
            assert!(r.contains(want), "{want:?} in\n{r}");
        }
        assert!(!r.contains("97.7"), "a dead sample: {r}");
    }

    #[test]
    fn a_bad_file_says_so() {
        let whole = sample();
        for n in [MAGIC.len(), MAGIC.len() + 1, 40, whole.len() - 1] {
            assert!(report(&whole[..n]).unwrap_err().contains("cut short"));
        }
        let mut newer = whole;
        newer[MAGIC.len()] = 9;
        assert!(report(&newer).unwrap_err().contains("format 9"));
    }

    #[test]
    fn units_and_counts() {
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1 << 20), "1.0 MiB");
        assert_eq!(size((1 << 20) - 1), "1.0 MiB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(count(123), "123");
    }
}
