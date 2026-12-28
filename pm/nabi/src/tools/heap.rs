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
    /// The functions in progress on the thread that wrote it, innermost
    /// first.
    stack: Vec<String>,
    roots: Vec<Root>,
    /// Sorted by address.
    objects: Vec<Object>,
    /// `(offset, address)`, each object's at `Object::refs`.
    refs: Vec<(u32, u64)>,
    /// Object, bytes and return addresses.
    samples: Vec<(u64, u64, Vec<u64>)>,
    calls: HashMap<u64, Call>,
}

/// A word outside the heap that holds an object.
struct Root {
    kind: u64,
    at: u64,
    /// 0: the thread that wrote the profile.
    thread: u64,
    /// Its call in `Profile::stack`, from 1; 0: unknown.
    call: usize,
    name: String,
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
                b'C' => p.stack.push(self.text()?),
                b'R' => p.roots.push(Root {
                    kind: self.num()?,
                    at: self.num()?,
                    thread: self.num()?,
                    call: usize::try_from(self.num()?).ok()?,
                    name: self.text()?,
                }),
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

/// The kinds of root; 3 is what a thread started with.
const LOCAL: u64 = 0;
const STATIC: u64 = 1;
const PIN: u64 = 2;

/// Who holds roots, in the order memory is credited: what one of an
/// earlier `turn` reaches is not a later one's.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Owner<'a> {
    turn: Turn,
    /// Owners of one thread share nothing: one call passed it to the next.
    thread: u64,
    kind: u64,
    /// A function's, before those unknown.
    unknown: bool,
    /// The calls inside it: the outermost comes first.
    inside: std::cmp::Reverse<usize>,
    name: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Turn {
    /// The program's statics and pins: they stay when functions return.
    Lasting,
    /// Functions' variables and what threads started with.
    Running,
    /// The library's own.
    Library,
}

impl<'a> Owner<'a> {
    /// The owner of `r`. What a library function holds is its nearest
    /// caller's outside the library.
    fn of(r: &'a Root, p: &'a Profile) -> Self {
        let library = nabic_core::in_toolchain;
        let own = |c: &usize| !library(&p.stack[c - 1]);
        let call = match r.call {
            0 => 0,
            c => (c..=p.stack.len()).find(own).unwrap_or(c),
        };
        let name = match call {
            0 => &r.name,
            c => p.stack.get(c - 1).map_or("", String::as_str),
        };
        let turn = match r.kind {
            _ if library(name) => Turn::Library,
            STATIC | PIN => Turn::Lasting,
            _ => Turn::Running,
        };
        Self {
            turn,
            thread: r.thread,
            kind: r.kind,
            unknown: name.is_empty(),
            inside: std::cmp::Reverse(call),
            name,
        }
    }

    /// The same owner, wherever a recursion has it.
    fn same(&self, o: &Self) -> bool {
        (self.turn, self.thread, self.kind, self.name) == (o.turn, o.thread, o.kind, o.name)
    }

    fn text(&self) -> String {
        match (self.kind, self.name) {
            (LOCAL, "") if self.thread == 0 => "local variables".to_owned(),
            (LOCAL, "") => "local variables of another thread".to_owned(),
            (LOCAL, f) => format!("local variables of {f}"),
            (STATIC, "") => "a static".to_owned(),
            (STATIC, s) => format!("static {s}"),
            (PIN, _) => "pinned (gc::pin)".to_owned(),
            _ => "a thread's closure".to_owned(),
        }
    }
}

/// The profile as a graph: the owners, then the objects.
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
        let mut owners: Vec<Owner<'_>> = Vec::new();
        let mut held = Vec::new();
        for r in &p.roots {
            let o = Owner::of(r, p);
            let i = owners.iter().position(|x| x.same(&o));
            let i = i.unwrap_or_else(|| {
                owners.push(o);
                owners.len() - 1
            });
            owners[i].inside = owners[i].inside.min(o.inside);
            held.extend(find(r.at).map(|to| (i, to)));
        }
        let mut order: Vec<usize> = (0..owners.len()).collect();
        order.sort_unstable_by_key(|&i| owners[i]);
        let first = owners.len();
        let mut next = vec![Vec::new(); first + p.objects.len()];
        for (i, to) in held {
            let at = order.iter().position(|&o| o == i).unwrap_or_default();
            next[at].push((0, first + to));
        }
        let owners = order.into_iter().map(|i| owners[i]).collect();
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
        self.owners.len()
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
        let held = self.held();
        self.by_owner(&held, &mut s);
        self.paths(&held, &mut s);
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

    /// What each owner alone keeps alive.
    fn by_owner(&self, held: &Held, s: &mut String) {
        let (mut kept, mut shared) = (HashMap::<String, u64>::default(), 0);
        for (o, h) in self.p.objects.iter().zip(&held.objects) {
            match h.by {
                _ if h.shared => shared += o.size,
                Some(i) => *kept.entry(self.owners[i].text()).or_default() += o.size,
                None => {}
            }
        }
        let mut rows: Vec<(u64, String)> = kept.into_iter().map(|(n, b)| (b, n)).collect();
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
        if shared > 0 {
            let _ = writeln!(
                s,
                "  {:>10}  {:>5}  held by more than one of them",
                size(shared),
                self.pct(shared)
            );
        }
    }

    /// Who each object is credited to, and the shortest path from there.
    fn held(&self) -> Held {
        let mut paths = Paths::default();
        let mut objects = vec![Hold::default(); self.p.objects.len()];
        let mut queue = Queue::new();
        // By object: the last round to reach it, and to reach it from an
        // object.
        let mut seen = vec![(0, 0); objects.len()];
        let mut round = 0;
        for turn in [Turn::Lasting, Turn::Running, Turn::Library] {
            let all: Vec<usize> = (0..self.first())
                .filter(|&i| self.owners[i].turn == turn)
                .collect();
            // Functions one after another, the outermost first; statics
            // together, each object from the nearest.
            let step = if turn == Turn::Running { 1 } else { all.len() };
            self.share(&all, &mut objects);
            for from in all.chunks(step.max(1)) {
                round += 1;
                self.inner(from, &objects, &mut seen, round);
                // First from what nothing else of theirs refers to: a list,
                // not its buffer, which a call growing it has too.
                for outer in [true, false] {
                    for &i in from {
                        let start = paths.add(None, 0, i as u64);
                        for &(_, to) in &self.next[i] {
                            if outer && seen[to - self.first()].1 == round {
                                continue;
                            }
                            self.hold(to, i, start, "", &mut paths, &mut objects, &mut queue);
                        }
                    }
                    while let Some((i, by, path)) = queue.pop_front() {
                        for &(off, to) in &self.next[i] {
                            let field = self.field(self.object(i).ty, off);
                            self.hold(to, by, path, field, &mut paths, &mut objects, &mut queue);
                        }
                    }
                }
            }
        }
        Held { paths, objects }
    }

    /// Object `to` is `by`'s, one step on from `path`, unless it is held.
    #[allow(clippy::too_many_arguments)] // the state of one walk
    fn hold(
        &self,
        to: usize,
        by: usize,
        path: usize,
        field: &str,
        paths: &mut Paths,
        objects: &mut [Hold],
        queue: &mut Queue,
    ) {
        let h = &mut objects[to - self.first()];
        if h.by.is_none() {
            let field = paths.field(field);
            let path = paths.step(path, field, u64::from(self.object(to).ty));
            (h.by, h.path) = (Some(by), path);
            queue.push_back((to, by, path));
        }
    }

    /// Mark in `seen` what the owners `from` reach past the held `objects`.
    fn inner(&self, from: &[usize], objects: &[Hold], seen: &mut [(u32, u32)], round: u32) {
        let mut stack = from.to_vec();
        while let Some(i) = stack.pop() {
            for &(_, to) in &self.next[i] {
                let k = to - self.first();
                if objects[k].by.is_some() {
                    continue;
                }
                if i >= self.first() && i != to {
                    seen[k].1 = round;
                }
                if seen[k].0 != round {
                    seen[k].0 = round;
                    stack.push(to);
                }
            }
        }
    }

    /// Set `shared` of the objects no earlier turn took that more than
    /// one of the owners `from` reaches; one thread's count as one.
    fn share(&self, from: &[usize], objects: &mut [Hold]) {
        const MANY: usize = usize::MAX;
        // By object: the group that reaches it, `MANY` when two do.
        let mut group = vec![None; objects.len()];
        let mut stack = Vec::new();
        for &i in from {
            // The first of its thread's.
            let o = &self.owners[i];
            let g = if o.turn == Turn::Running {
                from.iter()
                    .copied()
                    .find(|&j| self.owners[j].thread == o.thread)
            } else {
                None
            };
            let g = g.unwrap_or(i);
            stack.push((i, g));
            while let Some((i, g)) = stack.pop() {
                for &(_, to) in &self.next[i] {
                    let k = to - self.first();
                    let new = match group[k] {
                        _ if objects[k].by.is_some() => continue,
                        None => g,
                        Some(old) if old == g || old == MANY => continue,
                        Some(_) => MANY,
                    };
                    group[k] = Some(new);
                    objects[k].shared = new == MANY;
                    stack.push((to, new));
                }
            }
        }
    }

    /// The paths to the objects of the largest types.
    fn paths(&self, held: &Held, s: &mut String) {
        let paths = &held.paths;
        s.push_str("\nhow the largest types are reached\n");
        let mut again = false;
        for (bytes, _, ty) in self.types().into_iter().take(PATHS) {
            let mut by: HashMap<usize, u64> = HashMap::default();
            let of = self.p.objects.iter().zip(&held.objects);
            for (o, h) in of.filter(|(o, h)| o.ty == ty && h.by.is_some()) {
                *by.entry(h.path).or_default() += o.size;
            }
            let mut by: Vec<_> = by.into_iter().collect();
            by.sort_unstable_by_key(|&(p, b)| (std::cmp::Reverse(b), p));
            let _ = writeln!(s, "  {}, {}", self.type_name(ty), size(bytes));
            for &(p, b) in by.iter().take(3) {
                let _ = writeln!(s, "  {:>10}  {}", size(b), self.path_text(paths, p));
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
                s = self.owners[n.what as usize].text();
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

/// Nodes to go on from: each with its owner and its path.
type Queue = std::collections::VecDeque<(usize, usize, usize)>;

/// What [`Graph::held`] finds.
struct Held {
    paths: Paths,
    /// As `Profile::objects`.
    objects: Vec<Hold>,
}

#[derive(Clone, Default)]
struct Hold {
    /// Its owner; `None`: nobody known.
    by: Option<usize>,
    /// Independent owners hold it too.
    shared: bool,
    /// In `Held::paths`.
    path: usize,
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
        rec(&mut b, b'C', &[], Some("app::walk"));
        rec(&mut b, b'R', &[1, 0x1000, 0, 0], Some("app::HEAD"));
        rec(&mut b, b'R', &[1, 0x1000 + 32 * 9, 0, 0], Some("app::TAIL"));
        rec(&mut b, b'R', &[0, 0x1000, 0, 1], Some(""));
        rec(&mut b, b'R', &[0, 0x9000, 0, 1], Some(""));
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

    /// The report on objects 1 to `n`, a KiB each and none in another,
    /// that `roots` (kind, object, thread, call, name) hold while `stack`
    /// is in progress.
    fn owners(stack: &[&str], n: u64, roots: &[(u64, u64, u64, u64, &str)]) -> String {
        let mut b = [MAGIC, &[VERSION]].concat();
        for f in stack {
            rec(&mut b, b'C', &[], Some(f));
        }
        for &(kind, at, thread, call, name) in roots {
            rec(&mut b, b'R', &[kind, at, thread, call], Some(name));
        }
        for at in 1..=n {
            rec(&mut b, b'O', &[at, 1, 1024, 0], None);
        }
        b.push(b'E');
        let r = report(&b).unwrap();
        let from = r.find("  owner\n").unwrap() + 8;
        r[from..].split("\n\n").next().unwrap().to_owned()
    }

    const GROW: &str = "core::collections::list::List::push_grown";

    /// The library's frames count as the caller's, and what a function was
    /// passed as the caller's that has it too.
    #[test]
    fn the_outermost_function_of_the_program_owns() {
        let stack = [GROW, "std::fs::read", "app::fill", "main"];
        let r = owners(
            &stack,
            3,
            &[(0, 1, 0, 1, ""), (0, 2, 0, 3, ""), (0, 2, 0, 4, "")],
        );
        assert_eq!(
            r,
            "     1.0 KiB  33.3%  local variables of app::fill\n     \
             1.0 KiB  33.3%  local variables of main"
        );
        // A recursion is one owner, as far out as it goes.
        let stack = [GROW, "app::rec", "app::mid", "app::rec", "main"];
        let r = owners(
            &stack,
            1,
            &[(0, 1, 0, 3, ""), (0, 1, 0, 1, ""), (0, 1, 0, 4, "")],
        );
        assert_eq!(r, "     1.0 KiB  100.0%  local variables of app::rec");
        // No caller of the program's: the library's own name.
        let r = owners(&[GROW], 1, &[(0, 1, 0, 1, "")]);
        assert_eq!(
            r,
            format!("     1.0 KiB  100.0%  local variables of {GROW}")
        );
    }

    /// Two statics or two threads share; the library's statics do not
    /// share with the program.
    #[test]
    fn independent_owners_share() {
        let many = "     1.0 KiB  100.0%  held by more than one of them";
        assert_eq!(
            owners(&[], 1, &[(1, 1, 0, 0, "A"), (1, 1, 0, 0, "B")]),
            many
        );
        let two = [(0, 1, 0, 1, ""), (0, 1, 2, 0, "")];
        assert_eq!(owners(&["main"], 1, &two), many);
        let r = owners(&[], 1, &[(1, 1, 0, 0, "core::task::Q"), (3, 1, 1, 0, "")]);
        assert_eq!(r, "     1.0 KiB  100.0%  a thread's closure");
        let r = owners(&["main"], 1, &[(1, 1, 0, 0, "A"), (0, 1, 0, 1, "")]);
        assert_eq!(r, "     1.0 KiB  100.0%  static A");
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
