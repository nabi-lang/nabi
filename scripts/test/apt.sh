#!/bin/sh
# Install Ubuntu packages on a CI runner:
#
#   scripts/test/apt.sh package...
#
# The runner images add sources besides the Ubuntu archive
# (packages.microsoft.com and others). When one of those fails, `apt-get
# update` fails the job though nothing is installed from it, so update
# and install from the Ubuntu archive alone.
set -eu

parts=$(mktemp -d)
trap 'rm -rf "$parts"' EXIT
o=
if [ -e /etc/apt/sources.list.d/ubuntu.sources ]; then
    cp /etc/apt/sources.list.d/ubuntu.sources "$parts/"
    o="-o Dir::Etc::SourceParts=$parts"
fi
# shellcheck disable=SC2086 # $o is empty or one option
sudo apt-get $o update -q
# shellcheck disable=SC2086
sudo apt-get $o install -yq --no-install-recommends "$@"
