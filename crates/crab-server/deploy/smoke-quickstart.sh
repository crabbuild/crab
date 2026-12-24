#!/usr/bin/env bash
# Run compose.quickstart.yaml with the image in CRAB_SERVER_IMAGE, then use it:
# create a repository, open it in the web UI, and push and clone over HTTP.
# The stack's volumes are removed afterwards.
set -euo pipefail

: "${CRAB_SERVER_IMAGE:?set CRAB_SERVER_IMAGE to the image under test}"
export CRAB_SERVER_PORT="${CRAB_SERVER_PORT:-8788}"
compose=(docker compose --project-name crab-quickstart-smoke
    --file "$(dirname "$0")/compose.quickstart.yaml")
work="$(mktemp -d)"
trap '"${compose[@]}" down --volumes >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

if ! "${compose[@]}" up --detach --wait --wait-timeout 240; then
    "${compose[@]}" ps --all
    "${compose[@]}" logs --tail 80 server bucket-init
    exit 1
fi
"${compose[@]}" exec -T server crab-server --config /etc/crab/server.toml \
    repository create --owner team --name project --prefix team/project >/dev/null
origin="http://127.0.0.1:$CRAB_SERVER_PORT"
# The running server picks up the new repository from object storage.
for _ in $(seq 90); do
    curl --fail --silent --show-error "$origin/api/repos" \
        | jq --exit-status '.repositories | length == 1' >/dev/null && break
    sleep 1
done
curl --fail --silent --show-error "$origin/team/project" | grep -F '<div id="root">' >/dev/null

git clone --quiet "$origin/git/team/project.git" "$work/push"
git -C "$work/push" -c user.name=smoke -c user.email=smoke@example.invalid \
    commit --quiet --allow-empty --message "Quickstart smoke"
git -C "$work/push" push --quiet origin HEAD:main
git clone --quiet "$origin/git/team/project.git" "$work/clone"
test "$(git -C "$work/clone" rev-parse HEAD)" = "$(git -C "$work/push" rev-parse HEAD)"
echo "Quickstart with $CRAB_SERVER_IMAGE succeeded."
