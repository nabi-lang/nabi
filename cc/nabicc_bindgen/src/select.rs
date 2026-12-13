//! What of a header to bind: names and headers to keep or drop, headers
//! another module binds, and the types of macro constants.

use std::path::Path;

/// What to bind beyond the roots' declarations, and how.
#[derive(Clone, Copy, Default)]
pub struct Select<'a> {
    /// Name globs: only declarations and macros they match are bound (the
    /// types those use still are); none: all.
    pub allow: &'a [String],
    /// Name globs never written, not even when a bound declaration uses
    /// them: another module declares them.
    pub block: &'a [String],
    /// Header globs: only their declarations are bound; none: all the
    /// roots'.
    pub allow_headers: &'a [String],
    /// Header globs whose declarations are not bound (the types bound
    /// declarations use still are).
    pub block_headers: &'a [String],
    /// `(module, header glob)`: the header is bound in that module, so its
    /// declarations are not written but named, after a `use module::*;`.
    pub uses: &'a [(String, String)],
    /// `(name glob, type)`: macro constants of that Nabi type.
    pub const_types: &'a [(String, String)],
    /// Name globs: enums bound as their integer type and constants, not
    /// as a Nabi enum (flags combined with `|`, values C may add).
    pub int_enums: &'a [String],
}

impl<'a> Select<'a> {
    /// Is a declaration or macro called `name` bound?
    pub(crate) fn allowed(&self, name: &str) -> bool {
        (self.allow.is_empty() || self.allow.iter().any(|p| glob(p, name))) && !self.blocked(name)
    }

    pub(crate) fn blocked(&self, name: &str) -> bool {
        self.block.iter().any(|p| glob(p, name))
    }

    /// Is enum `name` bound as its integer type (`--int-enum`)?
    pub(crate) fn int_enum(&self, name: &str) -> bool {
        self.int_enums.iter().any(|p| glob(p, name))
    }

    /// The type `--const-type` gives macro `name`.
    pub(crate) fn const_type(&self, name: &str) -> Option<&'a str> {
        self.const_types
            .iter()
            .rev()
            .find(|(p, _)| glob(p, name))
            .map(|(_, t)| t.as_str())
    }
}

/// Does `s` match `pat`: `*` is any run of characters, `?` any one.
pub(crate) fn glob(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut i, mut j) = (0, 0);
    // The last `*` and where its run ends so far.
    let mut star: Option<(usize, usize)> = None;
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// Does header glob `pat` name `path`: the whole of it, or its last
/// components (`webgpu.h`, `webgpu/webgpu.h`, `*/SDL3/*`).
pub(crate) fn header_matches(pat: &str, path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    glob(pat, &s) || s.match_indices('/').any(|(i, _)| glob(pat, &s[i + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob("WGPU*", "WGPUBufferUsage_None"));
        assert!(glob("*_INIT", "WGPU_LIMITS_INIT"));
        assert!(glob("SDL_?", "SDL_X"));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(!glob("WGPU*", "wgpuCreateInstance"));
        assert!(glob("*", ""));
        assert!(header_matches(
            "webgpu.h",
            Path::new("/x/include/webgpu/webgpu.h")
        ));
        assert!(header_matches(
            "webgpu/webgpu.h",
            Path::new("/x/include/webgpu/webgpu.h")
        ));
        assert!(header_matches(
            "*/SDL3/*",
            Path::new("/x/include/SDL3/SDL_video.h")
        ));
        assert!(!header_matches(
            "gpu.h",
            Path::new("/x/include/webgpu/webgpu.h")
        ));
    }
}
