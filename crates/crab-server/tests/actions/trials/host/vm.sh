#!/bin/bash
# Runs a command inside the disposable VM. stdin is passed through.
. "$(dirname "$0")/env.sh"
exec ssh -F "$CRAB_TRIALS/ssh_config" -o LogLevel=ERROR colima-qa "$@"
