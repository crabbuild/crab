#!/bin/sh
# Run as the deployment user with the same seccomp policy as the server.
set -eu
uid=$(id -u)
test "$uid" -ne 0 || { echo "Run as the non-root Crab service user" >&2; exit 1; }
reader=/usr/local/bin/crab-lance-reader
for binary in /usr/local/bin/crab-server "$reader"; do
    test -x "$binary" || { echo "Missing $binary" >&2; exit 1; }
done
# Lance creates its spill directory before the worker denies file access.
# The parent owns cleanup after confinement, including on timeout.
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
reply=$(cd "$scratch" && timeout -k 2 20 env -i TMPDIR="$scratch" \
    RAYON_NUM_THREADS=2 LANCE_CPU_THREADS=2 LANCE_IO_THREADS=2 \
    "$reader" --sandbox 1 0 0 --probe)
test "$reply" = crab-lance/1 || { echo "Incompatible Lance reader protocol" >&2; exit 1; }
sha256sum /usr/local/bin/crab-server "$reader"
printf 'uid=%s protocol=%s\n' "$uid" "$reply"
