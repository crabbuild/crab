#!/bin/sh
text="hello $1 from $(cat "$(dirname "$0")/../version")"
echo "$text"
echo "text=$text" >> "$GITHUB_OUTPUT"
