#!/bin/sh
# The fan-out of a released X.Y.Z (release-fanout.yml, docs/releasing.md,
# After the release). Every command looks first and does nothing when its
# work is already there, so a run can be repeated.
#
#   scripts/release/fanout.sh branch <version>
#       branch v<version> at main in nabi-lang/docs and nabi-lang/spec
#   scripts/release/fanout.sh news <version> <changelog> <www checkout>
#       news/nabi-<version>.md and its ko, zh-hans and zh-hant copies, a
#       draft from the version's Summary and Highlights
#   scripts/release/fanout.sh site <version> <nabi-lang.org checkout>
#       release: in site.nabion, the series' entry in versions.nabion
#   scripts/release/fanout.sh pr <repo> <checkout> <branch> <title> <body> <changelog line> [--draft]
#       commit what changed in the checkout on <branch>, push it and open
#       a pull request into main; print its URL (nothing when nothing
#       changed). A pull request already made from <branch> is kept.
#   scripts/release/fanout.sh has <item> <version>
#       succeed when <item> is done on main: branches (docs, spec), nix
#       (nabi), www (news and roadmap), site (nabi-lang.org), all of
#       these; deployed: the release branches of the sites hold main
#   scripts/release/fanout.sh deploy
#       fast-forward the release branches of nabi-lang.org,
#       packages.nabi-lang.org and playground.nabi-lang.org to their main;
#       each deploys on that push
#   scripts/release/fanout.sh manual <text>
#       a step left to a person: a warning, and a line in the job summary
#
# A <repo> is a nabi-lang repository. gh needs GH_TOKEN; pr pushes with
# the checkout's origin.
set -eu

org=nabi-lang
sites="nabi-lang.org packages.nabi-lang.org playground.nabi-lang.org"

usage() {
  sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//' >&2
  exit 2
}

final() {
  echo "$1" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' || {
    echo "fanout: '$1' is not a final release version (X.Y.Z)" >&2
    exit 2
  }
}

# ref_sha <repo> <branch>: the commit, or nothing when there is no branch.
ref_sha() {
  gh api "repos/$org/$1/git/matching-refs/heads/$2" \
    --jq ".[] | select(.ref == \"refs/heads/$2\") | .object.sha"
}

# main_file <repo> <path>: the file on main, or fail.
main_file() {
  gh api -H 'Accept: application/vnd.github.raw' "repos/$org/$1/contents/$2?ref=main" 2> /dev/null
}

branch() {
  for r in docs spec; do
    at=$(ref_sha "$r" "v$1")
    if [ -n "$at" ]; then
      echo "$org/$r: v$1 is at $at"
      continue
    fi
    main=$(gh api "repos/$org/$r/git/ref/heads/main" --jq .object.sha)
    gh api "repos/$org/$r/git/refs" -f ref="refs/heads/v$1" -f sha="$main" > /dev/null
    echo "$org/$r: v$1 made at $main"
  done
}

# html <text>: Markdown inline text as HTML, `code` included.
# shellcheck disable=SC2016 # the backticks are literal
html() {
  printf '%s\n' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' \
    -e 's/`\([^`]*\)`/<code>\1<\/code>/g'
}

news() {
  v=$1 changelog=$2 www=$3
  date=$(sed -n "s/^## $v (\([0-9-]*\))\$/\1/p" "$changelog" | head -1)
  [ -n "$date" ] || {
    echo "fanout: no dated '## $v' section in $changelog" >&2
    exit 1
  }
  section=$(awk -v v="$v" '
    /^## / { if (on) exit; on = index($0, "## " v " (") == 1; next }
    on { print }
  ' "$changelog")
  summary=$(printf '%s\n' "$section" | sed -n 's/^Summary:[[:space:]]*//p' | head -1)
  highlights=$(printf '%s\n' "$section" | awk '
    /^<!-- end highlights -->/ { on = 0 }
    on && /^- / { print }
    /^### Highlights/ { on = 1 }
  ')
  [ -n "$summary" ] || {
    echo "fanout: the $v section of $changelog has no Summary line" >&2
    exit 1
  }
  notes=https://github.com/$org/nabi/releases/tag/v$v
  for l in en ko zh-hans zh-hant; do
    case $l in
      en)
        f=$www/news/nabi-$v.md
        tail="Update with <code>nabi toolchain update</code>, or install again from the <a href=\"../download.html\">download page</a>."
        last="The full list of changes is in the [release notes]($notes)."
        ;;
      ko)
        f=$www/ko/news/nabi-$v.md
        tail="<code>nabi toolchain update</code>로 올리거나 <a href=\"../download.html\">내려받기 페이지</a>에서 다시 설치하세요."
        last="전체 변경 사항은 [릴리스 노트]($notes)에 있습니다."
        ;;
      zh-hans)
        f=$www/zh-hans/news/nabi-$v.md
        tail="用 <code>nabi toolchain update</code> 升级，或从<a href=\"../download.html\">下载页</a>重新安装。"
        last="完整变更见[发布说明]($notes)。"
        ;;
      zh-hant)
        f=$www/zh-hant/news/nabi-$v.md
        tail="用 <code>nabi toolchain update</code> 升級，或從<a href=\"../download.html\">下載頁</a>重新安裝。"
        last="完整變更見[發行說明]($notes)。"
        ;;
    esac
    if [ -f "$f" ]; then
      echo "${f#"$www"/}: there"
      continue
    fi
    [ -d "${f%/*}" ] || {
      echo "${f#"$www"/}: no ${f%/*}; left out" >&2
      continue
    }
    {
      printf '# Nabi %s\n\n<!-- date: %s -->\n\n' "$v" "$date"
      printf '<div class="lead-sm">%s %s</div>\n\n' "$(html "$summary")" "$tail"
      printf '<!-- A draft from the CHANGELOG: title the post after the version,\n'
      printf '     write the Highlights as prose%s, then drop this comment. -->\n\n' \
        "$([ "$l" = en ] || echo ' in this language')"
      [ -z "$highlights" ] || printf '%s\n\n' "$highlights"
      printf '%s\n' "$last"
    } > "$f"
    echo "${f#"$www"/}: drafted"
  done
}

site() {
  v=$1 dir=$2 series=${1%.*}
  sed "s/^\( *release: \)\"[^\"]*\"/\1\"$v\"/" "$dir/site.nabion" > "$dir/site.nabion.new"
  mv "$dir/site.nabion.new" "$dir/site.nabion"
  f=$dir/versions.nabion
  # The series' entry moves, the comment's example too; a new series goes
  # first in released and patches.
  if grep -q "^ *patches:.*\"$series\": \"" "$f"; then
    sed "s/\"$series\": \"[^\"]*\"/\"$series\": \"$v\"/g" "$f" > "$f.new"
  else
    sed -e "s/^\( *released: \[\)/\1\"$series\", /" \
      -e "s/^\( *patches: { \)/\1\"$series\": \"$v\", /" "$f" > "$f.new"
  fi
  mv "$f.new" "$f"
  grep -q "^ *release: \"$v\"" "$dir/site.nabion" || {
    echo "fanout: site.nabion has no release: line" >&2
    exit 1
  }
  echo "site.nabion, versions.nabion: $v"
}

pr() {
  [ $# -ge 6 ] || usage
  repo=$org/$1 dir=$2 br=$3 title=$4 body=$5 line=$6
  draft=${7-}
  url=$(gh pr list --repo "$repo" --head "$br" --state all --json url --jq '.[0].url // empty')
  if [ -n "$url" ]; then
    echo "$repo: $br has $url" >&2
    echo "$url"
    return
  fi
  if [ -z "$(ref_sha "$1" "$br")" ]; then
    if [ -z "$(git -C "$dir" status --porcelain)" ]; then
      echo "$repo: nothing to change" >&2
      return
    fi
    git -C "$dir" switch -q -c "$br"
    git -C "$dir" add -A
    git -C "$dir" commit -q -s -m "$title" -m "$body"
    git -C "$dir" push -q origin "HEAD:refs/heads/$br"
  fi
  # A branch pushed by an earlier run that stopped short of its PR.
  printf '%s\n\nchangelog:\n- %s\n' "$body" "$line" |
    gh pr create --repo "$repo" --base main --head "$br" --title "$title" --body-file - ${draft:+"$draft"}
}

has() {
  v=$2
  case $1 in
    branches)
      [ -n "$(ref_sha docs "v$v")" ] && [ -n "$(ref_sha spec "v$v")" ]
      ;;
    nix)
      main_file nabi nix/sources.json | grep -q "\"version\": \"$v\""
      ;;
    www)
      for p in news ko/news zh-hans/news zh-hant/news; do
        main_file www "$p/nabi-$v.md" > /dev/null || return 1
      done
      main_file www roadmap.md | grep -q "rm-entry\"><span class=\"rm-ver\">$v<"
      ;;
    site)
      main_file nabi-lang.org site.nabion | grep -q "^ *release: \"$v\""
      ;;
    deployed)
      for r in $sites; do
        case $(gh api "repos/$org/$r/compare/release...main" --jq .status 2> /dev/null) in
          identical | behind) ;;
          *) return 1 ;;
        esac
      done
      ;;
    all)
      ok=0
      for i in branches nix www site; do
        if has "$i" "$v"; then echo "$i: done"; else
          echo "$i: not on main yet"
          ok=1
        fi
      done
      return $ok
      ;;
    *) usage ;;
  esac
}

deploy() {
  for r in $sites; do deploy_one "$r"; done
}

deploy_one() {
  main=$(gh api "repos/$org/$1/git/ref/heads/main" --jq .object.sha)
  rel=$(ref_sha "$1" release)
  if [ "$rel" = "$main" ]; then
    echo "$org/$1: release is main ($main)"
    return
  fi
  if [ -z "$rel" ]; then
    gh api "repos/$org/$1/git/refs" -f ref=refs/heads/release -f sha="$main" > /dev/null
  else
    # force=false: only a fast-forward; a release branch that went its
    # own way stops here.
    gh api -X PATCH "repos/$org/$1/git/refs/heads/release" -f sha="$main" -F force=false > /dev/null
  fi
  echo "$org/$1: release ${rel:-(none)} -> $main"
}

manual() {
  echo "::warning::by hand: $*"
  [ -z "${GITHUB_STEP_SUMMARY-}" ] || echo "- by hand: $*" >> "$GITHUB_STEP_SUMMARY"
}

[ $# -ge 1 ] || usage
cmd=$1
shift
case $cmd in
  branch)
    [ $# -eq 1 ] || usage
    final "$1"
    branch "$1"
    ;;
  news)
    [ $# -eq 3 ] || usage
    final "$1"
    news "$@"
    ;;
  site)
    [ $# -eq 2 ] || usage
    final "$1"
    site "$@"
    ;;
  pr) pr "$@" ;;
  has)
    [ $# -eq 2 ] || usage
    final "$2"
    has "$@"
    ;;
  deploy)
    [ $# -eq 0 ] || usage
    deploy
    ;;
  manual) manual "$@" ;;
  *) usage ;;
esac
