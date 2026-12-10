#!/usr/bin/env bash
# usage: claude-managed-mcp.sh JAQ FILTER
set -euo pipefail
jaq=$1 filter=$2
managed='["browser","computer_use","managed"]'
failures=0

merge() {
	"$jaq" -nc --argjson dynamic "$1" --argjson static "$managed" -f "$filter"
}
fail() {
	echo "FAIL: $*" >&2
	failures=$((failures + 1))
}
expect() { # INPUT EXPECTED
	local output
	if ! output=$(merge "$1" 2>&1); then
		fail "$1: $output"
	elif [[ $("$jaq" -cS . <<<"$output") != $("$jaq" -cS . <<<"$2") ]]; then
		fail "$1: got $output, want $2"
	fi
}
reject() { # INPUT MESSAGE
	local output
	if output=$(merge "$1" 2>&1); then
		fail "$1 was accepted"
	elif [[ $output != *"$2"* ]]; then
		fail "$1: error lacks '$2': $output"
	fi
}

for value in '{}' \
	'{"session":"preserved","projects":{"/example":{}}}' \
	'{"mcpServers":null,"session":"preserved"}' \
	'{"mcpServers":{}}'; do
	expect "$value" "$value"
done

expect '{"session":"preserved","projects":{"/example":{"mcpServers":{"browser":{"local":true}}}},
	"mcpServers":{"browser":{"command":"managed-browser"},"computer_use":{"command":"managed-computer"},
	"managed":{"command":"managed-server"},"personal":{"command":"keep"}}}' \
	'{"session":"preserved","projects":{"/example":{"mcpServers":{"browser":{"local":true}}}},
	"mcpServers":{"personal":{"command":"keep"}}}'

for value in null '[]' '"invalid"' 1; do
	reject "$value" "must be a JSON object"
done
for value in '[]' '"invalid"' 1; do
	reject "{\"mcpServers\":$value}" "must be an object or null"
done

((failures == 0))
