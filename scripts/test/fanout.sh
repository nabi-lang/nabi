#!/bin/sh
# release/fanout.sh against fixtures and a stubbed gh: news drafts four
# posts from the CHANGELOG and keeps a written one, site moves the
# series' entry or adds a new series, and pr commits, pushes and opens one
# pull request, then on a rerun finds it and changes nothing.
#
#   scripts/test/fanout.sh
set -eu

cd "$(dirname "$0")/../.."
root=$(pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/nabi-test-fanout.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM
fanout=$root/scripts/release/fanout.sh

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# gh: `pr list` prints the URL in $tmp/pr once `pr create` made it; the
# branch lookup asks the bare remote.
mkdir "$tmp/stub"
cat > "$tmp/stub/gh" << 'EOF'
#!/bin/sh
printf '%s\n' "$*" >> "$GH_LOG"
case "$1 $2" in
  "pr list") cat "$GH_PR" 2> /dev/null || : ;;
  "pr create")
    cat > "$GH_PR.body"
    echo https://github.com/nabi-lang/www/pull/7 | tee "$GH_PR"
    ;;
  "api repos/nabi-lang/www/git/matching-refs/heads/"*)
    git -C "$GH_REMOTE" rev-parse -q --verify "refs/heads/${2##*/heads/}" || :
    ;;
  *) echo "gh stub: $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$tmp/stub/gh"
export GH_LOG="$tmp/gh.log" GH_PR="$tmp/pr" GH_REMOTE="$tmp/remote.git"
PATH=$tmp/stub:$PATH
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t

cat > "$tmp/CHANGELOG.md" << 'EOF'
# Changelog

## 0.3.1 (2027-01-02)

<!-- begin summary -->
Summary: Faster `map` & a <smaller> REPL.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `map` is faster (#1)
- The REPL is smaller (#2)
<!-- end highlights -->

### Fixed

- something (#3)

## 0.3.0 (2027-01-01)

Summary: older.
EOF

# news
w=$tmp/www
mkdir -p "$w/news" "$w/ko/news" "$w/zh-hans/news" "$w/zh-hant/news"
echo "# written" > "$w/ko/news/nabi-0.3.1.md"
"$fanout" news 0.3.1 "$tmp/CHANGELOG.md" "$w" > /dev/null
en=$w/news/nabi-0.3.1.md
grep -qx '<!-- date: 2027-01-02 -->' "$en" || fail "news: no date line"
grep -q '^<div class="lead-sm">Faster <code>map</code> &amp; a &lt;smaller&gt; REPL. Update with' "$en" ||
  fail "news: the lead is not the Summary as HTML"
grep -qx -- '- The REPL is smaller (#2)' "$en" || fail "news: no Highlights"
grep -q 'something' "$en" && fail "news: took a line outside the Highlights"
grep -q 'releases/tag/v0.3.1)' "$en" || fail "news: no release notes link"
grep -q '發行說明' "$w/zh-hant/news/nabi-0.3.1.md" || fail "news: zh-hant tail"
[ "$(cat "$w/ko/news/nabi-0.3.1.md")" = "# written" ] || fail "news: overwrote a written post"
"$fanout" news 0.3.1 "$tmp/CHANGELOG.md" "$w" | grep -c ': there$' | grep -qx 4 ||
  fail "news: a rerun is not a no-op"
"$fanout" news 0.2.9 "$tmp/CHANGELOG.md" "$w" 2> /dev/null && fail "news: no section, yet it passed"

# site
s=$tmp/site
mkdir "$s"
printf 'Site {\n    // release: "x" in a comment\n    release: "0.3.0",\n}\n' > "$s/site.nabion"
printf '// `patches: { "0.3": "0.3.0" }`\nVersions {\n    released: ["0.3"],\n    patches: { "0.3": "0.3.0" },\n}\n' > "$s/versions.nabion"
"$fanout" site 0.3.1 "$s" > /dev/null
grep -qx '    release: "0.3.1",' "$s/site.nabion" || fail "site: release not moved"
grep -q 'release: "x"' "$s/site.nabion" || fail "site: changed a comment of site.nabion"
grep -qx '    patches: { "0.3": "0.3.1" },' "$s/versions.nabion" || fail "site: patch entry not moved"
"$fanout" site 0.4.0 "$s" > /dev/null
grep -qx '    released: \["0.4", "0.3"\],' "$s/versions.nabion" || fail "site: new series not released first"
grep -qx '    patches: { "0.4": "0.4.0", "0.3": "0.3.1" },' "$s/versions.nabion" || fail "site: new series patch"

# pr
git init -q --bare -b main "$GH_REMOTE"
git init -q -b main "$tmp/co"
git -C "$tmp/co" commit -q --allow-empty -m init
git -C "$tmp/co" remote add origin "$GH_REMOTE"
git -C "$tmp/co" push -q origin main
url=$("$fanout" pr www "$tmp/co" fanout/0.3.1 "docs(news): nabi 0.3.1" "- a post" "added: a post" --draft 2> /dev/null)
[ -z "$url" ] || fail "pr: opened a pull request with nothing to change"
echo post > "$tmp/co/post.md"
url=$("$fanout" pr www "$tmp/co" fanout/0.3.1 "docs(news): nabi 0.3.1" "- a post" "added: a post" --draft)
[ "$url" = https://github.com/nabi-lang/www/pull/7 ] || fail "pr: no URL ($url)"
git -C "$GH_REMOTE" log -1 --format=%B fanout/0.3.1 | grep -q '^Signed-off-by: t <t@t>$' ||
  fail "pr: the commit is not signed off"
grep -q -- '--draft' "$GH_LOG" || fail "pr: not a draft"
printf -- '- a post\n\nchangelog:\n- added: a post\n' | cmp -s - "$GH_PR.body" || fail "pr: body"
n=$(grep -c '^pr create' "$GH_LOG")
url=$("$fanout" pr www "$tmp/co" fanout/0.3.1 "docs(news): nabi 0.3.1" "- a post" "added: a post" 2> /dev/null)
[ "$url" = https://github.com/nabi-lang/www/pull/7 ] || fail "pr: a rerun lost the URL"
[ "$(grep -c '^pr create' "$GH_LOG")" = "$n" ] || fail "pr: a rerun opened another pull request"

# A branch pushed by a run that stopped before its pull request.
rm "$GH_PR"
url=$("$fanout" pr www "$tmp/co" fanout/0.3.1 "docs(news): nabi 0.3.1" "- a post" "added: a post" 2> /dev/null)
[ "$url" = https://github.com/nabi-lang/www/pull/7 ] || fail "pr: no pull request for a pushed branch"

"$fanout" branch 0.3.1-rc.1 2> /dev/null && fail "branch: took a candidate"
echo "fanout: ok"
