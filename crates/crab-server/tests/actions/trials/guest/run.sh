#!/bin/bash
# Usage: run.sh <label> <binary> <source> [case…]. Writes ~/results/<label>/log in the VM.
LABEL=$1; BINARY=$2; SOURCE=$3; shift 3
. ~/s3.env
mkdir -p ~/results/$LABEL ~/trials
TMPDIR=~/trials python3 ~/e2e-dir/features.py --binary $BINARY --media ~/media --receipt ~/receipt.json --source $SOURCE --bucket $QA_BUCKET "$@" > ~/results/$LABEL/log 2>&1
echo "exit $?" >> ~/results/$LABEL/log
