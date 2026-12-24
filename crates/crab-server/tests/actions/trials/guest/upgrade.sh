#!/bin/bash
# Usage: upgrade.sh <label> <old build> <old commit> <new build> <new commit> [options]. Each build is a suffix such as q9.
LABEL=$1; OLD=$2; OLD_SOURCE=$3; NEW=$4; NEW_SOURCE=$5; shift 5
. ~/s3.env
mkdir -p ~/results/$LABEL ~/trials
for build in $OLD $NEW; do
  rm -rf ~/media-$build && mkdir ~/media-$build
  ln ~/media/*.tar* ~/media-$build/
  cp ~/signed-$build/catalog.json ~/signed-$build/catalog.sig ~/media-$build/
done
TMPDIR=~/trials python3 ~/e2e-dir/upgrade.py --binary ~/server-$OLD --media ~/media-$OLD --receipt ~/signed-$OLD/receipt.json --source $OLD_SOURCE \
  --next-binary ~/server-$NEW --next-media ~/media-$NEW --next-receipt ~/signed-$NEW/receipt.json --next-source $NEW_SOURCE \
  --bucket $QA_BUCKET "$@" > ~/results/$LABEL/log 2>&1
echo "exit $?" >> ~/results/$LABEL/log
