#!/bin/bash
# Pull Epoch's optimized SWE-bench images and tag them with the dataset's own image names,
# so the official harness (and devtest.py) use them without pulling from Docker Hub.
# usage: bench/swebench/pull_images.sh [tasks.txt]
list="${1:-$(dirname "$0")/tasks.txt}"
while read -r id; do
  id=$(echo "$id" | tr -d "\r")
  [ -z "$id" ] && continue
  src="ghcr.io/epoch-research/swe-bench.eval.x86_64.${id}:latest"
  dst="swebench/sweb.eval.x86_64.$(echo "$id" | sed 's/__/_1776_/' | tr 'A-Z' 'a-z'):latest"
  docker pull -q "$src" >/dev/null && docker tag "$src" "$dst" && echo "ok $id" || echo "FAIL $id"
done < "$list"
