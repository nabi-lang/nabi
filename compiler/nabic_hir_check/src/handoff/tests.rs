//! The alias walks against their plain definitions, and their cost on a
//! recursive value's many edges.

#[allow(clippy::wildcard_imports)]
use crate::handoff::*;

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        #[allow(clippy::cast_possible_truncation)]
        let r = (self.0 >> 33) as u32;
        r % n
    }

    fn place(&mut self, locals: u32) -> Place {
        let len = self.next(4) as usize;
        let path = (0..len)
            .map(|_| {
                if self.next(4) == 0 {
                    ELEM
                } else {
                    self.next(3)
                }
            })
            .collect();
        (LocalId(self.next(locals)), path)
    }
}

/// A state of `n` random edges over a few locals and short paths: dense
/// enough for cycles, prefixes and both ends on one local.
fn random_state(seed: u64, n: usize) -> St {
    let mut rng = Lcg(seed);
    let mut st = St::default();
    for _ in 0..n {
        let (one, two) = (rng.place(6), rng.place(6));
        let edge = match rng.next(4) {
            0 => Edge::Same(one, two),
            1 => Edge::In(one, two),
            2 => Edge::Into(one, two),
            _ => Edge::Taken(one, two),
        };
        if kept(&edge) {
            st.edges.insert(edge);
        }
    }
    for _ in 0..3 {
        let buf = rng.place(6);
        st.dup.insert(extend(&buf, &[ELEM]));
    }
    st
}

/// What a walk from `q` may follow: every edge of its local with an end
/// at, inside or around it.
fn near_scan<'s>(s: &'s St, q: &Place) -> Vec<&'s Edge> {
    s.edges
        .of(q.0)
        .filter(|e| {
            let (a, b) = e.ends();
            overlap(q, a) || overlap(q, b)
        })
        .collect()
}

#[test]
fn near_is_the_scan() {
    for seed in 0..40 {
        let s = random_state(seed, 60);
        let mut near = Near::new(&s.edges);
        let mut g = Lcg(seed + 1000);
        for _ in 0..100 {
            let q = g.place(6);
            assert_eq!(near.of(&q), near_scan(&s, &q), "seed {seed}, {q:?}");
        }
    }
}

/// A place first reached through a part of another keeps that part, even
/// when an empty one reaches it later: `whole` must drop it too.
#[test]
fn whole_is_reach_with_no_sub() {
    let mut later = 0;
    for seed in 0..200 {
        let s = random_state(seed, 16);
        let mut ends = SameEnds::new(&s);
        let mut g = Lcg(seed + 2000);
        for _ in 0..50 {
            let q = g.place(6);
            let all = ends.reach(&q);
            let want: Vec<Place> = all
                .iter()
                .filter(|(sub, _)| sub.is_empty())
                .map(|(_, p)| p.clone())
                .collect();
            assert_eq!(ends.whole(&q), want, "seed {seed}, {q:?}");
            later += usize::from(
                all.iter()
                    .any(|(sub, p)| !sub.is_empty() && ends.whole(p).contains(&q)),
            );
        }
    }
    assert!(later > 0, "no walk where a part is reached first");
}

/// The dups' walks joined once are each walk's places, joined: with
/// classes a part leads back into, and starts in one class.
#[test]
fn whole_union_is_each_whole() {
    let mut back = 0;
    for seed in 0..300 {
        let s = random_state(seed, 16);
        let mut g = Lcg(seed + 3000);
        let starts: Vec<Place> = (0..8).map(|_| g.place(6)).collect();
        let keep = |p: &Place| p.0.0.is_multiple_of(2) || p.1.is_empty();
        let mut ends = SameEnds::new(&s);
        let mut want: BTreeSet<Place> = BTreeSet::new();
        for q in &starts {
            want.extend(ends.whole(q).into_iter().filter(keep));
        }
        let mut ends = SameEnds::new(&s);
        let got = ends.whole_union(&starts, keep);
        let n = got.len();
        let got: BTreeSet<Place> = got.into_iter().collect();
        assert_eq!((n, got), (want.len(), want), "seed {seed}");
        back += usize::from(starts.iter().any(|q| {
            ends.reach(q)
                .iter()
                .any(|(sub, p)| !sub.is_empty() && ends.whole(p).contains(q))
        }));
    }
    assert!(back > 0, "no class a part leads back into");
}

#[test]
fn gone_lookups_are_the_scan() {
    let mut g = Lcg(7);
    let mut gone: BTreeMap<Place, u8> = BTreeMap::new();
    for _ in 0..400 {
        let q = g.place(4);
        assert_eq!(in_gone(&gone, &q), gone.keys().any(|x| within(&q, x)));
        if g.next(2) == 0 {
            let mut want = gone.clone();
            want.retain(|x, _| !within(x, &q));
            drop_within(&mut gone, &q);
            assert_eq!(gone, want);
        } else {
            gone.insert(q, 0);
        }
    }
}

/// A recursive value's summary at a call: thousands of `Same` edges on one
/// local, each at its own deep path. A walk from one place looks at the
/// few ends near it, not at every edge of the local.
#[test]
fn near_looks_only_near() {
    let mut s = St::default();
    let n: u32 = 4000;
    for i in 0..n {
        let path = vec![i % 7, ELEM, i % 5, ELEM, i, 0];
        s.edges
            .insert(Edge::Same((LocalId(1), path), (LocalId(2 + i), Vec::new())));
    }
    let mut near = Near::new(&s.edges);
    for i in 0..n {
        let q = (LocalId(1), vec![i % 7, ELEM, i % 5, ELEM, i]);
        assert_eq!(near.of(&q).len(), 1);
    }
    // The ends are sorted once, then each place's lookups touch only the
    // ends at or inside it and at each of its prefixes.
    assert!(
        near.looked <= 8 * u64::from(n),
        "{} ends looked at for {n} places",
        near.looked
    );
    let (inner, _) = reach_in(&mut near, &(LocalId(1), vec![3, ELEM]), &[]);
    assert!(inner.len() > 1);
}

/// A tree node `T { val, kids: List<T> }` (struct 0, the list struct 2)
/// and a value `V = List(List<V>) | Fn(C)`, `C { env: E }`,
/// `E { vars: List<V>, up: List<E> }` (`V` 3, `List<V>` 4, `C` 5, `E` 6,
/// `List<E>` 7): their path steps.
fn toy_step(t: &HirTy, k: u32, out: &mut Vec<HirTy>) {
    let s = |i| HirTy::Struct(StructId(i));
    let HirTy::Struct(StructId(id)) = t else {
        return;
    };
    let next = match (id, k) {
        (0, 0) => s(1),
        (0, 1) => s(2),
        (2, ELEM) => s(0),
        (3, k) if k == payload(0, 0) => s(4),
        (3, k) if k == payload(1, 0) => s(5),
        (4, ELEM) => s(3),
        (5, 0) | (7, ELEM) => s(6),
        (6, 0) => s(4),
        (6, 1) => s(7),
        _ => return,
    };
    out.push(next);
}

const fn toy_recursive(t: &HirTy) -> bool {
    matches!(t, HirTy::Struct(StructId(0 | 2..=7)))
}

/// Every path of `ty`'s parts up to `MAX_DEPTH` steps.
fn toy_paths(ty: u32) -> Vec<Vec<u32>> {
    let steps = [0, 1, ELEM, payload(0, 0), payload(1, 0)];
    let mut out = Vec::new();
    let mut work = vec![(HirTy::Struct(StructId(ty)), Vec::new())];
    while let Some((t, p)) = work.pop() {
        if p.len() == MAX_DEPTH {
            continue;
        }
        for &k in &steps {
            let mut next = Vec::new();
            toy_step(&t, k, &mut next);
            for n in next {
                let q = [&p[..], &[k]].concat();
                out.push(q.clone());
                work.push((n, q));
            }
        }
    }
    out
}

/// A recursive type's summary roots fold to a few places, each covering
/// the paths folded into it; a path ending where its type repeats keeps
/// its exact end (a tree node's child itself).
#[test]
fn fold_bounds_recursive_roots() {
    for (ty, least, most) in [(0, 15, 4), (3, 200, 11)] {
        let t = Some(HirTy::Struct(StructId(ty)));
        let paths = toy_paths(ty);
        let mut roots = BTreeSet::new();
        for p in &paths {
            let r = fold(&(1, p.clone()), t.clone(), &toy_step, &toy_recursive);
            assert!(
                r.1 == *p || folded(&r.1) && p.starts_with(open(&r.1)),
                "{p:?} folded to {r:?}"
            );
            assert_eq!(fold(&r, t.clone(), &toy_step, &toy_recursive), r);
            roots.insert(r);
        }
        assert!(paths.len() >= least, "{} paths", paths.len());
        assert!(
            roots.len() <= most,
            "{} roots for {} paths: {roots:?}",
            roots.len(),
            paths.len()
        );
    }
    let t = Some(HirTy::Struct(StructId(0)));
    let child = (1, vec![1, ELEM]);
    assert_eq!(fold(&child, t.clone(), &toy_step, &toy_recursive), child);
    let deep = (1, vec![1, ELEM, 1, ELEM, 0]);
    assert_eq!(
        fold(&deep, t, &toy_step, &toy_recursive),
        (1, vec![1, ELEM, BELOW])
    );
}

/// A fact on a summary place holds of every place below it, both ways:
/// handing over the deep part takes what it aliases along, and handing
/// over what it aliases takes the deep part.
#[test]
fn summary_places_keep_aliases() {
    let arg: Place = (LocalId(1), Vec::new());
    let ret: Place = (LocalId(2), Vec::new());
    let s = Summary {
        edges: BTreeSet::from([SEdge::Same(
            (0, vec![1, ELEM, 1, BELOW]),
            (RET_ROOT, vec![]),
        )]),
        gives: BTreeMap::from([(
            (0, vec![1, ELEM, 1, BELOW]),
            Why {
                what: What::Channel,
                func: String::new(),
                file: String::new(),
                line: 0,
                lib: false,
            },
        )]),
        ..Summary::default()
    };
    let map = |r: &Root| {
        let at = if r.0 == RET_ROOT { &ret } else { &arg };
        Some(extend(at, open(&r.1)))
    };
    let (add, _, folds) = summary_edges(&s, &map, false);
    assert!(folds);
    let mut st = St::default();
    for e in add {
        st.edges.insert(e);
    }
    let deep: Place = (LocalId(1), vec![1, ELEM, 1, ELEM, 1, ELEM, 0]);
    let mut a = st.clone();
    mark_gone(&mut a, deep.clone(), Gone::To(Span::DUMMY, What::Channel));
    assert!(
        in_gone(&a.gone, &ret),
        "{:?}",
        a.gone.keys().collect::<Vec<_>>()
    );
    let mut b = st.clone();
    mark_gone(&mut b, ret.clone(), Gone::To(Span::DUMMY, What::Channel));
    assert!(
        in_gone(&b.gone, &deep),
        "{:?}",
        b.gone.keys().collect::<Vec<_>>()
    );
    // The handed-over summary place covers every place below it.
    let given: BTreeMap<Place, u8> = s.gives.keys().filter_map(map).map(|p| (p, 0)).collect();
    assert!(in_gone(&given, &deep));
}
