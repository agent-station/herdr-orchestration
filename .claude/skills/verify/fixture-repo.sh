#!/bin/sh
# Recreates a throwaway git repo whose origin is a local bare repo with default branch main.
# The path is stable on purpose: agents ask to trust a new folder once, then remember it.
# Usage: fixture-repo.sh [dir]    default ~/.cache/horch-verify; prints the clone path to pass as --repo
set -eu
dir=${1:-$HOME/.cache/horch-verify}
rm -rf "$dir"
mkdir -p "$dir"
git init -q --bare -b main "$dir/origin.git"
git clone -q "$dir/origin.git" "$dir/repo" 2>/dev/null
cd "$dir/repo"
printf 'one\ntwo\nthree\n' > notes.txt
git add notes.txt
git -c user.name=verify -c user.email=verify@localhost commit -q -m "fixture"
git push -q origin HEAD:main
git remote set-head origin --auto >/dev/null
echo "$dir/repo"
