#!/usr/bin/env bash
# An author's commits in a time window, across GitHub repos, from every branch.
# usage: commits.sh AUTHOR SINCE UNTIL SCOPE...
#   SCOPE is a GitHub owner (every repo it owns that was pushed since SINCE) or OWNER/REPO.
# A repo cloned under ~/dev is fetched first, then read with git log --all, which also catches
# local branches and worktrees that were never pushed. A repo with no clone is read through the
# GitHub API, branch by branch. Prints "## OWNER/REPO (N) [source]" then "hash|Day HH:MM|subject",
# oldest first, and ends with the repos that had none and any fetch or API failure.
set -uo pipefail
author=${1:?usage: commits.sh AUTHOR SINCE UNTIL SCOPE...} since=${2:?} until=${3:?}
shift 3
since_utc=$(date -ud "$since" +%Y-%m-%dT%H:%M:%SZ) until_utc=$(date -ud "$until" +%Y-%m-%dT%H:%M:%SZ)
quiet=() problems=()

declare -A clone
while IFS= read -r gitdir; do
	dir=${gitdir%/.git}
	url=$(git -C "$dir" remote get-url origin 2>/dev/null) || continue
	slug=$(sed -E 's#^(git@|ssh://git@|https://)github\.com[:/]##; s#\.git$##' <<<"$url" | tr A-Z a-z)
	[[ -n ${clone[$slug]:-} ]] || clone[$slug]=$dir
done < <(find ~/dev -maxdepth 3 -name .git -type d 2>/dev/null)

repos=()
for scope in "$@"; do
	if [[ $scope == */* ]]; then
		repos+=("$scope")
	elif ! mapfile -t -O ${#repos[@]} repos < <(gh repo list "$scope" --limit 200 --json nameWithOwner,pushedAt \
		-q ".[] | select(.pushedAt >= \"$since_utc\") | .nameWithOwner"); then
		problems+=("could not list $scope repos on GitHub")
	fi
done

for repo in "${repos[@]}"; do
	dir=${clone[${repo,,}]:-}
	if [[ -n $dir ]]; then
		git -C "$dir" fetch --all --prune --quiet 2>/dev/null || problems+=("fetch failed for $repo; local copy may be behind")
		log=$(git -C "$dir" log --all --no-merges --reverse --author="$author" --since="$since" --until="$until" \
			--date=format-local:'%a %H:%M' --format='%h|%ad|%s')
		src="clone ${dir/#$HOME/\~}"
	else
		branches=$(gh api "repos/$repo/branches" --paginate -q '.[].name' 2>/dev/null) || { problems+=("GitHub API failed for $repo"); continue; }
		log=$(while IFS= read -r b; do
			gh api "repos/$repo/commits?sha=$b&author=$author&since=$since_utc&until=$until_utc&per_page=100" --paginate \
				-q '.[] | select(.parents | length < 2) | [.sha[0:9], .commit.author.date, (.commit.message | split("\n")[0])] | @tsv' 2>/dev/null
		done <<<"$branches" | sort -u -k1,1 | sort -t$'\t' -k2,2 |
			while IFS=$'\t' read -r h d s; do printf '%s|%s|%s\n' "$h" "$(date -d "$d" '+%a %H:%M')" "$s"; done)
		src="GitHub, not cloned"
	fi
	if [[ -z $log ]]; then
		quiet+=("$repo")
	else
		printf '## %s (%s) [%s]\n%s\n\n' "$repo" "$(wc -l <<<"$log")" "$src" "$log"
	fi
done
((${#quiet[@]})) && echo "no commits: ${quiet[*]}"
for p in "${problems[@]}"; do echo "WARNING: $p"; done
exit 0
