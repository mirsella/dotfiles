#!/usr/bin/env bash
# One compact list of an author's commits in a time window, across repos.
# usage: commits.sh AUTHOR SINCE UNTIL REPO_DIR...
# Prints "## repo (N)" then "hash|Day HH:MM|subject", oldest first, from every branch and worktree.
# Repos with no commits in the window are listed on one final line.
set -euo pipefail
author=${1:?usage: commits.sh AUTHOR SINCE UNTIL REPO_DIR...} since=${2:?} until=${3:?}
shift 3
quiet=()
for repo in "$@"; do
	log=$(git -C "$repo" log --all --no-merges --reverse --author="$author" --since="$since" --until="$until" \
		--date=format-local:'%a %H:%M' --format='%h|%ad|%s')
	if [[ -z $log ]]; then
		quiet+=("$(basename "$repo")")
		continue
	fi
	printf '## %s (%s)\n%s\n\n' "$(basename "$repo")" "$(wc -l <<<"$log")" "$log"
done
((${#quiet[@]})) && echo "no commits: ${quiet[*]}"
exit 0
