#!/bin/bash
# Runs the tests of the runner programs of this checkout inside a sandbox of the VM. Takes about a minute.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"
cd "$H/../../../.."
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -cf - src/cells/shell.cjs src/cells/application/artifact.cjs tests/actions/workspace.test.cjs |
  "$H/vm.sh" 'rm -rf ~/runner; mkdir ~/runner; tar -xf - -C ~/runner; mkdir -p ~/results
docker run --rm --runtime runsc --network none -v ~/runner:/runner:ro --user 65534:65534 -e PATH=/usr/bin:/bin \
  --entrypoint /probe/runtime/bin/node crab-runsc-probe --test --test-reporter=tap /runner/tests/actions/workspace.test.cjs > ~/results/runner.log 2>&1
code=$?; grep -E "^not ok|^# (tests|pass|fail|skipped)|error:" ~/results/runner.log; exit $code'
