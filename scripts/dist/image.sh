# shellcheck shell=sh
# Sourced by dist/gnu.sh and dist/musl.sh, with $engine set.
#
#   pull_image <name>[:<tag>]@<digest>
#
# Pulls a Docker Hub image and prints the reference it is stored under.
# Docker Hub turns anonymous pulls away past its rate limit ("too many
# requests"), so mirror.gcr.io, Google's cache of Docker Hub, goes
# first, then docker.io; each is tried three times. The digest pins the
# content whichever registry serves it.
pull_image() {
  for r in mirror.gcr.io docker.io; do
    if "${engine:?}" image inspect "$r/$1" > /dev/null 2>&1; then
      echo "$r/$1"
      return 0
    fi
    for s in 0 20 60; do
      sleep "$s"
      if "${engine:?}" pull -q "$r/$1" > /dev/null 2>&1; then
        echo "$r/$1"
        return 0
      fi
    done
  done
  echo "dist: cannot pull $1 from mirror.gcr.io or docker.io" >&2
  return 1
}
