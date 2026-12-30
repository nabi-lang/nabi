//! The `Api` file: records as arrays of their fields.

use nabic_diagnostic::Json;

/// A type, or a bound: what it is and its parts. A tag's first word is
/// its kind; words after the second are for messages only.
///
/// ```text
/// t k::Buf          a type or trait, by its declaration; its arguments
/// x List            a name that leads nowhere
/// p f0 T            the function's first type parameter (`i` the impl's,
///                   `s` the type's or trait's, `$` a `some Tr`'s)
/// sum tuple fn ..   a type form and its parts
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ty {
    pub(crate) tag: String,
    pub(crate) kids: Vec<Self>,
}

impl Ty {
    pub(crate) fn new(tag: impl Into<String>, kids: Vec<Self>) -> Self {
        Self {
            tag: tag.into(),
            kids,
        }
    }

    pub(crate) fn leaf(tag: impl Into<String>) -> Self {
        Self::new(tag, Vec::new())
    }
}

pub(crate) trait Wire: Sized {
    fn put(&self) -> Json;
    fn get(j: &Json) -> Option<Self>;
}

impl Wire for String {
    fn put(&self) -> Json {
        Json::str(self)
    }
    fn get(j: &Json) -> Option<Self> {
        j.as_str().map(str::to_owned)
    }
}

impl Wire for bool {
    fn put(&self) -> Json {
        Json::Bool(*self)
    }
    fn get(j: &Json) -> Option<Self> {
        match j {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self) -> Json {
        Json::Arr(self.iter().map(Wire::put).collect())
    }
    fn get(j: &Json) -> Option<Self> {
        match j {
            Json::Arr(v) => v.iter().map(T::get).collect(),
            _ => None,
        }
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self) -> Json {
        Json::Arr(self.iter().map(Wire::put).collect())
    }
    fn get(j: &Json) -> Option<Self> {
        match j {
            Json::Arr(v) if v.is_empty() => Some(None),
            Json::Arr(v) => T::get(v.first()?).map(Some),
            _ => None,
        }
    }
}

impl Wire for Ty {
    fn put(&self) -> Json {
        if self.kids.is_empty() {
            return Json::str(&self.tag);
        }
        let tag = std::iter::once(Json::str(&self.tag));
        Json::Arr(tag.chain(self.kids.iter().map(Wire::put)).collect())
    }
    fn get(j: &Json) -> Option<Self> {
        match j {
            Json::Str(s) => Some(Self::leaf(s)),
            Json::Arr(v) => {
                let (tag, kids) = v.split_first()?;
                let kids = kids.iter().map(Self::get).collect::<Option<_>>()?;
                Some(Self::new(tag.as_str()?, kids))
            }
            _ => None,
        }
    }
}

/// Records and their `Wire`.
macro_rules! records {
    ($($(#[$doc:meta])* struct $t:ident { $($(#[$fdoc:meta])* $f:ident: $ty:ty,)* })*) => { $(
        $(#[$doc])*
        #[derive(Clone, Debug, Default)]
        pub(crate) struct $t { $($(#[$fdoc])* pub(crate) $f: $ty,)* }

        impl Wire for $t {
            fn put(&self) -> Json {
                Json::Arr(vec![$(self.$f.put()),*])
            }
            fn get(j: &Json) -> Option<Self> {
                let Json::Arr(v) = j else { return None };
                let mut it = v.iter();
                Some(Self { $($f: Wire::get(it.next()?)?),* })
            }
        }
    )* };
}

records! {
    struct Api {
        /// Every public path and what it leads to.
        items: Vec<Export>,
        /// The package's own declarations that `items` leads to.
        defs: Vec<Def>,
        /// Its trait impls that users can see.
        impls: Vec<Impl>,
        /// The public paths of the declarations that types name.
        names: Vec<Name>,
    }

    struct Export {
        /// `t` a type, `v` a value, `m` a module.
        ns: String,
        path: String,
        /// `Def::id`, `m <module>`, or `x <path>` of what is not found.
        id: String,
        /// `#[doc(hidden)]`, or in such a module.
        hidden: bool,
    }

    struct Name {
        id: String,
        paths: Vec<String>,
    }

    /// `T: A + B`.
    struct Pred {
        ty: Option<Ty>,
        bounds: Vec<Ty>,
    }

    struct Generic {
        /// Of a `const` one: its type.
        konst: Option<Ty>,
        default: Option<Ty>,
    }

    struct Def {
        /// `t k::buffer::Buf`, `v k::f`.
        id: String,
        /// `struct`, `union`, `enum`, `trait`, `type`, `const`, `static`, `fn`.
        kind: String,
        sig: String,
        generics: Vec<Generic>,
        preds: Vec<Pred>,
        non_exhaustive: bool,
        sealed: bool,
        is_unsafe: bool,
        is_mut: bool,
        /// Of a struct: `named`, `tuple` or `unit`.
        form: String,
        fields: Vec<Field>,
        variants: Vec<Variant>,
        /// Supertraits.
        supers: Vec<Ty>,
        /// Of a trait: its items; of a type: its public methods and
        /// constants.
        members: Vec<Member>,
        /// Of an alias, a constant, a static.
        ty: Option<Ty>,
        func: Option<Func>,
    }

    struct Field {
        name: String,
        sig: String,
        ty: Option<Ty>,
        public: bool,
        hidden: bool,
        default: bool,
    }

    struct Variant {
        name: String,
        sig: String,
        hidden: bool,
        /// `unit`, `tuple` or `named`.
        form: String,
        fields: Vec<Field>,
    }

    struct Member {
        /// `fn`, `const`, `type`.
        kind: String,
        name: String,
        sig: String,
        hidden: bool,
        /// Of a trait's: whether an impl may leave it out.
        default: bool,
        /// Of a type's: the arguments the impl is for.
        args: Vec<Ty>,
        ty: Option<Ty>,
        bounds: Vec<Ty>,
        func: Option<Func>,
    }

    struct Func {
        generics: Vec<Generic>,
        /// Those of the impl it is in too.
        preds: Vec<Pred>,
        params: Vec<Param>,
        ret: Option<Ty>,
        throws: Vec<Ty>,
        is_async: bool,
        is_generator: bool,
        is_unsafe: bool,
        is_const: bool,
        abi: String,
    }

    struct Param {
        /// Empty: a pattern, which has no name to call it by.
        name: String,
        ty: Option<Ty>,
        by_ref: bool,
        default: bool,
        variadic: bool,
    }

    struct Impl {
        sig: String,
        tr: Option<Ty>,
        ty: Option<Ty>,
        negative: bool,
        preds: Vec<Pred>,
        /// Associated types.
        types: Vec<Assoc>,
    }

    struct Assoc {
        name: String,
        ty: Option<Ty>,
    }
}
