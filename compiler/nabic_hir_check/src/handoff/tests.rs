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
